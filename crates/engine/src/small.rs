//! Small files: read whole, write whole. Speed comes from running many of these at once.
use crate::buffer::{Buf, Pool, ALIGN};
use crate::hash::Hasher;
use crate::job::{again, FileTask, Job, Meter};
use crate::large::{hash_device, win_partial};
use crate::options::Verify;
use crate::win;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Storage::FileSystem::*;

/// Files up to this size take the small path.
pub const SMALL: u64 = 4 << 20;

/// A source file held in memory.
pub struct Loaded {
    file: File,
    data: Vec<u8>,
    len: usize,
    created: u64,
    modified: u64,
    attrs: u32,
    pub hash: Option<String>,
}

pub fn load(job: &Job, task: &FileTask, mut data: Vec<u8>) -> io::Result<Loaded> {
    let mut file = win::open_seq(&task.src)?;
    let want = task.size as usize;
    if data.len() < want + 1 {
        data.resize(want + 1, 0);
    }
    let mut len = 0;
    loop {
        let n = file.read(&mut data[len..])?;
        len += n;
        // One spare byte was offered: filling exactly `want` means the end was reached.
        if n == 0 || len == want {
            break;
        }
        if len == data.len() {
            data.resize(len * 2, 0);
        }
    }
    let (mut created, mut modified, mut attrs) = (task.created, task.modified, task.attrs);
    if len != want {
        // It changed since the scan, so take its current details.
        let m = file.metadata()?;
        (created, modified, attrs) = (m.creation_time(), m.last_write_time(), m.file_attributes());
        job.resized(task, len as u64);
    }
    let hash = job.wants_hash().then(|| {
        let mut h = Hasher::new(job.spec.hash);
        h.update(&data[..len]);
        h.finish()
    });
    job.shared.throttle(len as u64)?;
    Ok(Loaded { file, data, len, created, modified, attrs, hash })
}

/// Write to every target in `which`. Hands the buffer back for the next file.
pub fn store(job: &Job, task: &FileTask, l: Loaded, which: &[usize], pool: &Pool) -> (Option<String>, Vec<io::Result<()>>, Vec<u8>) {
    let source_ok = if job.spec.verify == Verify::Both { check(job, &task.src, &l, pool) } else { Ok(()) };
    let results = which
        .iter()
        .map(|&i| {
            source_ok.as_ref().map_err(again)?;
            let t = &task.targets[i];
            let meter = Meter::new(&job.shared.bytes_done);
            write_one(job, task, &l, &t.path, t.exists, pool)?;
            meter.add(l.len as u64);
            meter.keep();
            Ok(())
        })
        .collect();
    (l.hash, results, l.data)
}

fn write_one(job: &Job, task: &FileTask, l: &Loaded, dest: &Path, exists: bool, pool: &Pool) -> io::Result<()> {
    // A new file can go straight to its final name. Replacing one happens in a single step at
    // the end, so the old version survives any failure.
    let partial;
    let path = if exists {
        partial = win_partial(dest);
        let _ = win::delete_file(&partial);
        &partial
    } else {
        dest
    };
    // When verifying, write past the cache and read back through the same handle. Closing and
    // reopening would give the same answer, but sets off another antivirus scan per file.
    let one_handle = job.spec.verify != Verify::Off && job.direct.load(Relaxed) && l.len as u64 <= SMALL;
    let mut f = OpenOptions::new()
        .read(one_handle)
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(if one_handle { FILE_FLAG_NO_BUFFERING } else { 0 })
        .open(path)?;
    let done = (|| {
        if one_handle {
            let meter = Meter::new(&job.shared.verify_done);
            let mut buf = pool.get();
            let b = buf.as_mut_slice();
            let end = l.len.next_multiple_of(ALIGN);
            b[..l.len].copy_from_slice(&l.data[..l.len]);
            b[l.len..end].fill(0);
            f.write_all(&b[..end])?;
            f.set_len(l.len as u64)?;
            // Scribble over the buffer, so a read that does nothing cannot pass.
            b[..end].fill(0xA5);
            f.seek(SeekFrom::Start(0))?;
            let n = read_all(&mut f, b)?;
            same(job, &b[..n], l)?;
            meter.add(n as u64);
            meter.keep();
        } else {
            f.write_all(&l.data[..l.len])?;
        }
        if job.streams_to(dest) {
            win::copy_streams(&l.file, &task.src, path)?;
        }
        if job.spec.permissions {
            win::copy_permissions(&task.src, path)?;
        }
        win::set_basic(&f, l.created, l.modified, Some(l.attrs))?;
        drop(f);
        if job.spec.verify != Verify::Off && !one_handle {
            check(job, path, l, pool)?;
        }
        if exists { win::replace(path, dest) } else { Ok(()) }
    })();
    if done.is_err() {
        let _ = win::delete_file(path);
    }
    done
}

fn check(job: &Job, path: &Path, l: &Loaded, pool: &Pool) -> io::Result<()> {
    let meter = Meter::new(&job.shared.verify_done);
    let got = if l.len as u64 > SMALL {
        hash_device(job, path, l.len as u64, pool, &meter)?
    } else {
        let mut buf: Buf = pool.get();
        let n = read_device(path, buf.as_mut_slice(), job.direct.load(Relaxed))?;
        let mut h = Hasher::new(job.spec.hash);
        h.update(&buf.as_slice()[..n]);
        meter.add(n as u64);
        h.finish()
    };
    if Some(&got) != l.hash.as_ref() {
        return Err(io::Error::other("Verification failed: the copy does not match the source"));
    }
    meter.keep();
    Ok(())
}

fn same(job: &Job, data: &[u8], l: &Loaded) -> io::Result<()> {
    let mut h = Hasher::new(job.spec.hash);
    h.update(data);
    if l.hash.as_ref() == Some(&h.finish()) {
        return Ok(());
    }
    Err(io::Error::other("Verification failed: the copy does not match the source"))
}

fn read_device(path: &Path, buf: &mut [u8], direct: bool) -> io::Result<usize> {
    let mut f = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(if direct { FILE_FLAG_NO_BUFFERING } else { 0 })
        .open(path)?;
    read_all(&mut f, buf)
}

/// Fill `buf` or reach the end of the file, keeping unbuffered reads aligned.
fn read_all(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    loop {
        let n = f.read(&mut buf[len..])?;
        len += n;
        if n == 0 || !len.is_multiple_of(ALIGN) || len == buf.len() {
            return Ok(len);
        }
    }
}

/// Small files that need no checksum. Antivirus filters inspect ordinary reads and writes far more
/// closely than the copy built into Windows: with Defender on, this is 4 to 9 times faster than
/// `load` and `store`. The gain still depends on running many at once.
pub fn quick(job: &Job, task: &FileTask, which: &[usize]) -> Vec<io::Result<()>> {
    let one = |i: usize| -> io::Result<()> {
        let t = &task.targets[i];
        job.shared.throttle(task.size)?;
        if t.exists {
            let partial = win_partial(&t.path);
            let _ = win::delete_file(&partial);
            win::plain_copy(&task.src, &partial, task.created)
                .and_then(|()| permissions(job, task, &partial))
                .and_then(|()| win::replace(&partial, &t.path))
                .inspect_err(|_| drop(win::delete_file(&partial)))?;
        } else {
            win::plain_copy(&task.src, &t.path, task.created)?;
            permissions(job, task, &t.path).inspect_err(|_| drop(win::delete_file(&t.path)))?;
        }
        job.shared.bytes_done.fetch_add(task.size, Relaxed);
        Ok(())
    };
    which.iter().map(|&i| one(i)).collect()
}

fn permissions(job: &Job, task: &FileTask, path: &Path) -> io::Result<()> {
    if job.spec.permissions {
        win::copy_permissions(&task.src, path)?;
    }
    Ok(())
}

/// Files Windows should copy itself: block clones, same-server copies, encrypted and sparse files.
pub fn system(job: &Job, task: &FileTask, which: &[usize], pool: &Pool) -> (Option<String>, Vec<io::Result<()>>) {
    let run = || -> io::Result<(Option<String>, Vec<io::Result<()>>)> {
        let src = win::open_seq(&task.src)?;
        let meta = src.metadata()?;
        job.resized(task, meta.len());
        let tracked = (meta.len() > SMALL).then(|| job.shared.track(task.rel.clone(), meta.len()));
        let mut hash = None;
        let mut results = vec![];
        for &i in which {
            let dest = &task.targets[i].path;
            let partial = win_partial(dest);
            let _ = win::delete_file(&partial);
            let meter = Meter::new(&job.shared.bytes_done);
            let r = (|| {
                let last = std::cell::Cell::new(0u64);
                win::system_copy(&task.src, &partial, job.spec.smb_compression, &job.shared, &|now| {
                    let step = now.saturating_sub(last.replace(now));
                    meter.add(step);
                    let _ = job.shared.throttle(step);
                    if let Some(t) = &tracked {
                        t.set(now, false);
                    }
                })?;
                // Alternate streams are part of what Windows reports, so settle on the file size.
                meter.set(meta.len());
                if job.wants_hash() && hash.is_none() {
                    let m = Meter::new(&job.shared.verify_done);
                    hash = Some(hash_device(job, &task.src, meta.len(), pool, &m)?);
                }
                if job.spec.verify != Verify::Off {
                    let m = Meter::new(&job.shared.verify_done);
                    if Some(hash_device(job, &partial, meta.len(), pool, &m)?) != hash {
                        return Err(io::Error::other("Verification failed: the copy does not match the source"));
                    }
                    m.keep();
                }
                let now = src.metadata()?;
                if (now.len(), now.last_write_time()) != (meta.len(), meta.last_write_time()) {
                    return Err(io::Error::other("The source file changed while it was being copied"));
                }
                if job.spec.permissions {
                    win::copy_permissions(&task.src, &partial)?;
                }
                win::set_basic(&win::open_meta(&partial)?, meta.creation_time(), meta.last_write_time(), None)?;
                win::replace(&partial, dest)
            })();
            if r.is_err() {
                let _ = win::delete_file(&partial);
            } else {
                meter.keep();
            }
            results.push(r);
        }
        Ok((hash, results))
    };
    run().unwrap_or_else(|e| (None, which.iter().map(|_| Err(again(&e))).collect()))
}
