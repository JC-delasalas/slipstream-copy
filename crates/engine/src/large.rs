//! Large files: overlapped, unbuffered reads feeding one writer per destination.
use crate::buffer::{Buf, Pool, ALIGN};
use crate::control::cancelled;
use crate::hash::Hasher;
use crate::job::{again, FileTask, Job, Meter};
use crate::options::Verify;
use crate::resume::Checkpoint;
use crate::win::{self, Transfer};
use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::Arc;

const CHECKPOINT_EVERY: u64 = 256 << 20;

pub struct Chunk {
    buf: Buf,
    offset: u64,
    len: usize,
}

fn round_up(n: usize) -> usize {
    n.next_multiple_of(ALIGN)
}

/// Read `from..to` in order, keeping `depth` requests in flight. `file` must be overlapped.
/// `each` runs on this thread, so hashing and throttling there apply back pressure.
fn read_through(
    file: &File,
    from: u64,
    to: u64,
    pool: &Pool,
    depth: usize,
    mut each: impl FnMut(Chunk) -> io::Result<()>,
) -> io::Result<()> {
    let mut next = from;
    let mut ring: VecDeque<Transfer<Buf>> = VecDeque::with_capacity(depth);
    loop {
        while ring.len() < depth && next < to {
            let buf = match pool.try_get() {
                Some(b) => b,
                None if ring.is_empty() => pool.get(),
                None => break,
            };
            let want = (to - next).min(pool.chunk as u64) as usize;
            let ptr = buf.ptr();
            // SAFETY: the buffer holds `chunk` bytes and moves into the transfer; `file` outlives `ring`.
            ring.push_back(unsafe { Transfer::read(file, next, ptr, round_up(want), buf)? });
            next += want as u64;
        }
        let Some(t) = ring.pop_front() else { return Ok(()) };
        let offset = t.offset;
        let want = (to - offset).min(pool.chunk as u64) as usize;
        let (mut buf, mut got) = t.wait()?;
        while got < want {
            // Some network file systems return less than asked for.
            if got == 0 || !got.is_multiple_of(ALIGN) {
                return Err(io::Error::other("The source file shrank while it was being read"));
            }
            let ptr = unsafe { buf.ptr().add(got) };
            // SAFETY: `ptr` stays inside `buf`, which moves into the transfer.
            let t = unsafe { Transfer::read(file, offset + got as u64, ptr, round_up(want - got), buf)? };
            let (b, n) = t.wait()?;
            if n == 0 {
                return Err(io::Error::other("The source file shrank while it was being read"));
            }
            buf = b;
            got += n;
        }
        let end = round_up(want);
        buf.as_mut_slice()[want..end].fill(0);
        each(Chunk { buf, offset, len: want })?;
    }
}

/// Hash a file straight from the device, skipping the cache.
pub fn hash_device(job: &Job, path: &Path, size: u64, pool: &Pool, meter: &Meter) -> io::Result<String> {
    let f = win::open_overlapped_read(path, job.direct.load(Relaxed))?;
    if f.metadata()?.len() != size {
        return Err(io::Error::other("Verification failed: the size is wrong"));
    }
    let mut h = Hasher::new(job.spec.hash);
    read_through(&f, 0, size, pool, job.tuning.queue_depth, |c| {
        job.shared.check()?;
        h.update(&c.buf.as_slice()[..c.len]);
        meter.add(c.len as u64);
        Ok(())
    })?;
    Ok(h.finish())
}

struct Writer<'a> {
    job: &'a Job,
    task: &'a FileTask,
    dest: &'a Path,
    partial: PathBuf,
    size: u64,
    modified: u64,
    start: u64,
    meter: Meter<'a>,
}

impl Writer<'_> {
    fn checkpoint(&self, file: &File, offset: u64) {
        if self.job.spec.resume && offset > 0 && file.sync_all().is_ok() {
            Checkpoint {
                source: self.task.src.clone(),
                dest: self.dest.to_path_buf(),
                size: self.size,
                modified: self.modified,
                offset,
            }
            .save();
        }
    }

    fn run(&self, rx: &Receiver<Arc<Chunk>>, reader_ok: &AtomicBool) -> io::Result<()> {
        let direct = self.job.direct.load(Relaxed);
        if self.start == 0 {
            Checkpoint::clear(self.dest);
            let _ = win::clear_readonly(&self.partial);
        }
        let file = win::open_overlapped_write(&self.partial, direct, self.start == 0)?;
        // Reserving the space up front avoids fragmentation, and finds a full disk early.
        file.set_len(self.size)?;
        self.meter.add(self.start);
        self.job.shared.bytes_resumed.fetch_add(self.start, Relaxed);
        let mut done = self.start;
        let result = self.pump(&file, rx, direct, &mut done);
        match result {
            Ok(()) if reader_ok.load(Acquire) => {
                file.set_len(self.size)?;
                if self.job.spec.verify != Verify::Off {
                    file.sync_all()?;
                }
                Ok(())
            }
            other => {
                self.checkpoint(&file, done);
                other.and(Err(cancelled()))
            }
        }
    }

    fn pump(&self, file: &File, rx: &Receiver<Arc<Chunk>>, direct: bool, done: &mut u64) -> io::Result<()> {
        let mut ring: VecDeque<Transfer<Arc<Chunk>>> = VecDeque::new();
        let mut saved = *done;
        let mut settle = |t: Transfer<Arc<Chunk>>| -> io::Result<()> {
            let want = t.len;
            let (chunk, n) = t.wait()?;
            if n != want {
                return Err(io::Error::other("The destination accepted only part of a write"));
            }
            *done = chunk.offset + chunk.len as u64;
            self.meter.add(chunk.len as u64);
            drop(chunk);
            if *done - saved >= CHECKPOINT_EVERY {
                saved = *done;
                self.checkpoint(file, *done);
            }
            Ok(())
        };
        loop {
            let chunk = match rx.try_recv() {
                Ok(c) => c,
                // Nothing to write right now, so finish what is in flight. Holding on to those
                // buffers while waiting would starve the reader, which may need them all back.
                Err(TryRecvError::Empty) => match ring.pop_front() {
                    Some(t) => {
                        settle(t)?;
                        continue;
                    }
                    None => match rx.recv() {
                        Ok(c) => c,
                        Err(_) => break,
                    },
                },
                Err(TryRecvError::Disconnected) => break,
            };
            if chunk.offset < self.start {
                continue;
            }
            if ring.len() >= self.job.tuning.queue_depth {
                settle(ring.pop_front().unwrap())?;
            }
            let len = if direct { round_up(chunk.len) } else { chunk.len };
            let (offset, ptr) = (chunk.offset, chunk.buf.ptr());
            // SAFETY: the chunk is shared read-only and kept alive by the transfer; `file` outlives `ring`.
            ring.push_back(unsafe { Transfer::write(file, offset, ptr, len, chunk)? });
        }
        while let Some(t) = ring.pop_front() {
            settle(t)?;
        }
        Ok(())
    }
}

/// One attempt at every target in `which`. Returns the source hash, when one was needed,
/// and a result per target.
pub fn copy(job: &Job, task: &FileTask, which: &[usize], pool: &Pool) -> (Option<String>, Vec<io::Result<()>>) {
    match copy_inner(job, task, which, pool) {
        Ok(r) => r,
        Err(e) => (None, which.iter().map(|_| Err(again(&e))).collect()),
    }
}

type Outcome = (Option<String>, Vec<io::Result<()>>);

fn copy_inner(job: &Job, task: &FileTask, which: &[usize], pool: &Pool) -> io::Result<Outcome> {
    let direct = job.direct.load(Relaxed);
    let src = win::open_overlapped_read(&task.src, direct)?;
    let meta = src.metadata()?;
    let (size, modified) = (meta.len(), meta.last_write_time());
    job.resized(task, size);
    let tracked = job.shared.track(task.rel.clone(), size);
    let want_hash = job.wants_hash();

    let writers: Vec<Writer> = which
        .iter()
        .map(|&i| {
            let dest = &task.targets[i].path;
            let partial = win_partial(dest);
            let start = if job.spec.resume {
                let s = Checkpoint::find(&task.src, dest, &partial, size, modified);
                s - s % pool.chunk as u64
            } else {
                0
            };
            Writer { job, task, dest, partial, size, modified, start, meter: Meter::new(&job.shared.bytes_done) }
        })
        .collect();

    let begin = if want_hash { 0 } else { writers.iter().map(|w| w.start).min().unwrap_or(0) };
    let reader_ok = AtomicBool::new(false);
    let failed = AtomicUsize::new(0);
    let mut nobody_left = false;
    let (mut results, read) = std::thread::scope(|s| {
        let mut senders: Vec<Sender<Arc<Chunk>>> = vec![];
        let mut threads = vec![];
        for w in &writers {
            // Unbounded, but the pool caps how much can be in flight.
            let (tx, rx) = unbounded::<Arc<Chunk>>();
            senders.push(tx);
            let (ok, failed) = (&reader_ok, &failed);
            threads.push(s.spawn(move || {
                let r = w.run(&rx, ok);
                // Keep draining after a failure, so buffers return for the other destinations.
                if r.is_err() {
                    failed.fetch_add(1, Relaxed);
                    rx.iter().for_each(drop);
                }
                r
            }));
        }
        let mut hasher = want_hash.then(|| Hasher::new(job.spec.hash));
        let mut read = || -> io::Result<()> {
            let segment = if job.tuning.same_spindle { (pool.count * pool.chunk) as u64 } else { u64::MAX };
            let mut at = begin;
            while at < size {
                let end = at.saturating_add(segment).min(size);
                let mut batch = vec![];
                read_through(&src, at, end, pool, job.tuning.queue_depth, |c| {
                    job.shared.check()?;
                    if failed.load(Relaxed) == which.len() {
                        nobody_left = true;
                        return Err(cancelled());
                    }
                    if let Some(h) = &mut hasher {
                        h.update(&c.buf.as_slice()[..c.len]);
                    }
                    job.shared.throttle(c.len as u64)?;
                    tracked.set(c.offset + c.len as u64, false);
                    let c = Arc::new(c);
                    if job.tuning.same_spindle {
                        batch.push(c);
                    } else {
                        senders.iter().for_each(|tx| drop(tx.send(c.clone())));
                    }
                    Ok(())
                })?;
                if job.tuning.same_spindle {
                    for c in batch {
                        senders.iter().for_each(|tx| drop(tx.send(c.clone())));
                    }
                    pool.wait_idle(); // the head is free to go back to reading
                }
                at = end;
            }
            let now = src.metadata()?;
            if (now.len(), now.last_write_time()) != (size, modified) {
                return Err(io::Error::other("The source file changed while it was being copied"));
            }
            Ok(())
        };
        let r = read();
        reader_ok.store(r.is_ok(), Release);
        drop(senders);
        let results: Vec<io::Result<()>> = threads
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|_| Err(io::Error::other("Internal error: writer panicked"))))
            .collect();
        (results, r.map(|()| hasher.map(Hasher::finish)))
    });
    // A read error is the root cause of whatever the writers reported.
    let hash = match read {
        Err(_) if nobody_left => return Ok((None, results)),
        r => r?,
    };

    if job.spec.verify != Verify::Off {
        tracked.set(0, true);
        verify(job, task, &writers, hash.as_deref().unwrap(), pool, &mut results);
    }
    for (w, r) in writers.iter().zip(&mut results) {
        if r.is_ok() {
            *r = finish(job, task, &src, &w.partial, w.dest, &meta);
        }
        if r.is_ok() {
            Checkpoint::clear(w.dest);
            w.meter.keep();
        }
    }
    Ok((hash, results))
}

fn verify(job: &Job, task: &FileTask, writers: &[Writer], hash: &str, pool: &Pool, results: &mut [io::Result<()>]) {
    let size = writers[0].size;
    if job.spec.verify == Verify::Both {
        let meter = Meter::new(&job.shared.verify_done);
        let check = hash_device(job, &task.src, size, pool, &meter).and_then(|h| {
            if h == hash { Ok(()) } else { Err(io::Error::other("Verification failed: the source did not read the same twice")) }
        });
        match check {
            Ok(()) => meter.keep(),
            Err(e) => {
                for (w, r) in writers.iter().zip(results) {
                    if r.is_ok() {
                        discard(&w.partial, w.dest);
                        *r = Err(again(&e));
                    }
                }
                return;
            }
        }
    }
    std::thread::scope(|s| {
        for (w, r) in writers.iter().zip(results) {
            if r.is_err() {
                continue;
            }
            s.spawn(move || {
                let meter = Meter::new(&job.shared.verify_done);
                match hash_device(job, &w.partial, size, pool, &meter) {
                    Ok(h) if h == hash => meter.keep(),
                    Ok(_) => {
                        discard(&w.partial, w.dest);
                        *r = Err(io::Error::other("Verification failed: the copy does not match the source"));
                    }
                    Err(e) => *r = Err(e),
                }
            });
        }
    });
}

fn discard(partial: &Path, dest: &Path) {
    let _ = win::delete_file(partial);
    Checkpoint::clear(dest);
}

pub fn win_partial(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(crate::PARTIAL_SUFFIX);
    s.into()
}

/// Give a finished partial file its streams, permissions, times and attributes, then its real name.
pub fn finish(job: &Job, task: &FileTask, src: &File, partial: &Path, dest: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    if job.streams_to(dest) {
        win::copy_streams(src, &task.src, partial)?;
    }
    if job.spec.permissions {
        win::copy_permissions(&task.src, partial)?;
    }
    win::set_basic(&win::open_meta(partial)?, meta.creation_time(), meta.last_write_time(), Some(meta.file_attributes()))?;
    win::replace(partial, dest)
}
