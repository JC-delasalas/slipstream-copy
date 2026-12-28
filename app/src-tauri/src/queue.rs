//! Runs jobs in the background. Jobs that share no drive run side by side; the rest take turns.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slipstream_engine::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Queued,
    Running,
    Done,
    /// Ended, but not everything was copied.
    Problems,
    Stopped,
    /// The app closed or the PC lost power while this ran.
    Interrupted,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    id: u64,
    spec: JobSpec,
    state: State,
    finished_at: Option<String>,
    summary: Option<serde_json::Value>,
    error: Option<String>,
}

struct Entry {
    saved: Saved,
    drives: HashSet<String>,
    handle: Option<Arc<JobHandle>>,
    report: Option<Arc<Report>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    id: u64,
    state: State,
    spec: JobSpec,
    snapshot: Option<serde_json::Value>,
    tuning: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
    problems: Vec<Problem>,
    has_report: bool,
}

#[derive(Serialize)]
struct Problem {
    path: String,
    message: String,
}

pub struct Queue {
    file: PathBuf,
    entries: Mutex<Vec<Entry>>,
    when_done: Mutex<String>,
}

pub fn write_json(path: &Path, v: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(tmp, path)
}

fn drives(spec: &JobSpec) -> HashSet<String> {
    spec.sources
        .iter()
        .chain(&spec.destinations)
        .filter_map(|p| VolumeInfo::of(p).ok())
        .map(|v| match (v.disk, v.server) {
            (Some(d), _) => format!("disk {d}"),
            (_, Some(s)) => s,
            _ => v.root.display().to_string(),
        })
        .collect()
}

const KEEP: usize = 50;

impl Queue {
    pub fn open(dir: PathBuf) -> Arc<Self> {
        let file = dir.join("jobs.json");
        let old: Vec<Saved> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let entries = old
            .into_iter()
            .map(|mut s| {
                // Nothing restarts by itself. The person decides.
                if matches!(s.state, State::Running | State::Queued) {
                    s.state = State::Interrupted;
                }
                Entry { saved: s, drives: HashSet::new(), handle: None, report: None }
            })
            .collect();
        let q = Arc::new(Self { file, entries: Mutex::new(entries), when_done: Mutex::new("nothing".into()) });
        let me = q.clone();
        std::thread::spawn(move || loop {
            me.tick();
            std::thread::sleep(Duration::from_millis(100));
        });
        q
    }

    fn save(&self, entries: &[Entry]) {
        let all: Vec<&Saved> = entries.iter().map(|e| &e.saved).collect();
        if let Err(e) = write_json(&self.file, &all) {
            eprintln!("could not save the job list: {e}");
        }
    }

    pub fn add(&self, spec: JobSpec) -> u64 {
        let drives = drives(&spec); // may wait for a drive to wake, so not under the lock
        let mut es = self.entries.lock();
        let id = es.iter().map(|e| e.saved.id).max().unwrap_or(0) + 1;
        let saved = Saved { id, spec, state: State::Queued, finished_at: None, summary: None, error: None };
        es.push(Entry { saved, drives, handle: None, report: None });
        while es.len() > KEEP {
            let Some(i) = es.iter().position(|e| !matches!(e.saved.state, State::Running | State::Queued)) else { break };
            es.remove(i);
        }
        self.save(&es);
        id
    }

    fn tick(&self) {
        let mut es = self.entries.lock();
        let mut changed = false;
        let mut finished = false;
        for e in es.iter_mut() {
            let Some(h) = e.handle.clone().filter(|h| h.is_finished()) else { continue };
            e.handle = None;
            changed = true;
            finished = true;
            let Some(r) = h.wait() else { continue };
            e.saved.state = if r.ok() {
                State::Done
            } else if r.totals.cancelled && r.error.is_none() {
                State::Stopped
            } else {
                State::Problems
            };
            e.saved.error = r.error.clone();
            e.saved.finished_at = Some(r.finished_at.clone());
            e.saved.summary = serde_json::to_value(&r.totals).ok();
            e.report = Some(Arc::new(r));
        }
        let mut busy: HashSet<String> = es.iter().filter(|e| e.handle.is_some()).flat_map(|e| e.drives.clone()).collect();
        for e in es.iter_mut().filter(|e| e.saved.state == State::Queued) {
            let free = busy.is_disjoint(&e.drives);
            // Reserve the drives either way, so a waiting job is not overtaken forever.
            busy.extend(e.drives.iter().cloned());
            if !free {
                continue;
            }
            changed = true;
            match start(e.saved.spec.clone()) {
                Ok(h) => {
                    e.handle = Some(Arc::new(h));
                    e.saved.state = State::Running;
                }
                Err(x) => {
                    e.saved.state = State::Problems;
                    e.saved.error = Some(x.to_string());
                    finished = true;
                }
            }
        }
        if changed {
            self.save(&es);
        }
        let idle = !es.iter().any(|e| matches!(e.saved.state, State::Running | State::Queued));
        // Never power off after a stop the person asked for.
        let stopped = es.last().is_some_and(|e| e.saved.state == State::Stopped);
        drop(es);
        if finished && idle && !stopped {
            let act = std::mem::replace(&mut *self.when_done.lock(), "nothing".into());
            crate::shell::power(&act);
        }
    }

    pub fn view(&self) -> Vec<JobView> {
        self.entries
            .lock()
            .iter()
            .map(|e| JobView {
                id: e.saved.id,
                state: e.saved.state,
                spec: e.saved.spec.clone(),
                snapshot: e.handle.as_ref().and_then(|h| serde_json::to_value(h.snapshot()).ok()).or_else(|| e.saved.summary.clone()),
                tuning: e.handle.as_ref().map(|h| h.tuning.clone()),
                finished_at: e.saved.finished_at.clone(),
                error: e.saved.error.clone(),
                problems: e.report.iter().flat_map(|r| &r.files).filter(|f| f.status == FileStatus::Failed).take(200)
                    .map(|f| Problem { path: f.path.clone(), message: f.message.clone().unwrap_or_default() }).collect(),
                has_report: e.report.is_some(),
            })
            .collect()
    }

    pub fn act(&self, id: u64, action: &str) -> Result<(), String> {
        let mut es = self.entries.lock();
        let i = es.iter().position(|e| e.saved.id == id).ok_or("That job is no longer in the list")?;
        let e = &mut es[i];
        let active = matches!(e.saved.state, State::Running | State::Queued);
        match (action, &e.handle) {
            ("pause", Some(h)) => h.pause(),
            ("resume", Some(h)) => h.unpause(),
            ("stop", Some(h)) => h.cancel(),
            ("stop", None) if active => e.saved.state = State::Stopped,
            ("again", _) if !active => {
                let spec = e.saved.spec.clone();
                es.remove(i);
                drop(es);
                self.add(spec);
                return Ok(());
            }
            ("remove", _) if !active => drop(es.remove(i)),
            _ => return Ok(()), // it finished a moment ago; the next refresh shows that
        }
        self.save(&es);
        Ok(())
    }

    pub fn limit(&self, id: u64, limit: Option<u64>) {
        for e in self.entries.lock().iter_mut().filter(|e| e.saved.id == id) {
            e.saved.spec.speed_limit = limit;
            if let Some(h) = &e.handle {
                h.set_speed_limit(limit);
            }
        }
    }

    pub fn when_done(&self, action: String) {
        *self.when_done.lock() = action;
    }

    pub fn export(&self, id: u64, path: &Path) -> Result<(), String> {
        let r = self.entries.lock().iter().find(|e| e.saved.id == id).and_then(|e| e.report.clone())
            .ok_or("The details of this job are gone. Reports are available until the app closes")?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        let body = match ext.as_str() {
            "csv" => r.to_csv(),
            "json" => r.to_json(),
            "html" => r.to_html(),
            _ => r.to_manifest(),
        };
        std::fs::write(path, body).map_err(|e| e.to_string())
    }
}
