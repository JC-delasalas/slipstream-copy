//! Walks the sources, compares them with each destination and emits only the work that is needed.
use crate::job::{FileTask, Job, Target};
use crate::options::*;
use crate::report::FileStatus;
use crate::win;
use crate::{PARTIAL_SUFFIX, REMOVED_DIR};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::*;
use std::time::SystemTime;

const TICKS_PER_SEC: u64 = 10_000_000;

pub struct FilterSet {
    include: Option<GlobSet>,
    exclude: GlobSet,
    min: u64,
    max: u64,
    after: u64,
    before: u64,
}

fn globs(list: &[String]) -> io::Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in list {
        let p = p.trim().replace('\\', "/");
        let p = p.trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        // A bare name such as "*.tmp" applies at any depth. A leading slash pins it to the top.
        let p = if let Some(top) = p.strip_prefix('/') {
            top.to_string()
        } else if p.contains('/') {
            p.to_string()
        } else {
            format!("**/{p}")
        };
        let g = GlobBuilder::new(&p)
            .case_insensitive(true)
            .literal_separator(true)
            .build()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("Filter not understood: {e}")))?;
        b.add(g);
    }
    b.build().map_err(io::Error::other)
}

impl FilterSet {
    pub fn new(f: &Filters) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() + 11_644_473_600);
        let ago = |days: f64| now.saturating_sub((days.max(0.0) * 86400.0) as u64) * TICKS_PER_SEC;
        let any = f.include.iter().any(|p| !p.trim().is_empty());
        Ok(Self {
            include: if any { Some(globs(&f.include)?) } else { None },
            exclude: globs(&f.exclude)?,
            min: f.min_size.unwrap_or(0),
            max: f.max_size.unwrap_or(u64::MAX),
            after: f.newer_than_days.map_or(0, ago),
            before: f.older_than_days.map_or(u64::MAX, ago),
        })
    }
    fn excluded(&self, rel: &str) -> bool {
        self.exclude.is_match(rel)
    }
    fn wants_file(&self, rel: &str, m: &Metadata) -> bool {
        let (size, t) = (m.len(), m.last_write_time());
        !self.excluded(rel)
            && self.include.as_ref().is_none_or(|g| g.is_match(rel))
            && (self.min..=self.max).contains(&size)
            && t >= self.after
            && t <= self.before
    }
}

/// Case-folded the way NTFS does it: one character at a time, never changing length.
fn key(name: &OsStr) -> Vec<u16> {
    let up = |u: u16| {
        let Some(c) = char::from_u32(u as u32) else { return u };
        let mut it = c.to_uppercase();
        match (it.next(), it.next()) {
            (Some(c), None) if (c as u32) < 0x10000 => c as u16,
            _ => u,
        }
    };
    name.encode_wide().map(up).collect()
}

struct Existing {
    size: u64,
    modified: u64,
    dir: bool,
    link: bool,
}

struct DestDir {
    idx: usize,
    path: PathBuf,
    /// None until the folder is known to exist.
    made: bool,
    entries: HashMap<Vec<u16>, Existing>,
}

pub struct MadeDir {
    pub path: PathBuf,
    pub src: PathBuf,
    pub created: u64,
    pub modified: u64,
    pub attrs: u32,
}

pub struct Extra {
    pub dest: usize,
    pub path: PathBuf,
    pub rel: String,
}

struct Pending {
    src: PathBuf,
    rel: String,
    meta: Option<Metadata>,
    dests: Vec<(usize, PathBuf, bool)>,
}

pub struct Scanner<'a> {
    job: &'a Job,
    filters: FilterSet,
    dry: bool,
    emit: &'a mut dyn FnMut(FileTask),
    stack: Vec<Pending>,
    /// Relative paths already spoken for, tracked only when sources could collide.
    claimed: Option<HashSet<Vec<u16>>>,
    pub made: Vec<MadeDir>,
    pub source_dirs: Vec<PathBuf>,
    pub extras: Vec<Extra>,
    pub new_files: u64,
    pub replaced: u64,
    pub needed: Vec<u64>,
    /// Some folder could not be read, so nothing may be removed on its account.
    pub incomplete: bool,
}

fn join(rel: &str, name: &OsStr) -> String {
    let name = name.to_string_lossy();
    if rel.is_empty() { name.into_owned() } else { format!("{rel}/{name}") }
}

impl<'a> Scanner<'a> {
    pub fn new(job: &'a Job, dry: bool, emit: &'a mut dyn FnMut(FileTask)) -> io::Result<Self> {
        let mut names = HashSet::new();
        let collide = job.sources.len() > 1
            && (job.contents_only() || job.sources.iter().any(|s| !names.insert(key(&top_name(s)))));
        Ok(Self {
            job,
            filters: FilterSet::new(&job.spec.filters)?,
            dry,
            emit,
            stack: vec![],
            claimed: collide.then(HashSet::new),
            made: vec![],
            source_dirs: vec![],
            extras: vec![],
            new_files: 0,
            replaced: 0,
            needed: vec![0; job.dests.len()],
            incomplete: false,
        })
    }

    pub fn run(&mut self) -> io::Result<()> {
        for src in &self.job.sources {
            let roots = || self.job.dests.iter().enumerate();
            let meta = match std::fs::metadata(src) {
                Ok(m) => m,
                Err(e) => {
                    self.fail(src, win::display(src), &e.to_string());
                    continue;
                }
            };
            if meta.is_dir() && self.job.contents_only() {
                let dests = roots().map(|(i, d)| (i, d.path.clone(), d.path.exists())).collect();
                self.stack.push(Pending { src: src.clone(), rel: String::new(), meta: None, dests });
            } else {
                let mut dests: Vec<DestDir> = roots().map(|(i, d)| (i, d.path.clone())).collect::<Vec<_>>()
                    .into_iter().map(|(i, p)| self.open_dest(i, p.clone(), p.exists())).collect();
                self.entry(src, &top_name(src), "", meta, false, &mut dests);
            }
            while let Some(p) = self.stack.pop() {
                self.job.shared.check()?;
                self.folder(p)?;
            }
        }
        Ok(())
    }

    fn fail(&mut self, src: &Path, rel: String, why: &str) {
        self.incomplete = true;
        self.job.shared.files_total.fetch_add(1, Relaxed);
        self.job.record(src, rel, 0, FileStatus::Failed, None, Some(why.to_string()));
    }

    fn open_dest(&mut self, idx: usize, path: PathBuf, exists: bool) -> DestDir {
        let mut entries = HashMap::new();
        if exists {
            // One listing answers for every file in the folder. Over a network that is far
            // cheaper than asking about each file.
            match std::fs::read_dir(&path) {
                Ok(list) => {
                    for e in list.flatten() {
                        if let Ok(m) = e.metadata() {
                            entries.insert(key(&e.file_name()), Existing {
                                size: m.len(),
                                modified: m.last_write_time(),
                                dir: m.is_dir(),
                                link: m.file_type().is_symlink(),
                            });
                        }
                    }
                }
                Err(e) => self.fail(&path, win::display(&path), &format!("Could not list the destination folder: {e}")),
            }
        }
        DestDir { idx, path, made: exists, entries }
    }

    fn folder(&mut self, p: Pending) -> io::Result<()> {
        let list = match std::fs::read_dir(&p.src) {
            Ok(l) => l,
            Err(e) => {
                self.fail(&p.src, p.rel, &format!("Could not open the folder: {e}"));
                return Ok(());
            }
        };
        let mut dests: Vec<DestDir> = p.dests.into_iter().map(|(i, path, ex)| self.open_dest(i, path, ex)).collect();
        if let Some(m) = &p.meta {
            self.source_dirs.push(p.src.clone());
            // With an include filter, a folder is made only once something lands in it.
            if self.filters.include.is_none() {
                for d in &mut dests {
                    self.ensure(d, &p.src, &p.rel, Some(m));
                }
            }
        } else {
            for d in &mut dests {
                self.ensure(d, &p.src, &p.rel, None);
            }
        }
        let mut seen = HashSet::new();
        let mut files = 0u32;
        for e in list {
            let (name, meta) = match e.and_then(|e| Ok((e.file_name(), e.metadata()?))) {
                Ok(x) => x,
                Err(e) => {
                    self.fail(&p.src, p.rel.clone(), &format!("Could not read a folder entry: {e}"));
                    continue;
                }
            };
            files += 1;
            if files.is_multiple_of(256) {
                self.job.shared.check()?;
            }
            let src = p.src.join(&name);
            if !seen.insert(key(&name)) {
                self.fail(&src, join(&p.rel, &name), "Another file here has the same name apart from upper and lower case");
                continue;
            }
            let link = meta.file_type().is_symlink();
            self.entry(&src, &name, &p.rel, meta, link, &mut dests);
        }
        // Anything the source has, filtered out or not, is never treated as extra.
        if self.job.spec.operation == Operation::Mirror {
            for d in &mut dests {
                if d.entries.keys().all(|k| seen.contains(k)) {
                    continue;
                }
                let Ok(list) = (if d.made { std::fs::read_dir(&d.path) } else { continue }) else { continue };
                for e in list.flatten() {
                    let name = e.file_name();
                    let k = key(&name);
                    let rel = join(&p.rel, &name);
                    let ours = name.to_string_lossy();
                    if d.entries.contains_key(&k)
                        && !seen.contains(&k)
                        && !self.filters.excluded(&rel)
                        && ours != REMOVED_DIR
                        && !ours.ends_with(PARTIAL_SUFFIX)
                    {
                        self.extras.push(Extra { dest: d.idx, path: d.path.join(&name), rel });
                    }
                }
            }
        }
        Ok(())
    }

    /// Create the folder if it is not there yet. Failure surfaces on the files that need it.
    fn ensure(&mut self, d: &mut DestDir, src: &Path, rel: &str, meta: Option<&Metadata>) {
        if d.made {
            return;
        }
        d.made = true;
        if self.dry {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&d.path) {
            self.fail(src, rel.to_string(), &format!("Could not create {}: {e}", win::display(&d.path)));
            return;
        }
        let m = meta.cloned().or_else(|| std::fs::metadata(src).ok());
        if let (false, Some(m)) = (rel.is_empty(), m) {
            self.made.push(MadeDir {
                path: d.path.clone(),
                src: src.to_path_buf(),
                created: m.creation_time(),
                modified: m.last_write_time(),
                attrs: m.file_attributes(),
            });
        }
    }

    fn entry(&mut self, src: &Path, name: &OsStr, parent: &str, meta: Metadata, link: bool, dests: &mut [DestDir]) {
        let rel = join(parent, name);
        if link {
            if self.job.spec.links == Links::Copy && !self.filters.excluded(&rel) {
                self.link(src, name, parent, rel, dests);
            }
            return;
        }
        let k = key(name);
        if meta.is_dir() {
            if self.filters.excluded(&rel) {
                return;
            }
            let mut next = vec![];
            for d in dests.iter() {
                match d.entries.get(&k) {
                    Some(e) if !e.dir => {
                        self.fail(src, rel.clone(), "A file with this folder's name is in the way at the destination");
                    }
                    e => next.push((d.idx, d.path.join(name), e.is_some())),
                }
            }
            if !next.is_empty() {
                self.stack.push(Pending { src: src.to_path_buf(), rel, meta: Some(meta), dests: next });
            }
            return;
        }
        if !self.filters.wants_file(&rel, &meta) {
            return;
        }
        let duplicate = match &mut self.claimed {
            Some(c) => !c.insert(key(OsStr::new(&rel))),
            None => false,
        };
        if duplicate && self.job.spec.conflict != Conflict::KeepBoth {
            self.fail(src, rel, "Another source has a file with the same name");
            return;
        }
        let (size, modified) = (meta.len(), meta.last_write_time());
        let mut targets = vec![];
        let mut problem = None;
        for d in dests.iter_mut() {
            let mut path = d.path.join(name);
            let mut exists = false;
            let found = d.entries.get(&k);
            if found.is_some() || duplicate {
                let same_file = key(path.as_os_str()) == key(src.as_os_str());
                if found.is_some_and(|e| e.dir) {
                    problem = Some("A folder with this file's name is in the way at the destination");
                    continue;
                }
                if same_file && self.job.spec.conflict != Conflict::KeepBoth {
                    problem = Some("The source and destination are the same file");
                    continue;
                }
                let slack = if self.job.dests[d.idx].volume.coarse_times() { 2 * TICKS_PER_SEC } else { 10 };
                let write = match (self.job.spec.conflict, found) {
                    (Conflict::KeepBoth, _) => {
                        let free = free_name(name, |n| {
                            d.entries.contains_key(&key(n))
                                || self.claimed.as_mut().is_some_and(|c| !c.insert(key(OsStr::new(&join(parent, n)))))
                        });
                        d.entries.insert(key(&free), Existing { size, modified, dir: false, link: false });
                        path = d.path.join(free);
                        true
                    }
                    (_, None) => true,
                    (Conflict::Skip, _) => false,
                    (Conflict::Overwrite, _) => { exists = true; true }
                    (Conflict::Newer, Some(e)) => { exists = true; modified > e.modified.saturating_add(slack) }
                    (Conflict::Update, Some(e)) => {
                        exists = true;
                        e.link || e.size != size || e.modified.abs_diff(modified) > slack
                    }
                };
                if !write {
                    continue;
                }
            }
            self.ensure(d, src.parent().unwrap_or(src), parent, None);
            if exists { self.replaced += 1 } else { self.new_files += 1 }
            self.needed[d.idx] += size;
            targets.push(Target { path, dest: d.idx, exists });
        }
        if let Some(why) = problem {
            self.fail(src, rel.clone(), why);
            if targets.is_empty() {
                return;
            }
        }
        let sh = &self.job.shared;
        sh.files_total.fetch_add(1, Relaxed);
        if targets.is_empty() {
            sh.files_skipped.fetch_add(1, Relaxed);
            self.job.record(src, rel, size, FileStatus::Skipped, None, None);
            return;
        }
        let n = targets.len() as u64;
        sh.bytes_total.fetch_add(size * n, Relaxed);
        sh.verify_total.fetch_add(size * self.job.verify_passes(n), Relaxed);
        (self.emit)(FileTask {
            src: src.to_path_buf(),
            rel,
            size,
            counted: size.into(),
            modified,
            created: meta.creation_time(),
            attrs: meta.file_attributes(),
            // Moving is only safe once every destination has the file, skipped ones included.
            partial_move: n < self.job.dests.len() as u64,
            targets,
        });
    }

    fn link(&mut self, src: &Path, name: &OsStr, parent: &str, rel: String, dests: &mut [DestDir]) {
        self.job.shared.files_total.fetch_add(1, Relaxed);
        let mut outcome = FileStatus::Skipped;
        for d in dests.iter_mut() {
            if d.entries.contains_key(&key(name)) {
                continue;
            }
            self.new_files += 1;
            if self.dry {
                continue;
            }
            self.ensure(d, src.parent().unwrap_or(src), parent, None);
            if let Err(e) = crate::win::copy_link(src, &d.path.join(name)) {
                self.job.record(src, rel, 0, FileStatus::Failed, None, Some(format!("Could not recreate the link: {e}")));
                return;
            }
            outcome = FileStatus::Copied;
        }
        if outcome == FileStatus::Skipped {
            self.job.shared.files_skipped.fetch_add(1, Relaxed);
        } else if self.job.spec.operation == Operation::Move {
            let _ = std::fs::remove_file(src).or_else(|_| std::fs::remove_dir(src));
        }
        self.job.record(src, rel, 0, outcome, None, None);
    }
}

/// The name a source gets inside the destination. A whole drive is named after its letter.
pub fn top_name(p: &Path) -> std::ffi::OsString {
    p.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| {
        let s: String = win::display(p).chars().filter(|c| c.is_alphanumeric()).collect();
        if s.is_empty() { "copy".into() } else { s.into() }
    })
}

fn free_name(name: &OsStr, mut taken: impl FnMut(&OsStr) -> bool) -> std::ffi::OsString {
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or(name);
    (2u32..)
        .map(|i| {
            let mut s = stem.to_os_string();
            s.push(format!(" ({i})"));
            if let Some(x) = p.extension() {
                s.push(".");
                s.push(x);
            }
            s
        })
        .find(|s| !taken(s))
        .unwrap()
}
