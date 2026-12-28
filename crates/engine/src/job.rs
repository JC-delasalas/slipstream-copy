use crate::buffer::{Pool, ALIGN};
use crate::control::{Shared, Snapshot};
use crate::options::*;
use crate::report::{FileRecord, FileStatus, Report};
use crate::scan::{top_name, FilterSet, Scanner};
use crate::small::{self, SMALL};
use crate::volume::{resolve, tune, Tuning, VolumeInfo};
use crate::win::{self, Trouble};
use crate::{large, REMOVED_DIR};
use crossbeam_channel::{bounded, unbounded, Receiver};
use parking_lot::Mutex;
use serde::Serialize;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub struct Target {
    pub path: PathBuf,
    pub dest: usize,
    /// Something is already there and will be replaced.
    pub exists: bool,
}

pub struct FileTask {
    pub src: PathBuf,
    pub rel: String,
    pub size: u64,
    /// Size currently included in the totals, in case the file changes after the scan.
    pub counted: AtomicU64,
    pub modified: u64,
    pub created: u64,
    pub attrs: u32,
    pub partial_move: bool,
    pub targets: Vec<Target>,
}

pub struct Dest {
    pub path: PathBuf,
    pub volume: VolumeInfo,
    /// Out of space: leave it alone, but carry on with the others.
    full: AtomicBool,
}

pub struct Job {
    pub spec: JobSpec,
    pub sources: Vec<PathBuf>,
    pub dests: Vec<Dest>,
    src_volumes: Vec<VolumeInfo>,
    pub tuning: Tuning,
    pub shared: Arc<Shared>,
    /// Bypass the OS cache. Turned off if a file system refuses.
    pub direct: AtomicBool,
    records: Mutex<Vec<FileRecord>>,
    error: Mutex<Option<String>>,
}

/// Counts progress for one attempt, and takes it back unless the attempt is kept.
pub struct Meter<'a> {
    total: &'a AtomicU64,
    mine: AtomicU64,
}
impl<'a> Meter<'a> {
    pub fn new(total: &'a AtomicU64) -> Self {
        Self { total, mine: AtomicU64::new(0) }
    }
    pub fn add(&self, n: u64) {
        self.mine.fetch_add(n, Relaxed);
        self.total.fetch_add(n, Relaxed);
    }
    pub fn set(&self, n: u64) {
        let old = self.mine.swap(n, Relaxed);
        self.total.fetch_add(n.wrapping_sub(old), Relaxed);
    }
    pub fn keep(&self) {
        self.mine.store(0, Relaxed);
    }
}
impl Drop for Meter<'_> {
    fn drop(&mut self) {
        self.total.fetch_sub(self.mine.load(Relaxed), Relaxed);
    }
}

/// `io::Error` cannot be cloned, and one failure may concern several destinations.
pub fn again(e: &io::Error) -> io::Error {
    match e.raw_os_error() {
        Some(c) => io::Error::from_raw_os_error(c),
        None => io::Error::new(e.kind(), e.to_string()),
    }
}

fn invalid(m: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, m.into())
}

impl Job {
    fn new(mut spec: JobSpec) -> io::Result<Self> {
        if spec.sources.is_empty() {
            return Err(invalid("Choose at least one file or folder to copy"));
        }
        if spec.destinations.is_empty() {
            return Err(invalid("Choose a destination"));
        }
        if spec.operation == Operation::Mirror && (spec.sources.len() != 1 || !spec.sources[0].is_dir()) {
            return Err(invalid("Mirror needs exactly one source folder"));
        }
        FilterSet::new(&spec.filters)?;
        let real = |p: &PathBuf| {
            let v = win::verbatim(p)?;
            // Some virtual drives cannot be resolved, but still work as given.
            Ok::<_, io::Error>(resolve(&v).unwrap_or(v))
        };
        let mut sources = vec![];
        for s in &spec.sources {
            std::fs::metadata(win::verbatim(s)?)
                .map_err(|e| io::Error::new(e.kind(), format!("Cannot open {}: {e}", win::display(s))))?;
            sources.push(real(s)?);
        }
        let mut dests: Vec<Dest> = vec![];
        for d in &spec.destinations {
            let path = real(d)?;
            if path.is_file() {
                return Err(invalid(format!("{} is a file. The destination must be a folder", win::display(d))));
            }
            if dests.iter().any(|x| same(&x.path, &path)) {
                continue;
            }
            let volume = VolumeInfo::of(&path)
                .map_err(|e| io::Error::new(e.kind(), format!("Cannot reach {}: {e}", win::display(d))))?;
            dests.push(Dest { path, volume, full: AtomicBool::new(false) });
        }
        let contents = spec.contents_only || spec.operation == Operation::Mirror;
        for s in sources.iter().filter(|s| s.is_dir()) {
            for d in &dests {
                let lands = if contents { d.path.clone() } else { d.path.join(top_name(s)) };
                let clash = if same(s, &lands) {
                    // Copying a folder next to itself is allowed when both are kept, file by file.
                    contents || spec.conflict != Conflict::KeepBoth
                } else {
                    inside(&lands, s) || (spec.operation == Operation::Mirror && inside(s, &lands))
                };
                if clash {
                    return Err(invalid(format!(
                        "{} and {} overlap. Choose a destination outside the source",
                        win::display(s), win::display(&d.path)
                    )));
                }
            }
        }
        for (i, a) in dests.iter().enumerate() {
            if spec.operation == Operation::Mirror && dests.iter().skip(i + 1).any(|b| inside(&a.path, &b.path) || inside(&b.path, &a.path)) {
                return Err(invalid("Mirror destinations cannot be inside one another"));
            }
        }
        let src_volumes = sources.iter().map(|s| VolumeInfo::of(s)).collect::<io::Result<Vec<_>>>()?;
        let vols: Vec<VolumeInfo> = dests.iter().map(|d| d.volume.clone()).collect();
        let mut tuning = tune(&src_volumes, &vols);
        match spec.drive_mode {
            DriveMode::Auto => {}
            DriveMode::Parallel => {
                (tuning.serial, tuning.same_spindle) = (false, false);
                tuning.workers = tuning.workers.max(8);
            }
            DriveMode::HardDisk => (tuning.serial, tuning.same_spindle) = (true, false),
            DriveMode::SameHardDisk => {
                (tuning.serial, tuning.same_spindle) = (true, true);
                tuning.chunk = 4 << 20;
            }
        }
        if let Some(w) = spec.workers {
            tuning.workers = w.clamp(1, 128);
        }
        if let Some(q) = spec.queue_depth {
            tuning.queue_depth = q.clamp(1, 64);
        }
        if let Some(c) = spec.chunk_mib {
            tuning.chunk = c.clamp(1, 64) << 20;
        }
        spec.contents_only = contents;
        Ok(Self {
            shared: Arc::new(Shared::new(spec.speed_limit)),
            spec,
            sources,
            dests,
            src_volumes,
            tuning,
            direct: AtomicBool::new(true),
            records: Mutex::new(vec![]),
            error: Mutex::new(None),
        })
    }

    pub fn contents_only(&self) -> bool {
        self.spec.contents_only
    }
    pub fn wants_hash(&self) -> bool {
        self.spec.verify != Verify::Off || self.spec.checksums
    }
    /// How many times each byte is read back, given the number of destinations.
    pub fn verify_passes(&self, targets: u64) -> u64 {
        match self.spec.verify {
            Verify::Off => 0,
            Verify::Destination => targets,
            Verify::Both => targets + 1,
        }
    }

    pub fn streams_to(&self, dest: &Path) -> bool {
        self.spec.streams
            && self.dests.iter().find(|d| dest.starts_with(&d.path)).is_some_and(|d| d.volume.named_streams)
    }

    /// Correct the totals when a file is no longer the size it was at scan time.
    pub fn resized(&self, task: &FileTask, size: u64) {
        let delta = size.wrapping_sub(task.counted.swap(size, Relaxed));
        let n = task.targets.len() as u64;
        self.shared.bytes_total.fetch_add(delta.wrapping_mul(n), Relaxed);
        self.shared.verify_total.fetch_add(delta.wrapping_mul(self.verify_passes(n)), Relaxed);
    }

    pub fn record(&self, src: &Path, rel: String, size: u64, status: FileStatus, hash: Option<String>, message: Option<String>) {
        match status {
            FileStatus::Failed => drop(self.shared.files_failed.fetch_add(1, Relaxed)),
            FileStatus::Skipped | FileStatus::Removed => {}
            _ => drop(self.shared.files_done.fetch_add(1, Relaxed)),
        }
        self.records.lock().push(FileRecord { source: win::display(src), path: rel, size, status, hash, message });
    }

    fn source_volume(&self, src: &Path) -> Option<&VolumeInfo> {
        self.sources.iter().zip(&self.src_volumes).find(|(s, _)| src.starts_with(s)).map(|(_, v)| v)
    }

    /// Whether Windows can copy this better than we can.
    fn system_copies(&self, task: &FileTask) -> bool {
        let near = self.source_volume(&task.src).is_some_and(|s| {
            task.targets.iter().all(|t| {
                let d = &self.dests[t.dest].volume;
                (s.block_clone && s.same_volume(d)) || (s.server.is_some() && s.server == d.server)
            })
        });
        near || task.attrs & win::ATTR_SPECIAL != 0 || self.spec.smb_compression && self.any_network()
    }

    fn any_network(&self) -> bool {
        self.src_volumes.iter().chain(self.dests.iter().map(|d| &d.volume)).any(|v| v.server.is_some())
    }

    fn volumes_present(&self) -> bool {
        self.src_volumes.iter().chain(self.dests.iter().map(|d| &d.volume)).all(|v| v.root.exists())
    }

    fn classify(&self, e: &io::Error) -> Trouble {
        match win::classify(e) {
            // An unplugged drive reports "path not found", like a deleted file would.
            t @ (Trouble::Permanent | Trouble::Transient) if e.raw_os_error().is_some() => {
                if self.volumes_present() { t } else { Trouble::Disconnected }
            }
            t => t,
        }
    }

    /// Wait for every drive and share to be reachable again. False when time runs out.
    fn reconnect(&self) -> io::Result<bool> {
        let end = Instant::now() + Duration::from_secs(self.spec.reconnect_wait_secs);
        self.shared.waiting.store(true, Relaxed);
        let r = loop {
            if let Err(e) = self.shared.sleep(Duration::from_secs(1)) {
                break Err(e);
            }
            if self.volumes_present() {
                break Ok(true);
            }
            if Instant::now() >= end {
                break Ok(false);
            }
        };
        self.shared.waiting.store(false, Relaxed);
        r
    }

    fn run_file(&self, task: &FileTask, pool: &Pool, scratch: &mut Vec<u8>) {
        let mut pending: Vec<usize> =
            (0..task.targets.len()).filter(|&i| !self.dests[task.targets[i].dest].full.load(Relaxed)).collect();
        let mut problems: Vec<String> = vec![];
        if pending.len() < task.targets.len() {
            problems.push("A destination is full".into());
        }
        let (mut tries, mut drops) = (0, 0);
        let mut hash = None;
        let mut renamed = false;
        while !pending.is_empty() {
            if self.shared.check().is_err() {
                return;
            }
            let (h, results) = if let Some(r) = self.try_rename(task) {
                renamed = r.is_ok();
                (None, vec![r])
            } else {
                self.attempt(task, &pending, pool, scratch)
            };
            hash = h.or(hash);
            let mut next = vec![];
            let (mut wait, mut lost) = (false, false);
            for (&i, r) in pending.iter().zip(results) {
                let Err(e) = r else { continue };
                let t = &task.targets[i];
                let place = win::display(&t.path);
                if e.raw_os_error() == Some(87) && self.direct.swap(false, Relaxed) {
                    next.push(i); // this file system wants the cache
                    continue;
                }
                match self.classify(&e) {
                    Trouble::Cancelled => return,
                    Trouble::Full => {
                        let d = &self.dests[t.dest];
                        d.full.store(true, Relaxed);
                        problems.push(format!("{place}: {e}"));
                        if self.dests.iter().all(|d| d.full.load(Relaxed)) {
                            self.stop(format!("{} is full", win::display(&d.path)));
                        }
                    }
                    Trouble::Disconnected if drops < 20 => {
                        lost = true;
                        next.push(i);
                    }
                    Trouble::Transient if tries < self.spec.retries => {
                        wait = true;
                        next.push(i);
                    }
                    _ => problems.push(format!("{place}: {e}")),
                }
            }
            if lost {
                drops += 1;
                match self.reconnect() {
                    Ok(true) => {}
                    Ok(false) => {
                        problems.push("The drive or network share did not come back in time".into());
                        self.stop("The drive or network share did not come back in time. Run the job again to continue where it stopped".into());
                        break;
                    }
                    Err(_) => return,
                }
            } else if wait {
                tries += 1;
                if self.shared.sleep(Duration::from_millis(self.spec.retry_wait_ms * tries as u64)).is_err() {
                    return;
                }
            }
            pending = next;
        }
        if !problems.is_empty() {
            self.record(&task.src, task.rel.clone(), task.size, FileStatus::Failed, hash, Some(problems.join("; ")));
            return;
        }
        let mut status = if self.spec.verify != Verify::Off { FileStatus::Verified } else { FileStatus::Copied };
        let mut note = None;
        if self.spec.operation == Operation::Move {
            if renamed {
                status = FileStatus::Moved;
            } else if task.partial_move {
                note = Some("The original was kept, because a destination already had its own version".to_string());
            } else {
                match win::delete_file(&task.src) {
                    Ok(()) => status = FileStatus::Moved,
                    Err(e) => {
                        let m = format!("Copied, but the original could not be deleted: {e}");
                        self.record(&task.src, task.rel.clone(), task.size, FileStatus::Failed, hash, Some(m));
                        return;
                    }
                }
            }
        }
        self.record(&task.src, task.rel.clone(), task.counted.load(Relaxed), status, hash, note);
    }

    /// Moving within a volume needs no copying at all.
    fn try_rename(&self, task: &FileTask) -> Option<io::Result<()>> {
        let (1, false, Operation::Move) = (task.targets.len(), task.partial_move, self.spec.operation) else { return None };
        let t = &task.targets[0];
        if !self.source_volume(&task.src)?.same_volume(&self.dests[t.dest].volume) {
            return None;
        }
        let r = win::replace(&task.src, &t.path);
        if r.is_ok() {
            self.shared.bytes_done.fetch_add(task.size, Relaxed);
            self.shared.verify_total.fetch_sub(task.size * self.verify_passes(1), Relaxed);
        }
        Some(r)
    }

    fn attempt(&self, task: &FileTask, which: &[usize], pool: &Pool, scratch: &mut Vec<u8>) -> (Option<String>, Vec<io::Result<()>>) {
        if self.system_copies(task) {
            return small::system(self, task, which, pool);
        }
        // FAT32 cannot hold this, and would otherwise report a full disk.
        if task.size > u32::MAX as u64 {
            if let Some(d) = which.iter().map(|&i| &self.dests[task.targets[i].dest]).find(|d| d.volume.file_system == "FAT32") {
                let e = io::Error::from_raw_os_error(223); // ERROR_FILE_TOO_LARGE
                let others: Vec<usize> = which.iter().copied().filter(|&i| !std::ptr::eq(&self.dests[task.targets[i].dest], d)).collect();
                let (h, rest) = if others.is_empty() { (None, vec![]) } else { self.attempt(task, &others, pool, scratch) };
                let mut rest = rest.into_iter();
                return (h, which.iter().map(|i| if others.contains(i) { rest.next().unwrap() } else { Err(again(&e)) }).collect());
            }
        }
        if task.size > SMALL {
            return large::copy(self, task, which, pool);
        }
        if !self.wants_hash() && self.spec.streams {
            return (None, small::quick(self, task, which));
        }
        match small::load(self, task, std::mem::take(scratch)) {
            Ok(l) => {
                let (h, r, buf) = small::store(self, task, l, which, pool);
                *scratch = buf;
                (h, r)
            }
            Err(e) => (None, which.iter().map(|_| Err(again(&e))).collect()),
        }
    }

    fn stop(&self, why: String) {
        self.error.lock().get_or_insert(why);
        self.shared.cancel();
    }

    fn small_pool(&self) -> Pool {
        Pool::new(1, SMALL as usize + ALIGN)
    }
    fn large_pool(&self) -> Pool {
        let t = &self.tuning;
        let count = if t.same_spindle { ((256 << 20) / t.chunk).max(t.queue_depth) } else { t.queue_depth * 3 };
        Pool::new(count, t.chunk)
    }

    fn work(&self, rx: &Receiver<FileTask>, pool: Pool) {
        let mut scratch = vec![];
        for task in rx {
            // After a cancel, drain the queue quickly so the scanner never blocks.
            if !self.shared.is_cancelled() {
                self.run_file(&task, &pool, &mut scratch);
            }
        }
    }

    /// One thread, one file at a time. On a shared disk head, small files are read in batches
    /// and written in batches to keep seeking down.
    fn work_serially(&self, rx: &Receiver<FileTask>) {
        let (sp, lp) = (self.small_pool(), self.large_pool());
        let mut scratch = vec![];
        let batch_bytes = if self.tuning.same_spindle { 64u64 << 20 } else { 0 };
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            let mut bytes = batch[0].size;
            while bytes < batch_bytes && batch.len() < 4096 {
                let Ok(t) = rx.try_recv() else { break };
                bytes += t.size;
                batch.push(t);
            }
            let simple = |t: &FileTask| {
                batch_bytes > 0 && t.size <= SMALL && !self.system_copies(t) && self.spec.operation != Operation::Move
            };
            let mut loaded = vec![];
            for t in &batch {
                let ok = simple(t) && self.shared.check().is_ok();
                loaded.push(if ok { small::load(self, t, vec![]).ok() } else { None });
            }
            for (t, l) in batch.iter().zip(loaded) {
                if self.shared.check().is_err() {
                    break;
                }
                let all: Vec<usize> = (0..t.targets.len()).collect();
                if let Some(l) = l {
                    let (hash, results, _) = small::store(self, t, l, &all, &sp);
                    if results.iter().all(|r| r.is_ok()) {
                        let st = if self.spec.verify != Verify::Off { FileStatus::Verified } else { FileStatus::Copied };
                        self.record(&t.src, t.rel.clone(), t.counted.load(Relaxed), st, hash, None);
                        continue;
                    }
                    // Anything unusual gets the full treatment, retries included.
                }
                self.run_file(t, if t.size > SMALL { &lp } else { &sp }, &mut scratch);
            }
        }
    }

    /// Whole folders and files that can simply be renamed. Returns the sources that remain.
    fn rename_whole(&self) -> Vec<PathBuf> {
        let f = &self.spec.filters;
        let plain = f.include.is_empty() && f.exclude.is_empty() && f.min_size.is_none() && f.max_size.is_none()
            && f.newer_than_days.is_none() && f.older_than_days.is_none();
        if self.spec.operation != Operation::Move || self.dests.len() != 1 || self.contents_only() || !plain {
            return self.sources.clone();
        }
        let d = &self.dests[0];
        self.sources
            .iter()
            .zip(&self.src_volumes)
            .filter(|(s, v)| {
                let to = d.path.join(top_name(s));
                let dir = s.is_dir();
                let quick = v.same_volume(&d.volume)
                    && s.parent().is_some()
                    && std::fs::symlink_metadata(&to).is_err()
                    && std::fs::create_dir_all(&d.path).is_ok()
                    && std::fs::rename(s, &to).is_ok();
                if quick {
                    self.shared.files_total.fetch_add(1, Relaxed);
                    let note = dir.then(|| "Whole folder moved by renaming it".to_string());
                    self.record(s, top_name(s).to_string_lossy().into(), 0, FileStatus::Moved, None, note);
                }
                !quick
            })
            .map(|(s, _)| s.clone())
            .collect()
    }

    fn run(mut self) -> Report {
        let _awake = win::Awake::new();
        let left = self.rename_whole();
        if left.len() < self.sources.len() {
            let keep: Vec<_> = self.sources.iter().zip(&self.src_volumes).filter(|(s, _)| left.contains(s))
                .map(|(_, v)| v.clone()).collect();
            self.src_volumes = keep;
            self.sources = left;
        }
        let this = &self;
        let (made, source_dirs, extras, whole) = thread::scope(|s| {
            // The small queue is bounded to cap memory. The large one is not, so that a run of
            // big files cannot hold up the small ones behind them.
            let (small_tx, small_rx) = bounded::<FileTask>(65536);
            let (large_tx, large_rx) = unbounded::<FileTask>();
            if this.tuning.serial {
                s.spawn(move || this.work_serially(&small_rx));
            } else {
                for _ in 0..this.tuning.workers {
                    let rx = small_rx.clone();
                    s.spawn(move || this.work(&rx, this.small_pool()));
                }
                for _ in 0..this.tuning.large_lanes {
                    let rx = large_rx.clone();
                    // The pool is allocated only if a large file turns up.
                    s.spawn(move || {
                        let mut scratch = vec![];
                        let mut pool = None;
                        for t in &rx {
                            if !this.shared.is_cancelled() {
                                this.run_file(&t, pool.get_or_insert_with(|| this.large_pool()), &mut scratch);
                            }
                        }
                    });
                }
                drop(small_rx);
            }
            let mut emit = |t: FileTask| {
                let tx = if t.size > SMALL && !this.tuning.serial { &large_tx } else { &small_tx };
                let _ = tx.send(t);
            };
            let out = match Scanner::new(this, false, &mut emit) {
                Ok(mut sc) => {
                    let whole = sc.run().is_ok() && !sc.incomplete;
                    (sc.made, sc.source_dirs, sc.extras, whole)
                }
                Err(e) => {
                    this.stop(e.to_string());
                    (vec![], vec![], vec![], false)
                }
            };
            this.shared.scan_done.store(true, Relaxed);
            out
        });

        let clean = whole && !self.shared.is_cancelled() && self.shared.files_failed.load(Relaxed) == 0;
        if !extras.is_empty() {
            if clean {
                let stamp = win::local_stamp();
                for x in extras {
                    self.remove_extra(x, &stamp);
                }
            } else {
                self.error.lock().get_or_insert(
                    "Some files could not be copied, so nothing was removed from the destination".into(),
                );
            }
        }
        // Folder times last, deepest first, because adding files changes them.
        for d in made.iter().rev() {
            if self.spec.permissions {
                let _ = win::copy_permissions(&d.src, &d.path);
            }
            if let Ok(f) = win::open_meta(&d.path) {
                let _ = win::set_basic(&f, d.created, d.modified, Some(d.attrs));
            }
        }
        if self.spec.operation == Operation::Move && !self.shared.is_cancelled() {
            for d in source_dirs.iter().rev() {
                let _ = std::fs::remove_dir(d); // fails, as it should, if anything is left inside
            }
        }
        let mut files = self.records.into_inner();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Report {
            totals: self.shared.snapshot(true),
            finished_at: win::local_stamp().replace('.', ":"),
            error: self.error.into_inner(),
            spec: self.spec,
            files,
        }
    }

    fn remove_extra(&self, x: crate::scan::Extra, stamp: &str) {
        let root = &self.dests[x.dest].path;
        let r = match self.spec.removal {
            Removal::Permanent => match std::fs::symlink_metadata(&x.path) {
                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&x.path),
                Ok(_) => win::delete_file(&x.path).or_else(|_| std::fs::remove_dir(&x.path)),
                Err(e) => Err(e),
            },
            Removal::Archive => {
                let mut to = root.join(REMOVED_DIR).join(stamp);
                to.extend(x.rel.split('/'));
                std::fs::create_dir_all(to.parent().unwrap()).and_then(|()| std::fs::rename(&x.path, &to))
            }
        };
        match r {
            Ok(()) => self.record(&x.path, x.rel, 0, FileStatus::Removed, None, None),
            Err(e) => self.record(&x.path, x.rel, 0, FileStatus::Failed, None, Some(format!("Could not remove it: {e}"))),
        }
    }
}

fn parts(p: &Path) -> Vec<String> {
    p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}
fn same(a: &Path, b: &Path) -> bool {
    parts(a) == parts(b)
}
/// Whether `a` is strictly inside `b`.
fn inside(a: &Path, b: &Path) -> bool {
    let (a, b) = (parts(a), parts(b));
    a.len() > b.len() && a.starts_with(&b)
}

/// A running job. Dropping the handle does not stop the job.
pub struct JobHandle {
    shared: Arc<Shared>,
    thread: Mutex<Option<thread::JoinHandle<Report>>>,
    pub tuning: String,
    pub sources: Vec<VolumeInfo>,
    pub destinations: Vec<VolumeInfo>,
}

impl JobHandle {
    pub fn snapshot(&self) -> Snapshot {
        self.shared.snapshot(self.is_finished())
    }
    pub fn is_finished(&self) -> bool {
        self.thread.lock().as_ref().is_none_or(|t| t.is_finished())
    }
    pub fn pause(&self) {
        self.shared.pause()
    }
    pub fn unpause(&self) {
        self.shared.unpause()
    }
    pub fn cancel(&self) {
        self.shared.cancel()
    }
    pub fn set_speed_limit(&self, bytes_per_sec: Option<u64>) {
        self.shared.set_limit(bytes_per_sec)
    }
    /// Wait for the job to end. Returns None if the report was already taken.
    pub fn wait(&self) -> Option<Report> {
        let t = self.thread.lock().take()?;
        Some(t.join().expect("copy job panicked"))
    }
}

/// Check the request and start working on it in the background.
pub fn start(spec: JobSpec) -> io::Result<JobHandle> {
    let job = Job::new(spec)?;
    let t = &job.tuning;
    let tuning = if t.serial {
        format!("one file at a time{}", if t.same_spindle { ", large batches for a shared disk" } else { "" })
    } else {
        format!("{} small files at once, {} x {} MB in flight for large files", t.workers, t.queue_depth, t.chunk >> 20)
    };
    Ok(JobHandle {
        shared: job.shared.clone(),
        tuning,
        sources: job.src_volumes.clone(),
        destinations: job.dests.iter().map(|d| d.volume.clone()).collect(),
        thread: Mutex::new(Some(thread::Builder::new().name("slipstream-job".into()).spawn(move || job.run())?)),
    })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub new_files: u64,
    pub replaced: u64,
    pub skipped: u64,
    pub bytes: u64,
    /// Files and folders Mirror would remove from the destinations.
    pub removed: Vec<String>,
    pub problems: Vec<String>,
    /// Destinations without room for the job, with the bytes missing.
    pub short_of_space: Vec<(String, u64)>,
}

/// Work out what a job would do, without touching anything.
pub fn preview(spec: JobSpec) -> io::Result<Preview> {
    let job = Job::new(spec)?;
    let mut emit = |_| {};
    let mut sc = Scanner::new(&job, true, &mut emit)?;
    sc.run()?;
    let renames = |i: usize| {
        job.spec.operation == Operation::Move && job.dests.len() == 1
            && job.src_volumes.iter().all(|v| v.same_volume(&job.dests[i].volume))
    };
    let short_of_space = job
        .dests
        .iter()
        .enumerate()
        .filter(|(i, _)| !renames(*i))
        .filter_map(|(i, d)| {
            let missing = sc.needed[i].saturating_sub(win::free_space(&d.volume.root)?);
            (missing > 0).then(|| (win::display(&d.path), missing))
        })
        .collect();
    let problems = job.records.lock().iter().filter(|r| r.status == FileStatus::Failed)
        .map(|r| format!("{}: {}", r.path, r.message.as_deref().unwrap_or(""))).collect();
    Ok(Preview {
        new_files: sc.new_files,
        replaced: sc.replaced,
        skipped: job.shared.files_skipped.load(Relaxed),
        bytes: job.shared.bytes_total.load(Relaxed),
        removed: sc.extras.iter().map(|x| x.rel.clone()).collect(),
        problems,
        short_of_space,
    })
}
