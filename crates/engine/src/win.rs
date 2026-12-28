//! Thin, safe wrappers over the Win32 calls that `std` does not cover.
use crate::control::Shared;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::IO::*;

pub const ATTR_SPECIAL: u32 = FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_SPARSE_FILE;
const SETTABLE: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

pub fn last<T>() -> io::Result<T> {
    Err(io::Error::last_os_error())
}

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Absolute path in `\\?\` form, which lifts the 260-character limit everywhere.
pub fn verbatim(p: &Path) -> io::Result<PathBuf> {
    let raw = p.to_string_lossy();
    if raw.starts_with(r"\\?\") {
        return Ok(p.to_path_buf());
    }
    let abs = std::path::absolute(p)?;
    let mut out = std::ffi::OsString::new();
    let text = abs.to_string_lossy();
    if text.starts_with(r"\\.\") {
        return Ok(abs);
    }
    if text.starts_with(r"\\") {
        out.push(r"\\?\UNC\");
        let units: Vec<u16> = abs.as_os_str().encode_wide().skip(2).collect();
        out.push(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&units));
    } else {
        out.push(r"\\?\");
        out.push(abs.as_os_str());
    }
    Ok(out.into())
}

/// The path as a person would write it.
pub fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(r) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{r}")
    } else if let Some(r) = s.strip_prefix(r"\\?\") {
        r.to_string()
    } else {
        s.into_owned()
    }
}

const SHARE_READ_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub fn open_seq(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_ALL)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(p)
}

pub fn open_overlapped_read(p: &Path, direct: bool) -> io::Result<File> {
    let f = FILE_FLAG_OVERLAPPED
        | if direct { FILE_FLAG_NO_BUFFERING } else { FILE_FLAG_SEQUENTIAL_SCAN };
    OpenOptions::new().read(true).share_mode(SHARE_READ_ALL).custom_flags(f).open(p)
}

pub fn open_overlapped_write(p: &Path, direct: bool, fresh: bool) -> io::Result<File> {
    let f = FILE_FLAG_OVERLAPPED | if direct { FILE_FLAG_NO_BUFFERING } else { 0 };
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(fresh)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(f)
        .open(p)
}

/// Set times (FILETIME ticks, 0 leaves a value alone) and attributes in one call.
pub fn set_basic(f: &File, created: u64, modified: u64, attrs: Option<u32>) -> io::Result<()> {
    let info = FILE_BASIC_INFO {
        CreationTime: created as i64,
        LastAccessTime: 0,
        LastWriteTime: modified as i64,
        ChangeTime: 0,
        FileAttributes: match attrs {
            None => 0,
            Some(a) if a & SETTABLE == 0 => FILE_ATTRIBUTE_NORMAL,
            Some(a) => a & SETTABLE,
        },
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            f.as_raw_handle(),
            FileBasicInfo,
            &info as *const _ as _,
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 { last() } else { Ok(()) }
}

/// Open a file or folder just to change its metadata.
pub fn open_meta(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .share_mode(SHARE_READ_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(p)
}

/// Rename over an existing file, clearing a read-only flag that would block it.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let go = || {
        let ok = unsafe {
            MoveFileExW(
                wide(from).as_ptr(),
                wide(to).as_ptr(),
                MOVEFILE_REPLACE_EXISTING,
            )
        };
        if ok == 0 { last() } else { Ok(()) }
    };
    go().or_else(|e| {
        if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && clear_readonly(to)? {
            go()
        } else {
            Err(e)
        }
    })
}

/// Returns whether the flag was set.
pub fn clear_readonly(p: &Path) -> io::Result<bool> {
    unsafe {
        let w = wide(p);
        let a = GetFileAttributesW(w.as_ptr());
        if a == INVALID_FILE_ATTRIBUTES || a & FILE_ATTRIBUTE_READONLY == 0 {
            return Ok(false);
        }
        if SetFileAttributesW(w.as_ptr(), a & !FILE_ATTRIBUTE_READONLY) == 0 {
            return last();
        }
        Ok(true)
    }
}

pub fn delete_file(p: &Path) -> io::Result<()> {
    std::fs::remove_file(p).or_else(|e| if clear_readonly(p)? { std::fs::remove_file(p) } else { Err(e) })
}

/// Names of the alternate data streams of an open file, such as `:Zone.Identifier:$DATA`.
pub fn streams(f: &File) -> io::Result<Vec<String>> {
    let mut buf = vec![0u64; 512];
    loop {
        let ok = unsafe {
            GetFileInformationByHandleEx(
                f.as_raw_handle(),
                FileStreamInfo,
                buf.as_mut_ptr() as _,
                (buf.len() * 8) as u32,
            )
        };
        if ok != 0 {
            break;
        }
        match unsafe { GetLastError() } {
            ERROR_HANDLE_EOF => return Ok(vec![]),
            ERROR_MORE_DATA if buf.len() < 1 << 20 => buf = vec![0u64; buf.len() * 4],
            // The file system has no notion of streams.
            ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION => return Ok(vec![]),
            e => return Err(io::Error::from_raw_os_error(e as i32)),
        }
    }
    let mut out = vec![];
    let base = buf.as_ptr() as *const u8;
    let mut off = 0usize;
    loop {
        unsafe {
            let e = base.add(off) as *const FILE_STREAM_INFO;
            let len = (*e).StreamNameLength as usize / 2;
            let name = std::slice::from_raw_parts(std::ptr::addr_of!((*e).StreamName) as *const u16, len);
            let name = String::from_utf16_lossy(name);
            if name != "::$DATA" {
                out.push(name);
            }
            if (*e).NextEntryOffset == 0 {
                return Ok(out);
            }
            off += (*e).NextEntryOffset as usize;
        }
    }
}

pub fn copy_streams(src: &File, from: &Path, to: &Path) -> io::Result<()> {
    for name in streams(src)? {
        let at = |p: &Path| {
            let mut s = p.as_os_str().to_os_string();
            s.push(&name);
            PathBuf::from(s)
        };
        io::copy(&mut open_seq(&at(from))?, &mut File::create(at(to))?)?;
    }
    Ok(())
}

/// Copy the access list, keeping whether it is cut off from inheritance.
pub fn copy_permissions(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::*;
    use windows_sys::Win32::Security::*;
    unsafe {
        let mut dacl: *mut ACL = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        let e = GetNamedSecurityInfoW(
            wide(from).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        );
        if e != 0 {
            return Err(io::Error::from_raw_os_error(e as i32));
        }
        let (mut control, mut rev) = (0u16, 0u32);
        GetSecurityDescriptorControl(sd, &mut control, &mut rev);
        let inherit = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let e = SetNamedSecurityInfoW(
            wide(to).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | inherit,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        );
        LocalFree(sd as _);
        if e != 0 { Err(io::Error::from_raw_os_error(e as i32)) } else { Ok(()) }
    }
}

struct Progress<'a> {
    shared: &'a Shared,
    on: &'a dyn Fn(u64),
}

unsafe extern "system" fn progress(
    _total: i64,
    moved: i64,
    _ss: i64,
    _sm: i64,
    _n: u32,
    _reason: u32,
    _a: HANDLE,
    _b: HANDLE,
    data: *const core::ffi::c_void,
) -> u32 {
    let p = &*(data as *const Progress);
    (p.on)(moved as u64);
    if p.shared.check().is_err() { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
}

unsafe extern "system" fn stamp(
    _total: i64,
    _moved: i64,
    _ss: i64,
    _sm: i64,
    stream: u32,
    reason: u32,
    _src: HANDLE,
    dst: HANDLE,
    created: *const core::ffi::c_void,
) -> u32 {
    if stream == 1 && reason == CALLBACK_STREAM_SWITCH {
        let info = FILE_BASIC_INFO {
            CreationTime: *(created as *const i64),
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: 0,
        };
        // Best effort: some network servers do not store creation times.
        SetFileInformationByHandle(dst, FileBasicInfo, &info as *const _ as _, size_of::<FILE_BASIC_INFO>() as u32);
    }
    PROGRESS_QUIET // no more calls needed
}

/// Copy a small file in one call. Fails if the target already exists.
/// Windows keeps everything except the creation time. That is set through the handle the copy
/// already has open, because opening each new file again would triple the time taken.
pub fn plain_copy(from: &Path, to: &Path, created: u64) -> io::Result<()> {
    let created = created as i64;
    let ok = unsafe {
        CopyFileExW(
            wide(from).as_ptr(),
            wide(to).as_ptr(),
            Some(stamp),
            &created as *const i64 as _,
            null_mut(),
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    if ok == 0 { last() } else { Ok(()) }
}

/// Let Windows do the copy. It block-clones on ReFS/Dev Drive, and offloads to the server when
/// both ends are on the same SMB server, so no data crosses the network.
pub fn system_copy(
    from: &Path,
    to: &Path,
    compress: bool,
    shared: &Shared,
    on: &dyn Fn(u64),
) -> io::Result<()> {
    const REQUEST_COMPRESSED_TRAFFIC: u32 = 0x1000_0000;
    const ENABLE_SPARSE_COPY: u32 = 0x2000_0000;
    let run = |flags: u32| {
        let data = Progress { shared, on };
        let mut cancel = 0;
        let ok = unsafe {
            CopyFileExW(
                wide(from).as_ptr(),
                wide(to).as_ptr(),
                Some(progress),
                &data as *const _ as _,
                &mut cancel,
                flags,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        Err(if shared.is_cancelled() { crate::control::cancelled() } else { e })
    };
    let extra = ENABLE_SPARSE_COPY | if compress { REQUEST_COMPRESSED_TRAFFIC } else { 0 };
    // Older Windows versions reject flags they do not know.
    run(extra).or_else(|e| match e.raw_os_error().map(|c| c as u32) {
        Some(ERROR_INVALID_PARAMETER) => run(0),
        _ => Err(e),
    })
}

/// What went wrong decides what to do about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The drive or share went away: wait for it, then carry on.
    Disconnected,
    /// Nothing more can be written: stop the job.
    Full,
    /// Trying again will not help.
    Permanent,
    /// Worth another try, such as a file briefly locked.
    Transient,
    Cancelled,
}

pub fn classify(e: &io::Error) -> Trouble {
    if e.kind() == io::ErrorKind::Interrupted {
        return Trouble::Cancelled;
    }
    match e.raw_os_error().map(|c| c as u32) {
        Some(21 | 51 | 53 | 55 | 59 | 64 | 67 | 121 | 433 | 1167 | 1231 | 1232 | 1235 | 1236 | 2250) => {
            Trouble::Disconnected
        }
        Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL | ERROR_DISK_QUOTA_EXCEEDED) => Trouble::Full,
        Some(
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_ACCESS_DENIED | ERROR_INVALID_NAME
            | ERROR_WRITE_PROTECT | ERROR_FILE_TOO_LARGE | ERROR_PRIVILEGE_NOT_HELD,
        ) => Trouble::Permanent,
        _ => Trouble::Transient,
    }
}

/// One in-flight overlapped transfer. `B` owns the memory, so it cannot be freed early:
/// dropping an unfinished transfer cancels it and waits for the kernel to let go.
pub struct Transfer<B> {
    ov: Box<OVERLAPPED>,
    file: HANDLE,
    buf: Option<B>,
    pub offset: u64,
    pub len: usize,
    done: bool,
}
unsafe impl<B: Send> Send for Transfer<B> {}

impl<B> Transfer<B> {
    fn new(f: &File, offset: u64, len: usize, buf: B) -> io::Result<Self> {
        let ev = unsafe { CreateEventW(null(), 1, 0, null()) };
        if ev.is_null() {
            return last();
        }
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.Anonymous.Anonymous.Offset = offset as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        ov.hEvent = ev;
        Ok(Self { ov: Box::new(ov), file: f.as_raw_handle(), buf: Some(buf), offset, len, done: false })
    }

    /// # Safety
    /// `ptr` must point into memory owned by `buf`, be valid for `len` bytes, and `f` must
    /// outlive the returned value.
    pub unsafe fn read(f: &File, offset: u64, ptr: *mut u8, len: usize, buf: B) -> io::Result<Self> {
        let mut t = Self::new(f, offset, len, buf)?;
        let ok = ReadFile(t.file, ptr, len as u32, null_mut(), &mut *t.ov);
        t.issued(ok)
    }

    /// # Safety
    /// As for [`Transfer::read`].
    pub unsafe fn write(f: &File, offset: u64, ptr: *const u8, len: usize, buf: B) -> io::Result<Self> {
        let mut t = Self::new(f, offset, len, buf)?;
        let ok = WriteFile(t.file, ptr, len as u32, null_mut(), &mut *t.ov);
        t.issued(ok)
    }

    fn issued(mut self, ok: i32) -> io::Result<Self> {
        if ok == 0 {
            match unsafe { GetLastError() } {
                ERROR_IO_PENDING => {}
                e => {
                    self.done = true; // never started
                    return Err(io::Error::from_raw_os_error(e as i32));
                }
            }
        }
        Ok(self)
    }

    /// Wait for completion. Returns the buffer and the bytes moved (0 at end of file).
    pub fn wait(mut self) -> io::Result<(B, usize)> {
        let mut n = 0u32;
        let ok = unsafe { GetOverlappedResult(self.file, &*self.ov, &mut n, 1) };
        let err = if ok == 0 { Some(io::Error::last_os_error()) } else { None };
        self.done = true;
        match err {
            Some(e) if e.raw_os_error() != Some(ERROR_HANDLE_EOF as i32) => Err(e),
            _ => Ok((self.buf.take().unwrap(), n as usize)),
        }
    }
}

impl<B> Drop for Transfer<B> {
    fn drop(&mut self) {
        unsafe {
            if !self.done {
                let mut n = 0;
                CancelIoEx(self.file, &*self.ov);
                GetOverlappedResult(self.file, &*self.ov, &mut n, 1);
            }
            CloseHandle(self.ov.hEvent);
        }
    }
}

/// Keeps the PC awake while a job runs. Applies to the calling thread.
pub struct Awake;
impl Awake {
    pub fn new() -> Self {
        use windows_sys::Win32::System::Power::*;
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        Self
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::*;
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

pub fn free_space(dir: &Path) -> Option<u64> {
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide(dir).as_ptr(), &mut free, null_mut(), null_mut()) };
    (ok != 0).then_some(free)
}

/// Recreate a junction or symbolic link. Junctions need no special rights.
pub fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT};
    const MOUNT_POINT: u32 = 0xA000_0003;
    let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
    let src = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(flags).open(from)?;
    let mut buf = vec![0u32; 4096];
    let mut n = 0u32;
    let ok = unsafe {
        DeviceIoControl(src.as_raw_handle(), FSCTL_GET_REPARSE_POINT, null(), 0, buf.as_mut_ptr() as _, 16384, &mut n, null_mut())
    };
    if ok == 0 {
        return last();
    }
    if buf[0] != MOUNT_POINT {
        let target = std::fs::read_link(from)?;
        return if src.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        };
    }
    std::fs::create_dir(to)?;
    let set = || {
        let dst = OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(flags).open(to)?;
        let ok = unsafe {
            DeviceIoControl(dst.as_raw_handle(), FSCTL_SET_REPARSE_POINT, buf.as_ptr() as _, n, null_mut(), 0, &mut n.clone(), null_mut())
        };
        if ok == 0 { last() } else { Ok(()) }
    };
    set().inspect_err(|_| drop(std::fs::remove_dir(to)))
}

/// Local time as `2026-12-28 14.05.09`, safe to use in a folder name.
pub fn local_stamp() -> String {
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verbatim_round_trip() {
        for (a, b) in [(r"C:\a\b", r"\\?\C:\a\b"), (r"\\srv\share\x", r"\\?\UNC\srv\share\x")] {
            let v = verbatim(Path::new(a)).unwrap();
            assert_eq!(v.to_str().unwrap(), b);
            assert_eq!(display(&v), a);
        }
        assert_eq!(verbatim(Path::new("C:/a/../b")).unwrap().to_str().unwrap(), r"\\?\C:\b");
    }
}
