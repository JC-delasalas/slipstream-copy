//! Finds out what kind of storage a path lives on, so each job can be tuned to it.
use crate::win::{last, wide};
use serde::Serialize;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::IO::DeviceIoControl;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    Nvme,
    Ssd,
    HardDisk,
    Network,
    /// USB sticks, memory cards and anything that would not say.
    Other,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    pub root: PathBuf,
    pub kind: MediaKind,
    pub file_system: String,
    /// Same number means same physical drive.
    pub disk: Option<u32>,
    /// Server name, for network paths.
    pub server: Option<String>,
    pub named_streams: bool,
    pub block_clone: bool,
}

/// The nearest folder that exists, with links and mapped drives resolved.
pub fn resolve(p: &Path) -> io::Result<PathBuf> {
    let mut tail = vec![];
    let mut cur = p;
    loop {
        match std::fs::canonicalize(cur) {
            Ok(mut c) => {
                c.extend(tail.iter().rev());
                return Ok(c);
            }
            Err(e) => match (cur.parent(), cur.file_name()) {
                (Some(up), Some(name)) if e.kind() == io::ErrorKind::NotFound => {
                    tail.push(name);
                    cur = up;
                }
                _ => return Err(e),
            },
        }
    }
}

fn existing(p: &Path) -> &Path {
    p.ancestors().find(|a| a.exists()).unwrap_or(p)
}

impl VolumeInfo {
    pub fn of(path: &Path) -> io::Result<Self> {
        let real = std::fs::canonicalize(existing(path))?;
        let text = real.to_string_lossy().into_owned();
        let server = text
            .strip_prefix(r"\\?\UNC\")
            .and_then(|r| r.split('\\').next())
            .map(|s| s.to_lowercase());

        let mut root = vec![0u16; 1024];
        if unsafe { GetVolumePathNameW(wide(&real).as_ptr(), root.as_mut_ptr(), 1024) } == 0 {
            return last();
        }
        let (mut flags, mut fs) = (0u32, [0u16; 64]);
        unsafe {
            GetVolumeInformationW(
                root.as_ptr(), null_mut(), 0, null_mut(), null_mut(), &mut flags, fs.as_mut_ptr(), 64,
            )
        };
        let str16 = |s: &[u16]| String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())]);
        let root_text = str16(&root);
        const NAMED_STREAMS: u32 = 0x0004_0000;
        const BLOCK_REFCOUNTING: u32 = 0x0800_0000;
        let mut v = VolumeInfo {
            root: root_text.clone().into(),
            kind: if server.is_some() { MediaKind::Network } else { MediaKind::Other },
            file_system: str16(&fs),
            disk: None,
            server,
            named_streams: flags & NAMED_STREAMS != 0,
            block_clone: flags & BLOCK_REFCOUNTING != 0,
        };
        if v.kind == MediaKind::Other {
            v.query_device();
        }
        Ok(v)
    }

    fn query_device(&mut self) {
        let mut name = [0u16; 64];
        if unsafe { GetVolumeNameForVolumeMountPointW(wide(&self.root).as_ptr(), name.as_mut_ptr(), 64) } == 0 {
            return;
        }
        let name = String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]);
        // Zero access rights are enough to ask about properties, so no administrator is needed.
        let Ok(dev) = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(name.trim_end_matches('\\'))
        else {
            return;
        };
        unsafe fn ask<I, O>(dev: &std::fs::File, code: u32, input: Option<&I>) -> Option<O> {
            let mut out: O = std::mem::zeroed();
            let mut n = 0;
            let (ip, il) = input.map_or((std::ptr::null(), 0), |i| (i as *const I as _, size_of::<I>() as u32));
            let ok = DeviceIoControl(
                dev.as_raw_handle(), code, ip, il, &mut out as *mut O as _, size_of::<O>() as u32, &mut n, null_mut(),
            );
            (ok != 0).then_some(out)
        }
        let q = |id| STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        unsafe {
            self.disk = ask::<(), STORAGE_DEVICE_NUMBER>(&dev, IOCTL_STORAGE_GET_DEVICE_NUMBER, None)
                .map(|d| d.DeviceNumber);
            let seek: Option<DEVICE_SEEK_PENALTY_DESCRIPTOR> =
                ask(&dev, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q(StorageDeviceSeekPenaltyProperty)));
            let bus: Option<STORAGE_DEVICE_DESCRIPTOR> =
                ask(&dev, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q(StorageDeviceProperty)));
            const USB: i32 = 7;
            const NVME: i32 = 17;
            self.kind = match (seek.map(|s| s.IncursSeekPenalty), bus.map(|b| b.BusType)) {
                (_, Some(NVME)) => MediaKind::Nvme,
                (Some(true), _) => MediaKind::HardDisk,
                (Some(false), Some(USB)) => MediaKind::Other,
                (Some(false), _) => MediaKind::Ssd,
                _ => MediaKind::Other,
            };
        }
    }

    pub fn same_volume(&self, o: &Self) -> bool {
        self.root == o.root
    }
    /// Whether the file system keeps times only to 2 seconds, or may round them.
    pub fn coarse_times(&self) -> bool {
        self.kind == MediaKind::Network || self.file_system.to_uppercase().contains("FAT")
    }
}

/// How hard to push, given where the data comes from and goes to.
#[derive(Clone, Debug, PartialEq)]
pub struct Tuning {
    pub workers: usize,
    pub queue_depth: usize,
    pub chunk: usize,
    /// Large files copied at once.
    pub large_lanes: usize,
    /// Do everything on one thread, in order: a disk head cannot be in two places.
    pub serial: bool,
    /// Read a big batch, then write it, because source and destination share a disk head.
    pub same_spindle: bool,
}

const MIB: usize = 1 << 20;

pub fn tune(src: &[VolumeInfo], dst: &[VolumeInfo]) -> Tuning {
    use MediaKind::*;
    let has = |k| src.iter().chain(dst).any(|v| v.kind == k);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let same_spindle = src.iter().filter(|v| v.kind == HardDisk).any(|s| {
        dst.iter().any(|d| d.kind == HardDisk && s.disk.is_some() && s.disk == d.disk)
    });
    let base = Tuning { workers: 1, queue_depth: 4, chunk: 2 * MIB, large_lanes: 1, serial: false, same_spindle };
    if same_spindle {
        Tuning { chunk: 4 * MIB, serial: true, ..base }
    } else if has(HardDisk) {
        Tuning { serial: true, ..base }
    } else if has(Network) {
        // Small files are held back by round trips, not bandwidth, so overlap many of them.
        Tuning { workers: 24, queue_depth: 8, large_lanes: 2, ..base }
    } else if has(Other) {
        Tuning { workers: 4, ..base }
    } else {
        // Measured: past about 8 at once, file system and antivirus locks make it slower again.
        Tuning { workers: (cores * 2 / 3).clamp(4, 16), queue_depth: 8, large_lanes: 2, ..base }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn vol(kind: MediaKind, disk: u32) -> VolumeInfo {
        VolumeInfo {
            root: format!("{disk}").into(), kind, file_system: "NTFS".into(), disk: Some(disk),
            server: None, named_streams: true, block_clone: false,
        }
    }
    #[test]
    fn hard_disks_are_never_hit_in_parallel() {
        use MediaKind::*;
        let t = tune(&[vol(HardDisk, 1)], &[vol(HardDisk, 1)]);
        assert!(t.serial && t.same_spindle);
        let t = tune(&[vol(HardDisk, 1)], &[vol(HardDisk, 2)]);
        assert!(t.serial && !t.same_spindle);
        let t = tune(&[vol(Nvme, 1)], &[vol(Nvme, 1)]);
        assert!(!t.serial && !t.same_spindle && t.workers >= 4);
    }
    #[test]
    fn system_drive_is_recognised() {
        let v = VolumeInfo::of(Path::new(r"C:\Windows\no\such\folder")).unwrap();
        assert_eq!(v.root, Path::new(r"\\?\C:\"));
        assert!(v.named_streams && v.server.is_none());
    }
}
