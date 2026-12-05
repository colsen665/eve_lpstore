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
//! The browser has no files, so what the terminal writes to them goes elsewhere. Saved filters
//! and excluded offers are the same JSON texts under keys in `localStorage` ([`LocalStorage`],
//! behind [`TextStore`] so the reading and writing is tested natively). Export builds the same
//! text as the terminal and offers it as a download ([`download`]). ESI responses go to the store
//! the page opened, the Cache API when it could.
//!
//! The store is opened by the page before it creates the view, rather than by the view after it
//! starts: opening takes a moment and fails in some contexts, and a view that began without a
//! store would have to start its first run without caching or hold the run back. The fetch of
//! the static data takes longer than the open, so nothing is waited on that was not already.

use super::app::{Action, App, Direction, LogLine};
use super::{Applied, apply, draw, export_text, keys, on_run_event, startup_form, ui};
use crate::StaticData;
use crate::esi::{EsiClient, MemoryStore, SharedStore};
use crate::report::{self, LpStoreOptions, Report, Resolved, RunEvent};
use crate::text_store::{MemoryTextStore, TextStore};
use crate::{exclusions, saved_filters};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint};
use ratatui::widgets::Paragraph;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;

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
    /// Where ESI responses are kept, shared by every run's client.
    store: SharedStore,
    /// Where the saved filters and excluded offers are kept.
    storage: Box<dyn TextStore>,
    /// What loading the saved filters and excluded offers had to say, for the filters form, which
    /// owns the keyboard when the user would otherwise never see the log. Taken when the form
    /// opens, so it is shown once.
    startup_note: Option<String>,
    /// Set when the user quits. The page cannot close itself, so the view stops answering and
    /// says how to start again.
    stopped: bool,
}

impl View {
    /// A view that starts by fetching the static data with `load`, showing the static data dialog
    /// while it does, and the filters once it has the data. `source` names where `load` fetches
    /// from, for the dialog and the log. `store` is the page's attempt to open the response store:
    /// when it failed, the responses are kept for the visit only and the log says why.
    pub fn new(load: LoadStaticData, source: &str, store: io::Result<SharedStore>) -> Self {
        let (events, received) = mpsc::unbounded_channel();
        let mut logs = vec![info(format!("Static data: {source}"))];
        let store = match store {
            Ok(store) => {
                logs.push(info("Cache: the browser's Cache API"));
                store
            }
            Err(error) => {
                logs.push(error_line(format!(
                    "ESI responses will not be kept between visits: {error}"
                )));
                Arc::new(MemoryStore::default()) as SharedStore
            }
        };
        let storage: Box<dyn TextStore> = match LocalStorage::open() {
            Ok(storage) => Box::new(storage),
            Err(error) => {
                logs.push(error_line(format!(
                    "Filters and excluded offers will not be kept between visits: {error}"
                )));
                Box::new(MemoryTextStore::default())
            }
        };
        // As the terminal does: the saved filters fill in what the defaults leave, and an unusable
        // value is ignored with a reason and left to be replaced by the next save.
        let remembered = saved_filters::load_from_store(storage.as_ref());
        let ignored = remembered
            .reason()
            .map(|reason| format!("Ignoring the saved filters: {reason}"));
        let mut app = App::new(remembered.merge(LpStoreOptions::default()));
        let excluded = exclusions::load_from_store(storage.as_ref());
        let ignored_exclusions = excluded.reason().map(|reason| {
            format!("Ignoring the excluded offers until the next x replaces them: {reason}")
        });
        app.set_excluded(excluded.into_offers());
        let notes: Vec<String> = [ignored, ignored_exclusions]
            .into_iter()
            .flatten()
            .collect();
        logs.extend(notes.iter().cloned().map(error_line));
        for line in logs {
            app.push_log(line);
        }
        app.set_data_dir(source);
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
            store,
            storage,
            startup_note: (!notes.is_empty()).then(|| notes.join("\n")),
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
                if let Some(applied) = apply(&mut self.app, &self.sdata) {
                    if let Applied::Run(resolved) = applied {
                        self.start(*resolved);
                    }
                    self.remember();
                }
            }
            Action::Arrange => {
                if self.app.apply_display_form() {
                    self.remember();
                }
            }
            Action::Export => self.export(),
            Action::Find | Action::FindNext => self.app.find(Direction::Next, &self.sdata),
            Action::FindPrevious => self.app.find(Direction::Previous, &self.sdata),
            Action::SaveExclusions => self.save_exclusions(),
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
                    let mut form = startup_form(&self.app, &self.sdata);
                    form.set_note(self.startup_note.take());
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
        let client =
            Arc::new(resolved.client_with_store(self.store.clone(), id, self.events.clone()));
        let task_client = client.clone();
        let events = self.events.clone();
        let report = spawn(async move { report::run(&resolved, task_client, id, events).await });
        self.current = Some(Run {
            id,
            client,
            report: Some(report),
        });
    }

    /// Keeps the filters this run was applied with, as the terminal does after every apply. A
    /// failure is a log line only: the run is going, and only keeping its filters failed.
    fn remember(&mut self) {
        if let Err(error) = saved_filters::save_to_store(self.storage.as_ref(), &self.app.applied) {
            self.app
                .push_log(error_line(format!("Could not save the filters: {error}")));
        }
    }

    /// Keeps the excluded offers, each named by its item for a reader of the stored text.
    fn save_exclusions(&mut self) {
        let sdata = &self.sdata;
        if let Err(error) =
            exclusions::save_to_store(self.storage.as_ref(), &self.app.excluded, |type_id| {
                ui::item_name(sdata, type_id)
            })
        {
            self.app.push_log(error_line(format!(
                "Could not save the excluded offers: {error}"
            )));
        }
    }

    /// Offers the report on screen as a download named by the prompt. Success closes the prompt
    /// and says so in the log; a failure leaves it open with the reason beside the name, as a
    /// failed write does in the terminal.
    fn export(&mut self) {
        let Some((request, offers, text)) = export_text(&self.app, &self.sdata) else {
            return;
        };
        let name = request.file_name();
        let mime = match request.format {
            crate::export::ExportFormat::Csv => "text/csv;charset=utf-8",
            crate::export::ExportFormat::Json => "application/json;charset=utf-8",
        };
        match download(name, mime, &text) {
            Ok(()) => {
                self.app
                    .push_log(info(format!("Downloaded {offers} offers as {name}")));
                self.app.close_export();
            }
            Err(error) => self
                .app
                .refuse_export(format!("Could not download {name}: {error}")),
        }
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

fn info(text: impl Into<String>) -> LogLine {
    LogLine {
        text: text.into(),
        is_error: false,
    }
}

fn error_line(text: impl Into<String>) -> LogLine {
    LogLine {
        text: text.into(),
        is_error: true,
    }
}

/// The reason a browser call failed, from the `message` of the exception it threw.
fn describe(error: &JsValue) -> String {
    js_sys::Reflect::get(error, &"message".into())
        .ok()
        .and_then(|message| message.as_string())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

/// The page's `localStorage`. Its calls throw where the browser disables storage or the quota is
/// full, which come back as the reason rather than a panic.
struct LocalStorage(web_sys::Storage);

impl LocalStorage {
    /// The page's storage, or why it has none: `localStorage` is `null` or throws when the
    /// browser blocks site data.
    fn open() -> Result<Self, String> {
        web_sys::window()
            .ok_or_else(|| "there is no window".to_string())?
            .local_storage()
            .map_err(|error| describe(&error))?
            .map(Self)
            .ok_or_else(|| "the browser has no localStorage for this page".to_string())
    }
}

impl TextStore for LocalStorage {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.0.get_item(key).map_err(|error| describe(&error))
    }

    fn set(&self, key: &str, text: &str) -> Result<(), String> {
        self.0.set_item(key, text).map_err(|error| describe(&error))
    }
}

/// Hands `text` to the browser as a file called `name`: a `Blob` behind an object URL, followed
/// through a temporary link with a `download` name. The URL is revoked a little later, since
/// revoking it before the browser has started reading the blob can cancel the download.
fn download(name: &str, mime: &str, text: &str) -> Result<(), String> {
    let fail = |error: JsValue| describe(&error);
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("there is no document")?;
    let body = document.body().ok_or("the page has no body")?;
    let parts = js_sys::Array::of1(&JsValue::from_str(text));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(mime);
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options).map_err(fail)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(fail)?;
    let link = document
        .create_element("a")
        .map_err(fail)?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "the page could not make a link".to_string())?;
    link.set_href(&url);
    link.set_download(name);
    link.style().set_property("display", "none").map_err(fail)?;
    body.append_child(&link).map_err(fail)?;
    link.click();
    link.remove();
    wasm_bindgen_futures::spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(10_000).await;
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    Ok(())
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
