//! Single active session with "TV-style" takeover: a new device that starts streaming
//! disconnects the previous one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

struct Active {
    id: u64,
    cancel: CancellationToken,
}

#[derive(Default)]
pub struct Sessions {
    next: AtomicU64,
    active: Mutex<Option<Active>>,
}

impl Sessions {
    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Makes `id` the active session, cancelling whichever session was active before.
    pub fn activate(&self, id: u64, cancel: CancellationToken) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = guard.take() {
            if old.id != id {
                log::info!("session {} taken over by session {id}", old.id);
                old.cancel.cancel();
            }
        }
        *guard = Some(Active { id, cancel });
    }

    /// Clears the active session if it is still `id`.
    pub fn release(&self, id: u64) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|a| a.id == id) {
            *guard = None;
        }
    }

    pub fn cancel_active(&self) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = guard.take() {
            a.cancel.cancel();
        }
    }

    #[cfg(test)]
    pub fn active_id(&self) -> Option<u64> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|a| a.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_takes_over() {
        let s = Sessions::default();
        let (a, b) = (s.next_id(), s.next_id());
        assert_ne!(a, b);
        let ta = CancellationToken::new();
        let tb = CancellationToken::new();
        s.activate(a, ta.clone());
        assert_eq!(s.active_id(), Some(a));
        s.activate(b, tb.clone());
        assert!(ta.is_cancelled());
        assert!(!tb.is_cancelled());
        assert_eq!(s.active_id(), Some(b));

        // A late release from the old session must not clear the new one.
        s.release(a);
        assert_eq!(s.active_id(), Some(b));
        s.release(b);
        assert_eq!(s.active_id(), None);
    }

    #[test]
    fn cancel_active_disconnects() {
        let s = Sessions::default();
        let t = CancellationToken::new();
        s.activate(1, t.clone());
        s.cancel_active();
        assert!(t.is_cancelled());
        assert_eq!(s.active_id(), None);
    }
}
