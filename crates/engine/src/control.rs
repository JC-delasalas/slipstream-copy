use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Going,
    Paused,
    Cancelled,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveFile {
    pub name: String,
    pub done: u64,
    pub size: u64,
    pub verifying: bool,
}

/// Live state shared between the workers and whoever is watching.
pub struct Shared {
    run: Mutex<Run>,
    wake: Condvar,
    limit: AtomicU64,
    bucket: Mutex<Bucket>,
    pub scan_done: AtomicBool,
    pub waiting: AtomicBool,
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_skipped: AtomicU64,
    pub files_failed: AtomicU64,
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub bytes_resumed: AtomicU64,
    pub verify_total: AtomicU64,
    pub verify_done: AtomicU64,
    pub active: Mutex<BTreeMap<u64, ActiveFile>>,
    next_id: AtomicU64,
    pub started: Instant,
}

/// A point-in-time view of a job, cheap enough to poll many times a second.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub paused: bool,
    pub cancelled: bool,
    pub finished: bool,
    pub scanning: bool,
    /// Waiting for a drive or share to come back.
    pub waiting: bool,
    pub files_total: u64,
    pub files_done: u64,
    pub files_skipped: u64,
    pub files_failed: u64,
    /// Bytes to write, summed over every destination.
    pub bytes_total: u64,
    pub bytes_done: u64,
    /// Part of `bytes_done` that an earlier, interrupted run had already written.
    pub bytes_resumed: u64,
    pub verify_total: u64,
    pub verify_done: u64,
    pub elapsed_ms: u64,
    pub active: Vec<ActiveFile>,
}

pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Cancelled")
}

impl Shared {
    pub fn new(limit: Option<u64>) -> Self {
        Self {
            run: Mutex::new(Run::Going),
            wake: Condvar::new(),
            limit: AtomicU64::new(limit.unwrap_or(0)),
            bucket: Mutex::new(Bucket { tokens: 0.0, last: Instant::now() }),
            scan_done: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            files_total: AtomicU64::new(0),
            files_done: AtomicU64::new(0),
            files_skipped: AtomicU64::new(0),
            files_failed: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            bytes_resumed: AtomicU64::new(0),
            verify_total: AtomicU64::new(0),
            verify_done: AtomicU64::new(0),
            active: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(0),
            started: Instant::now(),
        }
    }

    pub fn pause(&self) {
        let mut r = self.run.lock();
        if *r == Run::Going {
            *r = Run::Paused;
        }
    }
    pub fn unpause(&self) {
        let mut r = self.run.lock();
        if *r == Run::Paused {
            *r = Run::Going;
        }
        self.wake.notify_all();
    }
    pub fn cancel(&self) {
        *self.run.lock() = Run::Cancelled;
        self.wake.notify_all();
    }
    pub fn is_cancelled(&self) -> bool {
        *self.run.lock() == Run::Cancelled
    }
    pub fn is_paused(&self) -> bool {
        *self.run.lock() == Run::Paused
    }

    /// Blocks while paused. Errors once cancelled.
    pub fn check(&self) -> io::Result<()> {
        let mut r = self.run.lock();
        while *r == Run::Paused {
            self.wake.wait(&mut r);
        }
        if *r == Run::Cancelled { Err(cancelled()) } else { Ok(()) }
    }

    /// Sleep that ends early on cancel.
    pub fn sleep(&self, d: Duration) -> io::Result<()> {
        let end = Instant::now() + d;
        let mut r = self.run.lock();
        while *r != Run::Cancelled {
            if self.wake.wait_until(&mut r, end).timed_out() {
                break;
            }
        }
        drop(r);
        self.check()
    }

    pub fn set_limit(&self, limit: Option<u64>) {
        self.limit.store(limit.unwrap_or(0), Relaxed);
        self.wake.notify_all();
    }

    /// Token bucket: account for `n` bytes and sleep off any debt.
    pub fn throttle(&self, n: u64) -> io::Result<()> {
        let limit = self.limit.load(Relaxed);
        if limit == 0 {
            return Ok(());
        }
        let debt = {
            let mut b = self.bucket.lock();
            let now = Instant::now();
            let rate = limit as f64;
            b.tokens = (b.tokens + (now - b.last).as_secs_f64() * rate).min(rate * 0.1);
            b.last = now;
            b.tokens -= n as f64;
            -b.tokens
        };
        // Sleep in slices, so a raised or removed limit takes effect at once.
        let mut left = debt / limit as f64;
        while left > 0.0 && self.limit.load(Relaxed) == limit {
            let s = left.min(0.2);
            self.sleep(Duration::from_secs_f64(s))?;
            left -= s;
        }
        if left > 0.0 {
            self.bucket.lock().tokens = 0.0;
        }
        Ok(())
    }

    pub fn track(&self, name: String, size: u64) -> Tracked<'_> {
        let id = self.next_id.fetch_add(1, Relaxed);
        self.active.lock().insert(id, ActiveFile { name, done: 0, size, verifying: false });
        Tracked { shared: self, id }
    }

    pub fn snapshot(&self, finished: bool) -> Snapshot {
        Snapshot {
            paused: self.is_paused(),
            cancelled: self.is_cancelled(),
            finished,
            scanning: !self.scan_done.load(Relaxed),
            waiting: self.waiting.load(Relaxed),
            files_total: self.files_total.load(Relaxed),
            files_done: self.files_done.load(Relaxed),
            files_skipped: self.files_skipped.load(Relaxed),
            files_failed: self.files_failed.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            bytes_done: self.bytes_done.load(Relaxed),
            bytes_resumed: self.bytes_resumed.load(Relaxed),
            verify_total: self.verify_total.load(Relaxed),
            verify_done: self.verify_done.load(Relaxed),
            elapsed_ms: self.started.elapsed().as_millis() as u64,
            active: self.active.lock().values().take(8).cloned().collect(),
        }
    }
}

/// Lists a large file as in progress until dropped.
pub struct Tracked<'a> {
    shared: &'a Shared,
    id: u64,
}
impl Tracked<'_> {
    pub fn set(&self, done: u64, verifying: bool) {
        if let Some(a) = self.shared.active.lock().get_mut(&self.id) {
            a.done = done;
            a.verifying = verifying;
        }
    }
}
impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.shared.active.lock().remove(&self.id);
    }
}
