//! A channel like `std::sync::mpsc::channel`, for tasks of different importance.
//!
//! The one of the standard library lets a sender take a place first and fill it afterwards.
//! Whoever comes in between waits for that with `yield_now`. On FreeRTOS this does not give
//! way to less important tasks, so when such a sender was interrupted, the receiver on the
//! same core span forever. Here the others sleep, and FreeRTOS lends a task that holds
//! the lock the importance of the one that waits for it.

use std::collections::VecDeque;
pub use std::sync::mpsc::{RecvError, RecvTimeoutError, SendError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct State<T> {
    waiting: VecDeque<T>,
    senders: usize,
    receiver: bool,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    arrived: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        // Nothing in here panics half way.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Sender<T>(Arc<Shared<T>>);
pub struct Receiver<T>(Arc<Shared<T>>);

pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            waiting: VecDeque::new(),
            senders: 1,
            receiver: true,
        }),
        arrived: Condvar::new(),
    });
    (Sender(shared.clone()), Receiver(shared))
}

impl<T> Sender<T> {
    /// Never waits. Fails when the receiver is gone.
    pub fn send(&self, message: T) -> Result<(), SendError<T>> {
        let mut state = self.0.lock();
        if !state.receiver {
            return Err(SendError(message));
        }
        state.waiting.push_back(message);
        drop(state);
        self.0.arrived.notify_one();
        Ok(())
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.0.lock().senders += 1;
        Self(self.0.clone())
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.senders -= 1;
        let last = state.senders == 0;
        drop(state);
        if last {
            self.0.arrived.notify_one();
        }
    }
}

impl<T> Receiver<T> {
    pub fn recv(&self) -> Result<T, RecvError> {
        let mut state = self.0.lock();
        loop {
            if let Some(message) = state.waiting.pop_front() {
                return Ok(message);
            }
            if state.senders == 0 {
                return Err(RecvError);
            }
            let woken = self.0.arrived.wait(state);
            state = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let start = Instant::now();
        let mut state = self.0.lock();
        loop {
            if let Some(message) = state.waiting.pop_front() {
                return Ok(message);
            }
            if state.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            let woken = self.0.arrived.wait_timeout(state, left);
            state = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut state = self.0.lock();
        match state.waiting.pop_front() {
            Some(message) => Ok(message),
            None if state.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// What is there already.
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }
}

/// Until all senders are gone.
pub struct IntoIter<T>(Receiver<T>);

impl<T> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.recv().ok()
    }
}

impl<T> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(self) -> IntoIter<T> {
        IntoIter(self)
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.receiver = false;
        let left = std::mem::take(&mut state.waiting);
        // Dropping a message may do anything, also send.
        drop(state);
        drop(left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn all_arrive_in_order() {
        let (to, from) = channel();
        let senders: Vec<_> = (0..4)
            .map(|sender| {
                let to = to.clone();
                std::thread::spawn(move || (0..5000).for_each(|i| to.send((sender, i)).unwrap()))
            })
            .collect();
        drop(to);
        let mut next = [0; 4];
        for (sender, i) in from {
            assert_eq!(next[sender], i);
            next[sender] += 1;
        }
        assert_eq!(next, [5000; 4]);
        senders.into_iter().for_each(|s| s.join().unwrap());
    }

    #[test]
    fn waiting_ends() {
        let (to, from) = channel::<u8>();
        assert_eq!(from.try_recv(), Err(TryRecvError::Empty));
        let short = Duration::from_millis(20);
        let start = Instant::now();
        assert_eq!(from.recv_timeout(short), Err(RecvTimeoutError::Timeout));
        assert!(start.elapsed() >= short);

        let other = std::thread::spawn(move || {
            std::thread::sleep(short);
            to.send(1).unwrap();
            std::thread::sleep(short);
        });
        assert_eq!(from.recv_timeout(LONG), Ok(1));
        // The last sender goes away meanwhile.
        assert_eq!(from.recv_timeout(LONG), Err(RecvTimeoutError::Disconnected));
        assert_eq!(from.recv(), Err(RecvError));
        assert_eq!(from.try_recv(), Err(TryRecvError::Disconnected));
        other.join().unwrap();
    }

    #[test]
    fn the_receiver_goes_away() {
        let (to, from) = channel();
        let content = Arc::new(());
        to.send(content.clone()).unwrap();
        to.send(content.clone()).unwrap();
        assert!(from.recv().is_ok());
        drop(from);
        assert_eq!(Arc::strong_count(&content), 1);
        assert!(to.send(content).is_err());
    }
}
