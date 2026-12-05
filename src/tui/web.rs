//! The view in the browser, in place of the terminal loop in `tui::run`.
//!
//! The page (the `web/` crate) owns the screen and the keyboard: it gives each `keydown` to
//! [`View::on_key`], and calls [`View::draw`] from its draw loop, once per animation frame. There
//! is no thread to block and no runtime to block on, so what the terminal loop waits for is
//! collected instead at the start of each frame: the run's events from the same channel, the
//! run's report and the static data from one-shot channels, and the footer's counts from the
//! run's client.
//!
//! Runs and static data fetches are spawned on the page's event loop with `spawn_local`.
//! Dropping the receiving end of one stops it at once, which is how a replaced run is aborted.
//! The tasks a run has already spawned on its pool are not stopped with it, and finish the work
//! they have (`rt::JoinSet`).
//!
//! The browser keeps no files: saved filters and exclusions are not kept, and export is refused
//! with a reason in its prompt.

use super::app::{Action, App, Direction, LogLine};
use super::{Applied, apply, draw, keys, on_run_event, startup_form};
use crate::StaticData;
use crate::esi::EsiClient;
use crate::report::{self, LpStoreOptions, Report, Resolved, RunEvent};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint};
use ratatui::widgets::Paragraph;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

/// Fetches the static data for the view, or says why it could not, in words for the static data
/// dialog. Called when the view starts, and again each time the user asks to retry.
pub type LoadStaticData =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<StaticData, String>>>>>;

/// One run of the pipeline: its id, its client, and the report it sends once, taken when read.
struct Run {
    id: u64,
    client: Arc<EsiClient>,
    report: Option<oneshot::Receiver<Report>>,
}

/// The view's state in the page, and the runs and fetches it has started.
pub struct View {
    app: App,
    sdata: StaticData,
    events: UnboundedSender<RunEvent>,
    received: UnboundedReceiver<RunEvent>,
    next_id: u64,
    current: Option<Run>,
    loading: Option<oneshot::Receiver<Result<StaticData, String>>>,
    load: LoadStaticData,
    /// Set when the user quits. The page cannot close itself, so the view stops answering and
    /// says how to start again.
    stopped: bool,
}

impl View {
    /// A view that starts by fetching the static data with `load`, showing the static data dialog
    /// while it does, and the filters once it has the data. `source` names where `load` fetches
    /// from, for the dialog and the log.
    pub fn new(load: LoadStaticData, source: &str) -> Self {
        let (events, received) = mpsc::unbounded_channel();
        let mut app = App::new(LpStoreOptions::default());
        app.set_data_dir(source);
        for text in [
            format!("Static data: {source}"),
            "Cache: none, every ESI response is fetched".to_string(),
            "The browser keeps no filters or excluded offers between visits".to_string(),
        ] {
            app.push_log(LogLine {
                text,
                is_error: false,
            });
        }
        app.open_static_data(None);
        let mut view = Self {
            app,
            sdata: StaticData::default(),
            events,
            received,
            next_id: 0,
            current: None,
            loading: None,
            load,
            stopped: false,
        };
        view.start_loading();
        view
    }

    /// Takes a browser `keydown`, given as its `key` property and modifier flags, and returns
    /// whether the page should stop the browser's own action for it (`keys::takes_from_browser`).
    /// A key the view has no use for, and every key once the view has stopped, is left to the
    /// browser.
    pub fn on_key(&mut self, key: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> bool {
        if self.stopped {
            return false;
        }
        let Some(key) = keys::from_dom(key, ctrl, alt, shift, meta) else {
            return false;
        };
        match self.app.on_key(key) {
            Action::Continue => {}
            Action::Quit => self.stop(),
            Action::Apply => {
                if let Some(Applied::Run(resolved)) = apply(&mut self.app, &self.sdata) {
                    self.start(*resolved);
                }
            }
            Action::Arrange => {
                self.app.apply_display_form();
            }
            // The prompt stays open with the reason beside the name, as a failed write leaves it.
            Action::Export => {
                if let Some(request) = self.app.export_request() {
                    self.app.refuse_export(format!(
                        "Could not write {}: export is not available in the browser yet",
                        request.path
                    ));
                }
            }
            Action::Find | Action::FindNext => self.app.find(Direction::Next, &self.sdata),
            Action::FindPrevious => self.app.find(Direction::Previous, &self.sdata),
            // The exclusion already applies to the view; there is nowhere to keep it.
            Action::SaveExclusions => {}
            Action::Download => self.start_loading(),
        }
        keys::takes_from_browser(&key)
    }

    /// Collects what the run and the static data fetch have sent since the last frame, then draws
    /// the view, with the footer's counts read from the run's client.
    pub fn draw(&mut self, frame: &mut Frame) {
        let current = self.current.as_ref().map(|run| run.id);
        while let Ok(run_event) = self.received.try_recv() {
            on_run_event(&mut self.app, &self.sdata, current, run_event);
        }
        if let Some(run) = self.current.as_mut()
            && let Some(finished) = take_finished(&mut run.report)
        {
            match finished {
                Some(report) => self.app.finish(report),
                // The run ended without a report. Only a replaced run is stopped, and it is no
                // longer current, so this is not expected.
                None => self.app.fail(),
            }
        }
        if let Some(finished) = take_finished(&mut self.loading) {
            match finished {
                Some(Ok(data)) => {
                    self.sdata = data;
                    let form = startup_form(&self.app, &self.sdata);
                    self.app.download_finished(form);
                }
                Some(Err(reason)) => self.app.download_failed(reason),
                None => self
                    .app
                    .download_failed("the download was stopped".to_string()),
            }
        }

        if self.stopped {
            let area = frame
                .area()
                .centered(Constraint::Percentage(100), Constraint::Length(1));
            frame.render_widget(
                Paragraph::new("eve_lpstore has stopped. Reload the page to start it again.")
                    .alignment(Alignment::Center),
                area,
            );
            return;
        }
        let stats = self
            .current
            .as_ref()
            .map(|run| run.client.status())
            .unwrap_or_default();
        draw(frame, &mut self.app, &self.sdata, &stats);
    }

    /// Starts `resolved` as the next run, in place of the run in progress, which stops when its
    /// report's receiver is dropped here. Each run has its own client, so its counts are its own.
    ///
    /// The client is neither `Send` nor `Sync` in the browser, whose response store is not, so the
    /// `Arc` only shares it on the page's one thread; it is an `Arc` because `report::run` takes
    /// one on both targets.
    #[allow(clippy::arc_with_non_send_sync)]
    fn start(&mut self, resolved: Resolved) {
        let id = self.next_id;
        self.next_id += 1;
        let client = Arc::new(resolved.client(None, id, self.events.clone()));
        let task_client = client.clone();
        let events = self.events.clone();
        let report = spawn(async move { report::run(&resolved, task_client, id, events).await });
        self.current = Some(Run {
            id,
            client,
            report: Some(report),
        });
    }

    /// Fetches the static data, replacing a fetch already under way.
    fn start_loading(&mut self) {
        self.app.start_download();
        self.loading = Some(spawn((self.load)()));
    }

    /// Stops the run and the fetch, and the view with them.
    fn stop(&mut self) {
        self.stopped = true;
        self.current = None;
        self.loading = None;
    }
}

/// Runs `future` on the page's event loop, and returns where its output arrives. Dropping the
/// receiver stops the future at its next turn.
fn spawn<T: 'static>(future: impl Future<Output = T> + 'static) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    wasm_bindgen_futures::spawn_local(UntilDropped {
        future: Box::pin(future),
        sender: Some(sender),
    });
    receiver
}

/// What `task` sent, once it has, taking the receiver so it is read only once: `Some(None)` when
/// the task ended without sending, and `None` while it is still running, or after it was taken.
fn take_finished<T>(task: &mut Option<oneshot::Receiver<T>>) -> Option<Option<T>> {
    let output = match task.as_mut()?.try_recv() {
        Ok(output) => Some(output),
        Err(oneshot::error::TryRecvError::Empty) => return None,
        Err(oneshot::error::TryRecvError::Closed) => None,
    };
    *task = None;
    Some(output)
}

/// A future that sends its output to `sender`, or stops without finishing as soon as the
/// receiver is dropped. `sender` is `None` once it has sent.
struct UntilDropped<F: Future> {
    future: Pin<Box<F>>,
    sender: Option<oneshot::Sender<F::Output>>,
}

impl<F: Future> Future for UntilDropped<F> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let Some(sender) = this.sender.as_mut() else {
            return Poll::Ready(());
        };
        // Registers for a wake-up when the receiver goes, so a stopped run does not wait for its
        // next response to find out.
        if sender.poll_closed(cx).is_ready() {
            return Poll::Ready(());
        }
        match this.future.as_mut().poll(cx) {
            Poll::Ready(output) => {
                if let Some(sender) = this.sender.take() {
                    let _ = sender.send(output);
                }
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
