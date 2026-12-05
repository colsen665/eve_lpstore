//! What the library needs from an async runtime and a clock, for each target.
//!
//! Natively that is tokio's runtime and `std::time`. In the browser (`wasm32`) there is one
//! thread, the page's event loop, and no tokio runtime: spawned futures run through
//! `wasm_bindgen_futures::spawn_local`, timers through `setTimeout` (`gloo-timers`), and the clock
//! through `performance.now()` and `Date.now()` (`web-time`), since `std::time::Instant::now()`
//! and `SystemTime::now()` panic on `wasm32-unknown-unknown`.
//!
//! tokio's `Semaphore`, `Mutex`, `mpsc`, and `OnceCell` need no runtime, so both targets use them
//! directly.

pub(crate) use imp::{JoinSet, MaybeSend, TaskId};

/// Elapsed and wall-clock time.
pub(crate) mod clock {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) use std::time::{Instant, SystemTime, UNIX_EPOCH};
    #[cfg(target_arch = "wasm32")]
    pub(crate) use web_time::{Instant, SystemTime, UNIX_EPOCH};
}

/// Timers, and the instant type they wake at. Natively that is tokio's, which follows tokio's clock.
pub(crate) mod time {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) use tokio::time::{Instant, sleep, sleep_until};

    #[cfg(target_arch = "wasm32")]
    pub(crate) use web_time::Instant;

    /// Waits for `duration`. `setTimeout` takes whole milliseconds up to `i32::MAX`, and fires at
    /// once past that, so the wait is rounded up, to not end before `duration`, and capped.
    #[cfg(target_arch = "wasm32")]
    pub(crate) async fn sleep(duration: std::time::Duration) {
        let millis = duration.as_nanos().div_ceil(1_000_000);
        let millis = u32::try_from(millis)
            .unwrap_or(u32::MAX)
            .min(i32::MAX as u32);
        gloo_timers::future::TimeoutFuture::new(millis).await;
    }

    /// Waits until `deadline`, at once when it has passed.
    #[cfg(target_arch = "wasm32")]
    pub(crate) async fn sleep_until(deadline: Instant) {
        sleep(deadline.saturating_duration_since(Instant::now())).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    pub(crate) use tokio::task::{Id as TaskId, JoinSet};

    /// `Send` natively, where spawned tasks can move between the runtime's threads. Nothing in
    /// the browser, where they cannot, and where reqwest's fetch futures are not `Send`.
    pub(crate) trait MaybeSend: Send {}

    impl<T: Send> MaybeSend for T {}
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::future::Future;
    use tokio::sync::mpsc;

    /// `Send` natively, where spawned tasks can move between the runtime's threads. Nothing in
    /// the browser, where they cannot, and where reqwest's fetch futures are not `Send`.
    pub(crate) trait MaybeSend {}

    impl<T> MaybeSend for T {}

    /// Names a task of a [`JoinSet`], as tokio's `task::Id` does.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct TaskId(u64);

    /// How a task of a [`JoinSet`] failed, which in the browser it cannot do apart from its
    /// output: `wasm32-unknown-unknown` aborts on a panic, which stops the whole module. So this
    /// has no values, and only mirrors tokio's `JoinError` for the code that handles one natively.
    #[derive(Debug)]
    pub(crate) enum JoinError {}

    impl JoinError {
        pub(crate) fn id(&self) -> TaskId {
            match *self {}
        }
    }

    impl std::fmt::Display for JoinError {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match *self {}
        }
    }

    /// What [`JoinSet::spawn`] returns, for the task's ID, as tokio's `AbortHandle` does. The
    /// browser cannot abort a spawned future, so there is nothing else to it.
    pub(crate) struct Spawned(TaskId);

    impl Spawned {
        pub(crate) fn id(&self) -> TaskId {
            self.0
        }
    }

    /// The part of tokio's `JoinSet` the library uses, over `spawn_local`. Each task sends its
    /// output back on a channel when it finishes, so outputs are joined in the order the tasks
    /// finish, as tokio's are. A task runs whether or not the set is still waiting for it.
    pub(crate) struct JoinSet<T> {
        next_id: u64,
        running: usize,
        sender: mpsc::UnboundedSender<(TaskId, T)>,
        receiver: mpsc::UnboundedReceiver<(TaskId, T)>,
    }

    impl<T: 'static> JoinSet<T> {
        pub(crate) fn new() -> Self {
            let (sender, receiver) = mpsc::unbounded_channel();
            Self {
                next_id: 0,
                running: 0,
                sender,
                receiver,
            }
        }

        /// The tasks spawned on the set that have not been joined yet.
        pub(crate) fn len(&self) -> usize {
            self.running
        }

        pub(crate) fn spawn<F>(&mut self, task: F) -> Spawned
        where
            F: Future<Output = T> + 'static,
        {
            let id = TaskId(self.next_id);
            self.next_id += 1;
            self.running += 1;
            let sender = self.sender.clone();
            wasm_bindgen_futures::spawn_local(async move {
                // The set may have been dropped, in which case nobody wants the output.
                let _ = sender.send((id, task.await));
            });
            Spawned(id)
        }

        /// The next task to finish, with its ID, or `None` when every task has been joined.
        pub(crate) async fn join_next_with_id(&mut self) -> Option<Result<(TaskId, T), JoinError>> {
            if self.running == 0 {
                return None;
            }
            let joined = self
                .receiver
                .recv()
                .await
                .expect("the set holds a sender, so the channel stays open");
            self.running -= 1;
            Some(Ok(joined))
        }

        /// The output of the next task to finish, or `None` when every task has been joined.
        pub(crate) async fn join_next(&mut self) -> Option<Result<T, JoinError>> {
            let joined = self.join_next_with_id().await?;
            Some(joined.map(|(_, output)| output))
        }
    }
}
