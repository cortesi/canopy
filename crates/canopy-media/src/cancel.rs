//! Cooperative cancellation with an optional child-process kill hook.
//!
//! A preview request passes a [`CancelToken`] into its renderer. Pure-Rust
//! renderers poll [`CancelToken::is_cancelled`] between stages, and subprocess
//! renderers register a kill closure with [`CancelToken::on_cancel`] so that
//! superseding a slow extraction terminates the child immediately.

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

/// A cloneable cancellation signal shared between a preview requester and the
/// background renderer executing it.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    hooks: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl CancelToken {
    /// Create a new, active cancellation token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Cancel the operation and run every registered cancellation hook once.
    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        let hooks = {
            let mut guard = self
                .inner
                .hooks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }
    }

    /// Register a callback invoked when this token is cancelled, or run it
    /// immediately if cancellation already occurred.
    pub fn on_cancel(&self, hook: impl FnOnce() + Send + 'static) {
        let mut guard = self
            .inner
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.inner.cancelled.load(Ordering::Acquire) {
            drop(guard);
            hook();
            return;
        }
        guard.push(Box::new(hook));
    }
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn cancel_runs_hooks_once_and_runs_late_hooks_immediately() {
        let token = CancelToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h1 = Arc::clone(&hits);
        token.on_cancel(move || {
            h1.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!token.is_cancelled());
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        token.cancel();
        token.cancel();
        assert!(token.is_cancelled());
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let h2 = Arc::clone(&hits);
        token.on_cancel(move || {
            h2.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }
}
