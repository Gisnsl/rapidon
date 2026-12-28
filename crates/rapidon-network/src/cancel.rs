//! Explicit request cancellation (spec §4 "Cancellation").
//!
//! A [`CancellationToken`] is cheap to clone and can be cancelled from
//! any task/thread. Attach it with
//! `RequestBuilder::cancel_token`; cancelling aborts the in-flight
//! request (connect, send, redirect chain, or buffered body read) and
//! the request future resolves to `NetworkError::Cancelled` instead of
//! a transport error. The same token also guards streaming body reads
//! on the returned `Response`. Cancelling before `send()` fails fast
//! without touching the network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

/// Cloneable cancellation handle. All clones share one state.
#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel every request holding a clone of this token.
    /// Idempotent; later calls are no-ops.
    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            self.inner.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once the token is cancelled (immediately if it
    /// already is). Cancel-safe: dropping this future loses nothing.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register interest before re-checking, so a cancel that
            // lands between the check and the await is not missed.
            if notified.as_mut().enable() {
                return;
            }
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancel_wakes_waiters_and_is_idempotent() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        let waiter = token.clone();
        let handle = tokio::spawn(async move {
            waiter.cancelled().await;
            waiter.is_cancelled()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        token.cancel();
        token.cancel();
        assert!(token.is_cancelled());
        assert!(tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .unwrap()
            .unwrap());
        // Already-cancelled tokens resolve immediately.
        tokio::time::timeout(Duration::from_millis(100), token.cancelled())
            .await
            .unwrap();
    }
}
