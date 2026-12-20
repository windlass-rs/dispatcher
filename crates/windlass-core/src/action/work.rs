//! [`BackgroundWork`]: work an app keeps running outside jobs (a port
//! forward, a capture), which must keep its daemon from exiting idle or
//! being replaced.
//!
//! A job ends with a result; some work doesn't: an action starts it,
//! returns at once (with the address it serves, say), and it runs until
//! it is stopped. The app puts a `BackgroundWork` in its registry's
//! services, and the daemon of an app that writes no `DaemonApp` of its
//! own (`windlass_daemon::RegistryApp`) reports it as
//! `DaemonApp::busy`.

use std::fmt;
use std::sync::Arc;

type Probe = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// What an app is running besides jobs, each a short phrase (`"2 port
/// forwards"`); empty when nothing runs. A registry service: install it
/// with `RegistryBuilder::service`.
#[derive(Clone)]
pub struct BackgroundWork(Probe);

impl BackgroundWork {
    /// `probe` is asked each time the daemon checks whether it is busy
    /// (about once a second): keep it cheap.
    pub fn new(probe: impl Fn() -> Vec<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(probe))
    }

    /// The work in progress, as phrases.
    pub fn busy(&self) -> Vec<String> {
        (self.0)()
    }
}

impl fmt::Debug for BackgroundWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BackgroundWork").field(&self.busy()).finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn asks_the_probe_each_time() {
        let running = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&running);
        let work = BackgroundWork::new(move || match seen.load(Ordering::SeqCst) {
            0 => Vec::new(),
            n => vec![format!("{n} forwards")],
        });
        assert!(work.busy().is_empty());
        running.store(2, Ordering::SeqCst);
        assert_eq!(work.busy(), ["2 forwards"]);
        assert_eq!(format!("{work:?}"), "BackgroundWork([\"2 forwards\"])");
    }
}
