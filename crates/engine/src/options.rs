use crate::hash::HashAlgo;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Copy,
    /// Copy, then delete each source file once every destination has it. A rename when possible.
    Move,
    /// Make the destination match the contents of the source folder, including removals.
    Mirror,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Conflict {
    /// Skip files whose size and modified time match, replace the others.
    Update,
    /// Replace only when the source is newer.
    Newer,
    Overwrite,
    Skip,
    /// Keep the existing file and write the new one as "name (2).ext".
    KeepBoth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Verify {
    Off,
    /// Hash while copying, then re-read each destination from the device and compare.
    Destination,
    /// Also re-read the source, which catches bad reads as well as bad writes.
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Removal {
    /// Move extra files into a dated folder under `.slip-removed` in the destination.
    Archive,
    Permanent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Links {
    /// Recreate symbolic links and junctions as links.
    Copy,
    Skip,
}

/// How to treat the drives. Detection is right almost always, but some USB enclosures hide
/// what is inside them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DriveMode {
    #[default]
    Auto,
    /// At least one side is a hard disk: one file at a time.
    HardDisk,
    /// Both sides are the same hard disk: alternate large reads and large writes.
    SameHardDisk,
    Parallel,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Filters {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Only files modified within this many days.
    pub newer_than_days: Option<f64>,
    /// Only files last modified longer ago than this many days.
    pub older_than_days: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobSpec {
    pub operation: Operation,
    pub sources: Vec<PathBuf>,
    pub destinations: Vec<PathBuf>,
    /// Copy what is inside each source folder instead of the folder itself. Implied by Mirror.
    pub contents_only: bool,
    pub conflict: Conflict,
    pub verify: Verify,
    pub hash: HashAlgo,
    pub filters: Filters,
    pub removal: Removal,
    pub links: Links,
    pub streams: bool,
    pub permissions: bool,
    pub resume: bool,
    pub retries: u32,
    pub retry_wait_ms: u64,
    /// How long to wait for a lost network share or unplugged drive to come back.
    pub reconnect_wait_secs: u64,
    /// Bytes per second. Can be changed while the job runs.
    pub speed_limit: Option<u64>,
    /// Keep a hash of every file even when not verifying, for checksum files.
    pub checksums: bool,
    /// Ask SMB servers to compress traffic (Windows 11 / Server 2022 and later).
    pub smb_compression: bool,
    pub drive_mode: DriveMode,
    /// Overrides for the automatic tuning.
    pub workers: Option<usize>,
    pub queue_depth: Option<usize>,
    pub chunk_mib: Option<usize>,
}

impl Default for JobSpec {
    fn default() -> Self {
        Self {
            operation: Operation::Copy,
            sources: vec![],
            destinations: vec![],
            contents_only: false,
            conflict: Conflict::Update,
            verify: Verify::Off,
            hash: HashAlgo::Xxh3,
            filters: Filters::default(),
            removal: Removal::Archive,
            links: Links::Copy,
            streams: true,
            permissions: false,
            resume: true,
            retries: 3,
            retry_wait_ms: 500,
            reconnect_wait_secs: 300,
            speed_limit: None,
            checksums: false,
            smb_compression: false,
            drive_mode: DriveMode::Auto,
            workers: None,
            queue_depth: None,
            chunk_mib: None,
        }
    }
}
