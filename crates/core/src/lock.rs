//! A lock that is held while something takes long: the network, encryption, the flash.
//!
//! FreeRTOS lends a task that holds a mutex the importance of whoever waits for it, and
//! takes that back only when the task holds no mutex at all. So a task that had one for
//! long, and in the meantime another one for a moment, stayed as important as the driver
//! of the WiFi or the sound until it gave the long one back. While it encrypted keys on
//! the core of the sound, there was none for half a second.
//!
//! The `RwLock` of the standard library is no mutex of FreeRTOS on the board, and nobody
//! gets another importance because of it.

use std::sync::{PoisonError, RwLock, RwLockWriteGuard};

#[derive(Debug, Default)]
pub struct LongLock<T>(RwLock<T>);
// SAFETY: it is only ever locked for writing, so one task at a time has the value, like
// with a mutex.
unsafe impl<T: Send> Sync for LongLock<T> {}

impl<T> LongLock<T> {
    pub fn new(value: T) -> Self {
        Self(RwLock::new(value))
    }

    /// Wait until nobody else has it. Like a mutex, not twice in the same task. What a
    /// panic leaves behind counts, as the board restarts then anyway.
    pub fn lock(&self) -> RwLockWriteGuard<'_, T> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_free(&self) -> bool {
        self.0.try_write().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn one_after_the_other() {
        let lock = Arc::new(LongLock::new(1));
        let mut first = lock.lock();
        assert!(!lock.is_free());
        let (to, taken) = channel();
        let other = lock.clone();
        let next = std::thread::spawn(move || to.send(*other.lock()).unwrap());
        assert!(taken.recv_timeout(Duration::from_millis(50)).is_err());
        *first = 2;
        drop(first);
        assert_eq!(taken.recv_timeout(Duration::from_secs(5)), Ok(2));
        next.join().unwrap();
        assert!(lock.is_free());
    }
}
