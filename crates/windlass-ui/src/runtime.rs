//! The bridge between GPUI's executor and tokio.
//!
//! GPUI runs its own executor; a daemon client, sqlx and most of the
//! kernel's I/O need a tokio runtime. [`ClientRuntime`] is a small runtime
//! an app owns (dropping it never blocks), and [`RuntimeBackend`] wraps any
//! [`Backend`] so every call runs on that runtime and returns a `'static`
//! future GPUI's `cx.spawn` can await. An app wraps its embedded registry
//! once instead of spawning each call itself.

use std::fmt;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use serde_json::Value;
use windlass_core::action::{ActionError, ActionSpec, Invocation, Job, JobId};
use windlass_protocol::{Backend, EventStream};

/// A tokio runtime owned by the app (or by one connection). Dropping it
/// shuts it down in the background, so it can be dropped anywhere, inside
/// one of its own tasks included.
pub struct ClientRuntime(Option<tokio::runtime::Runtime>);

impl fmt::Debug for ClientRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientRuntime").finish_non_exhaustive()
    }
}

impl Drop for ClientRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

impl ClientRuntime {
    /// A multi-threaded runtime with `workers` threads named `name`.
    pub fn new(name: &str, workers: usize) -> Result<Self, String> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers.max(1))
            .thread_name(name)
            .enable_all()
            .build()
            .map(|runtime| Self(Some(runtime)))
            .map_err(|e| format!("cannot start the client runtime: {e}"))
    }

    /// A handle to spawn on; `None` once the runtime is shutting down.
    pub fn handle(&self) -> Option<tokio::runtime::Handle> {
        self.0.as_ref().map(|r| r.handle().clone())
    }

    /// Runs `fut` to completion on this runtime, blocking the thread: for
    /// startup, before the event loop runs (never on GPUI's foreground
    /// thread after that).
    pub fn block_on<F: std::future::Future>(&self, fut: F) -> Option<F::Output> {
        self.0.as_ref().map(|r| r.block_on(fut))
    }

    /// Runs `f` inside this runtime's context (to build something that
    /// captures `Handle::current()`).
    pub fn enter<T>(&self, f: impl FnOnce() -> T) -> T {
        match &self.0 {
            Some(runtime) => {
                let _entered = runtime.enter();
                f()
            }
            None => f(),
        }
    }
}

/// Runs the future `make` returns (made inside the runtime's context) on
/// `runtime`, and returns a future any executor can await. The runtime
/// stays alive until the call ends.
pub fn on_runtime<T: Send + 'static>(
    runtime: &Arc<ClientRuntime>,
    make: impl FnOnce() -> BoxFuture<'static, Result<T, ActionError>>,
) -> BoxFuture<'static, Result<T, ActionError>> {
    let Some(handle) = runtime.handle() else {
        return futures::future::ready(Err(ActionError::internal("the client runtime is gone")))
            .boxed();
    };
    let task = {
        let _entered = handle.enter();
        handle.spawn(make())
    };
    let keep = Arc::clone(runtime);
    async move {
        let result = task
            .await
            .map_err(|e| ActionError::internal(format!("the call stopped: {e}")));
        drop(keep);
        result?
    }
    .boxed()
}

/// A [`Backend`] whose every call runs on a [`ClientRuntime`] it shares
/// with nobody else: what a GPUI app puts around an embedded registry
/// whose actions need tokio.
pub struct RuntimeBackend<B: ?Sized> {
    inner: Arc<B>,
    runtime: Arc<ClientRuntime>,
}

impl<B: ?Sized> fmt::Debug for RuntimeBackend<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeBackend").finish_non_exhaustive()
    }
}

impl<B: ?Sized> RuntimeBackend<B> {
    /// Wraps `inner`, running its calls on `runtime`.
    pub fn new(inner: Arc<B>, runtime: Arc<ClientRuntime>) -> Self {
        Self { inner, runtime }
    }

    /// Starts a runtime (threads named `name`, two workers) and builds the
    /// backend inside its context, so whatever captures the current
    /// runtime (a registry backend's job spawner) captures this one.
    pub fn build(
        name: &str,
        build: impl FnOnce() -> Result<Arc<B>, String>,
    ) -> Result<Self, String> {
        let runtime = Arc::new(ClientRuntime::new(name, 2)?);
        let inner = runtime.enter(build)?;
        Ok(Self::new(inner, runtime))
    }

    /// The runtime calls run on.
    pub fn runtime(&self) -> &Arc<ClientRuntime> {
        &self.runtime
    }
}

impl<B: Backend + ?Sized> Backend for RuntimeBackend<B> {
    type Event = B::Event;

    fn specs(&self) -> BoxFuture<'static, Result<Vec<ActionSpec>, ActionError>> {
        on_runtime(&self.runtime, || self.inner.specs())
    }

    fn invoke(&self, invocation: Invocation) -> BoxFuture<'static, Result<Value, ActionError>> {
        on_runtime(&self.runtime, || self.inner.invoke(invocation))
    }

    fn spawn_job(&self, invocation: Invocation) -> BoxFuture<'static, Result<JobId, ActionError>> {
        on_runtime(&self.runtime, || self.inner.spawn_job(invocation))
    }

    fn jobs(&self) -> BoxFuture<'static, Result<Vec<Job>, ActionError>> {
        on_runtime(&self.runtime, || self.inner.jobs())
    }

    fn job(&self, id: JobId) -> BoxFuture<'static, Result<Option<Job>, ActionError>> {
        on_runtime(&self.runtime, || self.inner.job(id))
    }

    fn cancel_job(&self, id: JobId) -> BoxFuture<'static, Result<bool, ActionError>> {
        on_runtime(&self.runtime, || self.inner.cancel_job(id))
    }

    fn subscribe(&self) -> BoxFuture<'static, Result<EventStream<Self::Event>, ActionError>> {
        on_runtime(&self.runtime, || self.inner.subscribe())
    }

    fn open_workspaces(&self) -> Option<usize> {
        self.inner.open_workspaces()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_call_runs_on_the_runtime_and_any_executor_awaits_it() {
        let runtime = Arc::new(ClientRuntime::new("test-client", 1).unwrap());
        let call = on_runtime(&runtime, || {
            async {
                // Only works inside a tokio runtime.
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                Ok(tokio::runtime::Handle::current().runtime_flavor())
            }
            .boxed()
        });
        let flavor = futures::executor::block_on(call).unwrap();
        assert_eq!(flavor, tokio::runtime::RuntimeFlavor::MultiThread);
    }

    #[test]
    fn a_runtime_shut_down_fails_the_call() {
        let mut runtime = ClientRuntime::new("test-client", 1).unwrap();
        if let Some(r) = runtime.0.take() {
            r.shutdown_background();
        }
        let runtime = Arc::new(runtime);
        let err = futures::executor::block_on(on_runtime(&runtime, || {
            async { Ok::<_, ActionError>(()) }.boxed()
        }))
        .unwrap_err();
        assert!(err.message.contains("runtime is gone"), "{}", err.message);
    }
}
