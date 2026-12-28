//! Remembers how far a large file got, so an interrupted copy can continue.
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Checkpoint {
    pub source: PathBuf,
    pub dest: PathBuf,
    pub size: u64,
    pub modified: u64,
    /// Everything before this offset is on the device.
    pub offset: u64,
}

fn slot(dest: &Path) -> Option<PathBuf> {
    let base = std::env::var_os("SLIPSTREAM_DATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("app.slipstream.desktop")))?;
    let key = xxhash_rust::xxh3::xxh3_128(dest.to_string_lossy().to_lowercase().as_bytes());
    Some(base.join("resume").join(format!("{key:032x}.json")))
}

impl Checkpoint {
    pub fn save(&self) {
        // Losing a checkpoint only costs time, so failures are not reported.
        if let Some(p) = slot(&self.dest) {
            let _ = fs::create_dir_all(p.parent().unwrap());
            let tmp = p.with_extension("tmp");
            if fs::write(&tmp, serde_json::to_vec(self).unwrap()).is_ok() {
                let _ = fs::rename(&tmp, &p);
            }
        }
    }
    /// Offset to continue from, or 0 when there is nothing usable for exactly this source file.
    pub fn find(source: &Path, dest: &Path, partial: &Path, size: u64, modified: u64) -> u64 {
        let load = || -> Option<Self> { serde_json::from_slice(&fs::read(slot(dest)?).ok()?).ok() };
        match load() {
            Some(c)
                if c.source == source
                    && c.dest == dest
                    && c.size == size
                    && c.modified == modified
                    && fs::metadata(partial).is_ok_and(|m| m.len() >= c.offset) =>
            {
                c.offset
            }
            _ => 0,
        }
    }
    pub fn clear(dest: &Path) {
        if let Some(p) = slot(dest) {
            let _ = fs::remove_file(p);
        }
    }
}
