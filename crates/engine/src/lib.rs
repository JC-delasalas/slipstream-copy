//! Slipstream copy engine: drive-aware, verified, resumable file transfer for Windows.
mod buffer;
mod control;
mod hash;
mod job;
mod large;
mod options;
mod report;
mod resume;
mod scan;
mod small;
mod volume;
mod win;

pub use control::Snapshot;
pub use hash::{hash_file, HashAlgo, Hasher};
pub use job::{preview, start, JobHandle, Preview};
pub use options::*;
pub use report::{check_manifest, FileRecord, FileStatus, ManifestResult, Report};
pub use volume::{MediaKind, VolumeInfo};

/// Suffix of a file that is still being written. It is renamed only when complete (and verified).
pub const PARTIAL_SUFFIX: &str = ".slip-partial";
/// Where Mirror puts files that no longer exist in the source, unless told to delete them.
pub const REMOVED_DIR: &str = ".slip-removed";
