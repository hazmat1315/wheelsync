//! Limits how many downloads run at once.
//!
//! Every download — from the desktop UI, an iPad, or instant play — takes a slot from the
//! same [`DownloadQueue::global`] queue before starting yt-dlp, so at most
//! [`MAX_CONCURRENT_DOWNLOADS`] run in parallel and the rest wait their turn in arrival order
//! (more parallel yt-dlp processes mostly compete for the same bandwidth and invite YouTube
//! throttling). Each download is itself faster through `--concurrent-fragments`.

use crate::youtube::{CancelToken, YtError};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

/// Downloads that run at the same time.
pub const MAX_CONCURRENT_DOWNLOADS: usize = 3;

#[derive(Debug, Default)]
struct State {
    active: usize,
    /// Tickets of waiting downloads, first come first served.
    waiting: VecDeque<u64>,
    next_ticket: u64,
    peak: usize,
}

#[derive(Debug)]
pub struct DownloadQueue {
    limit: usize,
    state: Mutex<State>,
    cv: Condvar,
}

/// A running download's place in the queue; the slot frees when this is dropped.
#[derive(Debug)]
pub struct DownloadSlot<'a> {
    queue: &'a DownloadQueue,
}

impl Drop for DownloadSlot<'_> {
    fn drop(&mut self) {
        let mut st = self.queue.state.lock().unwrap();
        st.active -= 1;
        self.queue.cv.notify_all();
    }
}

impl DownloadQueue {
    pub fn new(limit: usize) -> DownloadQueue {
        DownloadQueue {
            limit: limit.max(1),
            state: Mutex::new(State::default()),
            cv: Condvar::new(),
        }
    }

    /// The process-wide queue every download goes through.
    pub fn global() -> &'static DownloadQueue {
        static Q: OnceLock<DownloadQueue> = OnceLock::new();
        Q.get_or_init(|| DownloadQueue::new(MAX_CONCURRENT_DOWNLOADS))
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Downloads running now.
    pub fn active(&self) -> usize {
        self.state.lock().unwrap().active
    }

    /// Downloads waiting for a slot.
    pub fn waiting(&self) -> usize {
        self.state.lock().unwrap().waiting.len()
    }

    /// Most downloads that ever ran at once (for tests and diagnostics).
    pub fn peak(&self) -> usize {
        self.state.lock().unwrap().peak
    }

    /// Wait for a slot (in arrival order). `on_wait` is called once if the caller has to
    /// queue. Returns [`YtError::Cancelled`] if `cancel` fires while waiting; the place in
    /// line is given up and nothing else changes, so cancelling twice is harmless.
    pub fn acquire(
        &self,
        cancel: &CancelToken,
        on_wait: &mut dyn FnMut(),
    ) -> Result<DownloadSlot<'_>, YtError> {
        let mut st = self.state.lock().unwrap();
        let ticket = st.next_ticket;
        st.next_ticket += 1;
        st.waiting.push_back(ticket);
        let mut told = false;
        loop {
            if cancel.is_cancelled() {
                st.waiting.retain(|t| *t != ticket);
                self.cv.notify_all();
                return Err(YtError::Cancelled);
            }
            if st.waiting.front() == Some(&ticket) && st.active < self.limit {
                st.waiting.pop_front();
                st.active += 1;
                st.peak = st.peak.max(st.active);
                self.cv.notify_all();
                return Ok(DownloadSlot { queue: self });
            }
            if !told {
                told = true;
                drop(st);
                on_wait();
                st = self.state.lock().unwrap();
                continue;
            }
            // Timed wait: the cancel flag is polled, not signalled.
            st = self
                .cv
                .wait_timeout(st, Duration::from_millis(50))
                .unwrap()
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn at_most_limit_run_at_once() {
        let q = Arc::new(DownloadQueue::new(3));
        let running = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let queued = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (q, running, max_seen, queued) =
                    (q.clone(), running.clone(), max_seen.clone(), queued.clone());
                std::thread::spawn(move || {
                    let _slot = q
                        .acquire(&CancelToken::new(), &mut || {
                            queued.fetch_add(1, Ordering::SeqCst);
                        })
                        .unwrap();
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(30));
                    running.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(max_seen.load(Ordering::SeqCst), 3);
        assert_eq!(q.peak(), 3);
        assert!(queued.load(Ordering::SeqCst) >= 5, "8 downloads, 3 slots");
        assert_eq!((q.active(), q.waiting()), (0, 0));
    }

    #[test]
    fn cancelled_waiter_leaves_the_line() {
        let q = Arc::new(DownloadQueue::new(1));
        let held = q.acquire(&CancelToken::new(), &mut || {}).unwrap();
        let cancel = CancelToken::new();
        let waiter = {
            let (q, cancel) = (q.clone(), cancel.clone());
            std::thread::spawn(move || q.acquire(&cancel, &mut || {}).map(|_| ()))
        };
        while q.waiting() == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        cancel.cancel();
        cancel.cancel();
        assert!(matches!(waiter.join().unwrap(), Err(YtError::Cancelled)));
        assert_eq!(q.waiting(), 0);
        drop(held);
        // The next download is not blocked by the cancelled one.
        let _s = q
            .acquire(&CancelToken::new(), &mut || panic!("should not wait"))
            .unwrap();
        assert_eq!(q.active(), 1);
    }
}
