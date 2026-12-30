//! Small helpers SWftp keeps in its own code rather than pulling in a crate:
//! for now, a lock that ignores poisoning (in place of parking_lot).

/// A mutex whose `lock` never fails: if a thread panicked while holding it,
/// the next caller simply gets the data. SWftp's locks guard plain state
/// (logs, queues, settings), so carrying on is always better than a crash.
#[derive(Debug, Default)]
pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
}

impl<T: ?Sized> Mutex<T> {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_still_works_after_a_thread_panicked_holding_it() {
        let m = std::sync::Arc::new(Mutex::new(1));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _g = m2.lock();
            panic!("boom");
        })
        .join();
        *m.lock() += 1;
        assert_eq!(*m.lock(), 2);
    }
}
