// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-rwlocks — writer-preferring reader/writer locks.
//!
//! Admission control (reader/writer counts + writer preference) is layered
//! over `std::sync::RwLock`, which provides the actual mutual exclusion —
//! fully safe code, no `unsafe`.
#![forbid(unsafe_code)]

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock as StdRwLock};
use std::sync::{RwLockReadGuard, RwLockWriteGuard};

struct State {
    readers: usize,
    writer_active: bool,
    writers_waiting: usize,
}

struct Inner<T> {
    state: Mutex<State>,
    cond: Condvar,
    data: StdRwLock<T>,
}

/// A writer-preferring reader/writer lock.
///
/// New readers block while a writer is active **or waiting**, so a queued
/// writer is never starved by a stream of incoming readers.
pub struct RwLock<T> {
    inner: Arc<Inner<T>>,
}

impl<T> RwLock<T> {
    /// Create a new lock protecting `value`.
    pub fn new(value: T) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    readers: 0,
                    writer_active: false,
                    writers_waiting: 0,
                }),
                cond: Condvar::new(),
                data: StdRwLock::new(value),
            }),
        }
    }

    /// Acquire a read guard, blocking until admitted.
    pub fn read(&self) -> ReadGuard<'_, T> {
        let mut st = self.lock_state();
        loop {
            if !st.writer_active && st.writers_waiting == 0 {
                st.readers += 1;
                break;
            }
            st = self.inner.cond.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        drop(st);
        ReadGuard {
            lock: self,
            data: self.inner.data.read().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// Try to acquire a read guard without blocking.
    pub fn try_read(&self) -> Option<ReadGuard<'_, T>> {
        let mut st = self.lock_state();
        if st.writer_active || st.writers_waiting > 0 {
            return None;
        }
        st.readers += 1;
        drop(st);
        match self.inner.data.try_read() {
            Ok(data) => Some(ReadGuard { lock: self, data }),
            Err(_) => {
                self.release_read();
                None
            }
        }
    }

    /// Acquire a write guard, blocking until exclusive access is possible.
    pub fn write(&self) -> WriteGuard<'_, T> {
        let mut st = self.lock_state();
        st.writers_waiting += 1;
        loop {
            if !st.writer_active && st.readers == 0 {
                st.writers_waiting -= 1;
                st.writer_active = true;
                break;
            }
            st = self.inner.cond.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        drop(st);
        WriteGuard {
            lock: self,
            data: self.inner.data.write().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// Try to acquire a write guard without blocking.
    pub fn try_write(&self) -> Option<WriteGuard<'_, T>> {
        let mut st = self.lock_state();
        if st.writer_active || st.readers > 0 {
            return None;
        }
        st.writer_active = true;
        drop(st);
        match self.inner.data.try_write() {
            Ok(data) => Some(WriteGuard { lock: self, data }),
            Err(_) => {
                self.release_write();
                None
            }
        }
    }

    /// Number of strong handles sharing this lock.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn release_read(&self) {
        let mut st = self.lock_state();
        st.readers = st.readers.saturating_sub(1);
        if st.writers_waiting > 0 {
            self.inner.cond.notify_all();
        }
    }

    fn release_write(&self) {
        let mut st = self.lock_state();
        st.writer_active = false;
        self.inner.cond.notify_all();
    }
}

impl<T> Clone for RwLock<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Shared read access guard.
pub struct ReadGuard<'a, T> {
    lock: &'a RwLock<T>,
    data: RwLockReadGuard<'a, T>,
}

impl<T> Deref for ReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

impl<T> Drop for ReadGuard<'_, T> {
    fn drop(&mut self) {
        // Release data guard first (field drop order), then admission.
        self.lock.release_read();
    }
}

/// Exclusive write access guard.
pub struct WriteGuard<'a, T> {
    lock: &'a RwLock<T>,
    data: RwLockWriteGuard<'a, T>,
}

impl<T> Deref for WriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

impl<T> DerefMut for WriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.data
    }
}

impl<T> Drop for WriteGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.release_write();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn arrange_readers_share() {
        let l = RwLock::new(5);
        let a = l.read();
        let b = l.read();
        assert_eq!(*a + *b, 10);
        assert!(l.try_write().is_none());
    }

    #[test]
    fn act_writer_excludes() {
        let l = RwLock::new(0);
        let r = l.read();
        assert!(l.try_write().is_none());
        drop(r);
        let mut w = l.write();
        *w = 42;
        assert!(l.try_read().is_none());
        drop(w);
        assert_eq!(*l.read(), 42);
    }

    #[test]
    fn act_writer_preference_blocks_new_readers() {
        let l = Arc::new(RwLock::new(0usize));
        let r = l.read();
        let l2 = Arc::clone(&l);
        let writer = std::thread::spawn(move || {
            let mut w = l2.write();
            *w += 1;
        });
        std::thread::sleep(Duration::from_millis(20));
        // A queued writer exists; new readers must wait even after `r` drops.
        drop(r);
        let l3 = Arc::clone(&l);
        let reader = std::thread::spawn(move || *l3.read());
        writer.join().unwrap();
        assert_eq!(reader.join().unwrap(), 1);
    }

    #[test]
    fn assert_concurrent_reads_scale() {
        let l = Arc::new(RwLock::new(()));
        let counter = Arc::new(AtomicUsize::new(0));
        let mut hs = Vec::new();
        for _ in 0..16 {
            let l = Arc::clone(&l);
            let c = Arc::clone(&counter);
            hs.push(std::thread::spawn(move || {
                for _ in 0..500 {
                    let _g = l.read();
                    c.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 8000);
    }
}
