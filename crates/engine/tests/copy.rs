use slipstream_engine::*;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Deterministic noise, different at every offset, so misplaced blocks are caught.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15) | 1;
    let mut v = Vec::with_capacity(len + 8);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(len);
    v
}

struct Env {
    _t: TempDir,
    src: PathBuf,
    dst: PathBuf,
    dst2: PathBuf,
}
fn env() -> Env {
    // Checkpoints go to a scratch folder, not the real profile.
    static DATA: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let d = DATA.get_or_init(|| TempDir::new().unwrap());
    std::env::set_var("SLIPSTREAM_DATA", d.path());
    let t = TempDir::new().unwrap();
    let (src, dst, dst2) = (t.path().join("src"), t.path().join("dst"), t.path().join("dst2"));
    fs::create_dir(&src).unwrap();
    Env { _t: t, src, dst, dst2 }
}
fn put(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}
fn spec(e: &Env) -> JobSpec {
    JobSpec {
        sources: vec![e.src.clone()],
        destinations: vec![e.dst.clone()],
        contents_only: true,
        retries: 1,
        retry_wait_ms: 10,
        ..Default::default()
    }
}
fn run(s: JobSpec) -> Report {
    start(s).unwrap().wait().unwrap()
}
fn good(s: JobSpec) -> Report {
    let r = run(s);
    assert!(r.ok(), "{:?} {:?}", r.error, r.files.iter().filter(|f| f.status == FileStatus::Failed).collect::<Vec<_>>());
    assert_eq!(r.totals.bytes_done, r.totals.bytes_total, "progress must end at 100%");
    assert_eq!(r.totals.verify_done, r.totals.verify_total, "verify progress must end at 100%");
    r
}
fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for e in fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() {
            v.extend(leftovers(&e.path()));
        } else if e.file_name().to_string_lossy().ends_with(PARTIAL_SUFFIX) {
            v.push(e.path());
        }
    }
    v
}

const MB: usize = 1 << 20;

#[test]
fn every_size_boundary_round_trips_verified() {
    let e = env();
    // Around sector, small/large threshold and chunk edges, where unbuffered I/O goes wrong.
    let sizes = [0, 1, 511, 512, 4095, 4096, 4097, 65537, 4 * MB - 1, 4 * MB, 4 * MB + 1, 6 * MB, 6 * MB + 4095, 8 * MB + 4097, 33 * MB + 1];
    for (i, n) in sizes.iter().enumerate() {
        put(&e.src.join(format!("d{}/f{n}", i % 3)), &noise(i as u64 + 1, *n));
    }
    for verify in [Verify::Off, Verify::Destination, Verify::Both] {
        let mut s = spec(&e);
        s.verify = verify;
        s.conflict = Conflict::Overwrite;
        let r = good(s);
        assert_eq!(r.totals.files_done, sizes.len() as u64);
        for (i, n) in sizes.iter().enumerate() {
            let got = fs::read(e.dst.join(format!("d{}/f{n}", i % 3))).unwrap();
            assert!(got == noise(i as u64 + 1, *n), "size {n} differs with {verify:?}");
        }
        assert!(leftovers(&e.dst).is_empty());
    }
}

#[test]
fn hashes_match_an_independent_read() {
    let e = env();
    put(&e.src.join("big"), &noise(5, 9 * MB + 123));
    put(&e.src.join("small"), b"abc");
    for hash in HashAlgo::ALL {
        let mut s = spec(&e);
        (s.hash, s.verify, s.conflict) = (hash, Verify::Destination, Conflict::Overwrite);
        for f in good(s).files {
            assert_eq!(f.status, FileStatus::Verified);
            assert_eq!(f.hash.unwrap(), hash_file(&e.dst.join(&f.path), hash).unwrap());
        }
    }
}

#[test]
fn two_destinations_from_one_read() {
    let e = env();
    put(&e.src.join("a/big"), &noise(1, 21 * MB + 7));
    put(&e.src.join("small"), b"hello");
    let mut s = spec(&e);
    s.destinations.push(e.dst2.clone());
    s.verify = Verify::Destination;
    let r = good(s);
    assert_eq!(r.totals.bytes_done, 2 * (21 * MB as u64 + 7 + 5));
    for d in [&e.dst, &e.dst2] {
        assert!(fs::read(d.join("a/big")).unwrap() == noise(1, 21 * MB + 7));
        assert_eq!(fs::read(d.join("small")).unwrap(), b"hello");
    }
}

#[test]
fn times_attributes_and_streams_survive() {
    let e = env();
    for (name, len) in [("small.txt", 10), ("large.bin", 5 * MB)] {
        let p = e.src.join("sub").join(name);
        put(&p, &noise(2, len));
        fs::write(format!("{}:Zone.Identifier", p.display()), b"[ZoneTransfer]").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        let mut perm = fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&p, perm).unwrap();
    }
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_100_000_000);
    File::options().write(true).custom_flags(0x0200_0000).open(e.src.join("sub")).unwrap().set_modified(old).unwrap();
    good(spec(&e));
    for name in ["small.txt", "large.bin"] {
        let (a, b) = (fs::metadata(e.src.join("sub").join(name)).unwrap(), fs::metadata(e.dst.join("sub").join(name)).unwrap());
        assert_eq!((a.last_write_time(), a.creation_time(), a.file_attributes()), (b.last_write_time(), b.creation_time(), b.file_attributes()));
        assert_eq!(fs::read(format!("{}:Zone.Identifier", e.dst.join("sub").join(name).display())).unwrap(), b"[ZoneTransfer]");
    }
    assert_eq!(fs::metadata(e.dst.join("sub")).unwrap().modified().unwrap(), old);
    // Replacing read-only files must work as well.
    let mut s = spec(&e);
    s.conflict = Conflict::Overwrite;
    good(s);
    #[allow(clippy::permissions_set_readonly_false)]
    for d in [&e.src, &e.dst] {
        for name in ["small.txt", "large.bin"] {
            let p = d.join("sub").join(name);
            let mut perm = fs::metadata(&p).unwrap().permissions();
            perm.set_readonly(false);
            fs::set_permissions(&p, perm).unwrap();
        }
    }
}

#[test]
fn conflict_rules() {
    let e = env();
    put(&e.src.join("same"), b"same");
    put(&e.src.join("diff.txt"), b"new content");
    good(spec(&e));
    let r = good(spec(&e));
    assert_eq!((r.totals.files_skipped, r.totals.files_done), (2, 0), "an unchanged tree is skipped");

    fs::write(e.dst.join("diff.txt"), b"edited later at the destination").unwrap();
    let with = |c| JobSpec { conflict: c, ..spec(&e) };
    good(with(Conflict::Skip));
    good(with(Conflict::Newer));
    assert_eq!(fs::read(e.dst.join("diff.txt")).unwrap(), b"edited later at the destination");
    good(with(Conflict::KeepBoth));
    assert_eq!(fs::read(e.dst.join("diff (2).txt")).unwrap(), b"new content");
    assert_eq!(fs::read(e.dst.join("diff.txt")).unwrap(), b"edited later at the destination");
    good(with(Conflict::Update));
    assert_eq!(fs::read(e.dst.join("diff.txt")).unwrap(), b"new content");
}

#[test]
fn filters() {
    let e = env();
    for p in ["a.jpg", "b.tmp", "keep/c.JPG", "node_modules/d.jpg", "keep/deep/e.txt", "empty-after-filter/f.txt"] {
        put(&e.src.join(p), b"x");
    }
    put(&e.src.join("huge.jpg"), &noise(1, 2 * MB));
    let mut s = spec(&e);
    s.filters = Filters { include: vec!["*.jpg".into()], exclude: vec!["node_modules".into()], max_size: Some(MB as u64), ..Default::default() };
    assert_eq!(good(s).totals.files_done, 2);
    assert!(e.dst.join("a.jpg").exists() && e.dst.join("keep/c.JPG").exists());
    assert!(!e.dst.join("node_modules").exists() && !e.dst.join("huge.jpg").exists() && !e.dst.join("empty-after-filter").exists());
}

#[test]
fn mirror_archives_extras_and_can_delete() {
    let e = env();
    put(&e.src.join("a"), b"a");
    put(&e.src.join("filtered.log"), b"l");
    put(&e.dst.join("old/thing"), b"precious");
    put(&e.dst.join("filtered.log"), b"must stay");
    let mut s = JobSpec { operation: Operation::Mirror, ..spec(&e) };
    s.filters.exclude = vec!["*.log".into()];
    assert_eq!(preview(s.clone()).unwrap().removed, ["old"]);
    assert!(e.dst.join("old/thing").exists() && !e.dst.join("a").exists(), "a preview changes nothing");
    good(s.clone());
    assert!(!e.dst.join("old").exists());
    assert_eq!(fs::read(e.dst.join("filtered.log")).unwrap(), b"must stay");
    let stamp = fs::read_dir(e.dst.join(REMOVED_DIR)).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read(stamp.join("old/thing")).unwrap(), b"precious");
    // The archive itself is not an extra.
    put(&e.dst.join("another"), b"x");
    s.removal = Removal::Permanent;
    good(s);
    assert!(stamp.exists() && !e.dst.join("another").exists());
}

#[test]
fn mirror_removes_nothing_when_a_copy_fails() {
    let e = env();
    put(&e.src.join("locked"), b"a");
    put(&e.dst.join("extra"), b"x");
    let _lock = File::options().read(true).share_mode(0).open(e.src.join("locked")).unwrap();
    let r = run(JobSpec { operation: Operation::Mirror, removal: Removal::Permanent, ..spec(&e) });
    assert_eq!(r.totals.files_failed, 1);
    assert!(r.error.is_some() && e.dst.join("extra").exists());
}

#[test]
fn move_by_rename_and_by_copy() {
    let e = env();
    put(&e.src.join("d/a"), b"a");
    put(&e.src.join("d/big"), &noise(3, 5 * MB));
    // Same volume, nothing in the way: one rename.
    let s = JobSpec { operation: Operation::Move, contents_only: false, sources: vec![e.src.join("d")], ..spec(&e) };
    good(s);
    assert!(!e.src.join("d").exists() && e.dst.join("d/a").exists());
    // Two destinations cannot be a rename, so this copies, then deletes.
    let s = JobSpec {
        operation: Operation::Move, contents_only: false, sources: vec![e.dst.join("d")],
        destinations: vec![e.src.clone(), e.dst2.clone()], verify: Verify::Destination, ..spec(&e)
    };
    good(s);
    assert!(!e.dst.join("d").exists());
    for d in [&e.src, &e.dst2] {
        assert!(fs::read(d.join("d/big")).unwrap() == noise(3, 5 * MB));
    }
}

#[test]
fn move_keeps_the_original_when_a_copy_fails() {
    let e = env();
    put(&e.src.join("f"), b"only copy");
    fs::create_dir_all(e.dst2.join("f")).unwrap(); // a folder is in the way at one destination
    let mut s = JobSpec { operation: Operation::Move, ..spec(&e) };
    s.destinations.push(e.dst2.clone());
    assert!(!run(s).ok());
    assert_eq!(fs::read(e.src.join("f")).unwrap(), b"only copy");
}

#[test]
fn locked_file_fails_alone_and_old_version_survives() {
    let e = env();
    for i in 0..50 {
        put(&e.src.join(format!("f{i}")), b"new");
    }
    put(&e.dst.join("f7"), b"old version");
    let lock = File::options().read(true).share_mode(1).open(e.dst.join("f7")).unwrap();
    let r = run(spec(&e));
    drop(lock);
    assert_eq!((r.totals.files_done, r.totals.files_failed), (49, 1));
    assert_eq!(fs::read(e.dst.join("f7")).unwrap(), b"old version");
    assert!(leftovers(&e.dst).is_empty());
}

#[test]
fn briefly_locked_file_is_retried() {
    let e = env();
    put(&e.src.join("f"), b"data");
    let lock = File::options().read(true).share_mode(0).open(e.src.join("f")).unwrap();
    let job = start(JobSpec { retries: 10, retry_wait_ms: 30, ..spec(&e) }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    drop(lock);
    assert!(job.wait().unwrap().ok());
}

fn cancel_midway(e: &Env, s: JobSpec) -> u64 {
    let job = start(s).unwrap();
    let t = Instant::now();
    while job.snapshot().bytes_done < 24 * MB as u64 {
        assert!(t.elapsed() < Duration::from_secs(20), "no progress");
        std::thread::sleep(Duration::from_millis(2));
    }
    job.cancel();
    let r = job.wait().unwrap();
    assert!(r.totals.cancelled && !r.ok());
    assert!(!e.dst.join("big").exists(), "an unfinished file never carries the real name");
    assert_eq!(leftovers(&e.dst).len(), 1);
    fs::metadata(&leftovers(&e.dst)[0]).unwrap().len()
}

#[test]
fn cancel_then_resume_continues_and_verifies() {
    for verify in [Verify::Off, Verify::Destination] {
        let e = env();
        let data = noise(9, 96 * MB + 11);
        put(&e.src.join("big"), &data);
        let slow = JobSpec { speed_limit: Some(60 * MB as u64), verify, ..spec(&e) };
        cancel_midway(&e, slow.clone());
        let r = good(JobSpec { speed_limit: None, ..slow });
        assert!(r.totals.bytes_resumed >= 16 * MB as u64, "resumed only {}", r.totals.bytes_resumed);
        assert!(fs::read(e.dst.join("big")).unwrap() == data);
        assert!(leftovers(&e.dst).is_empty());
        assert_eq!(r.totals.files_done, 1);
    }
}

#[test]
fn resume_is_refused_when_the_source_changed() {
    let e = env();
    put(&e.src.join("big"), &noise(9, 96 * MB));
    cancel_midway(&e, JobSpec { speed_limit: Some(60 * MB as u64), ..spec(&e) });
    std::thread::sleep(Duration::from_millis(20));
    let data = noise(10, 96 * MB); // same size, new content and time
    fs::write(e.src.join("big"), &data).unwrap();
    good(spec(&e));
    assert!(fs::read(e.dst.join("big")).unwrap() == data);
}

#[test]
fn verification_catches_corruption_of_resumed_data() {
    let e = env();
    let data = noise(9, 96 * MB);
    put(&e.src.join("big"), &data);
    let s = JobSpec { speed_limit: Some(60 * MB as u64), verify: Verify::Destination, ..spec(&e) };
    cancel_midway(&e, s.clone());
    // Damage the part that was already written. A resume without verification would keep it.
    use std::io::{Seek, SeekFrom};
    let mut f = File::options().write(true).open(&leftovers(&e.dst)[0]).unwrap();
    f.seek(SeekFrom::Start(5 * MB as u64)).unwrap();
    f.write_all(b"corrupted").unwrap();
    drop(f);
    let r = good(JobSpec { speed_limit: None, ..s });
    assert_eq!(r.files[0].status, FileStatus::Verified);
    assert!(fs::read(e.dst.join("big")).unwrap() == data, "the damaged copy must be redone");
}

#[test]
fn pause_holds_and_limit_limits() {
    let e = env();
    put(&e.src.join("big"), &noise(4, 40 * MB));
    let job = start(JobSpec { speed_limit: Some(40 * MB as u64), ..spec(&e) }).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    job.pause();
    std::thread::sleep(Duration::from_millis(400));
    let a = job.snapshot();
    std::thread::sleep(Duration::from_millis(400));
    let b = job.snapshot();
    assert!(a.paused && a.bytes_done == b.bytes_done && a.bytes_done < 40 * MB as u64);
    job.unpause();
    let r = job.wait().unwrap();
    assert!(r.ok());
    let ms = r.totals.elapsed_ms;
    assert!((1500..4000).contains(&ms), "1 s of data plus 0.8 s paused took {ms} ms");

    // Lifting the limit part way takes effect at once.
    fs::remove_file(e.dst.join("big")).unwrap();
    let job = start(JobSpec { speed_limit: Some(MB as u64), ..spec(&e) }).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    job.set_speed_limit(None);
    let r = job.wait().unwrap();
    assert!(r.ok() && r.totals.elapsed_ms < 3000);
}

#[test]
fn overlapping_paths_are_refused() {
    let e = env();
    put(&e.src.join("sub/f"), b"x");
    let copy = |src: &Path, dst: PathBuf, op, contents| {
        start(JobSpec { sources: vec![src.into()], destinations: vec![dst], operation: op, contents_only: contents, ..Default::default() })
    };
    assert!(copy(&e.src, e.src.join("sub"), Operation::Copy, false).is_err(), "into itself");
    assert!(copy(&e.src, e.src.join("new"), Operation::Copy, true).is_err());
    assert!(copy(&e.src, e.src.parent().unwrap().into(), Operation::Copy, false).is_err(), "onto itself");
    assert!(copy(&e.src.join("sub"), e.src.clone(), Operation::Mirror, false).is_err(), "would archive its own source");
    assert!(copy(&e.src.join("missing"), e.dst.clone(), Operation::Copy, false).is_err());
    // A file onto itself fails without harming it.
    let r = copy(&e.src.join("sub/f"), e.src.join("sub"), Operation::Copy, false).unwrap().wait().unwrap();
    assert_eq!(r.totals.files_failed, 1);
    assert_eq!(fs::read(e.src.join("sub/f")).unwrap(), b"x");
}

#[test]
fn deep_paths_and_awkward_names() {
    let e = env();
    let mut p = PathBuf::from(format!(r"\\?\{}", e.src.display()));
    for i in 0..12 {
        p.push(format!("{i}-a-rather-long-folder-name-to-pass-the-limit"));
    }
    fs::create_dir_all(&p).unwrap();
    fs::write(p.join("ünïcødé 文件 🚀.txt"), b"deep").unwrap();
    fs::write(p.join("trailing dot."), b"dot").unwrap();
    fs::create_dir(e.src.join("empty")).unwrap();
    good(JobSpec { verify: Verify::Destination, ..spec(&e) });
    let mut d = PathBuf::from(format!(r"\\?\{}", e.dst.display()));
    d.extend(p.strip_prefix(format!(r"\\?\{}", e.src.display())).unwrap());
    assert_eq!(fs::read(d.join("ünïcødé 文件 🚀.txt")).unwrap(), b"deep");
    assert_eq!(fs::read(d.join("trailing dot.")).unwrap(), b"dot");
    assert!(e.dst.join("empty").is_dir());
    fs::remove_dir_all(format!(r"\\?\{}", e.src.display())).unwrap();
    fs::remove_dir_all(format!(r"\\?\{}", e.dst.display())).unwrap();
}

#[test]
fn junctions_are_recreated_not_followed() {
    let e = env();
    put(&e.src.join("real/f"), b"x");
    let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/J"])
        .arg(e.src.join("loop")).arg(&e.src).output().unwrap().status.success();
    assert!(ok);
    let r = good(spec(&e));
    assert_eq!(r.totals.files_done, 2);
    assert!(fs::symlink_metadata(e.dst.join("loop")).unwrap().file_type().is_symlink());
    assert_eq!(fs::canonicalize(e.dst.join("loop")).unwrap(), fs::canonicalize(&e.src).unwrap());
    // Mirroring must remove the link itself, never what it points to.
    fs::remove_dir(e.src.join("loop")).unwrap();
    good(JobSpec { operation: Operation::Mirror, removal: Removal::Permanent, ..spec(&e) });
    assert!(fs::symlink_metadata(e.dst.join("loop")).is_err() && e.src.join("real/f").exists());
}

#[test]
fn same_name_from_two_sources_is_reported() {
    let e = env();
    put(&e.src.join("a/x.txt"), b"1");
    put(&e.src.join("b/x.txt"), b"2");
    let s = JobSpec { sources: vec![e.src.join("a/x.txt"), e.src.join("b/x.txt")], contents_only: false, ..spec(&e) };
    let r = run(s.clone());
    assert_eq!((r.totals.files_done, r.totals.files_failed), (1, 1));
    fs::remove_dir_all(&e.dst).unwrap();
    good(JobSpec { conflict: Conflict::KeepBoth, ..s });
    let mut all: Vec<_> = ["x.txt", "x (2).txt"].iter().map(|n| fs::read(e.dst.join(n)).unwrap()).collect();
    all.sort();
    assert_eq!(all, [b"1", b"2"]);
}

#[test]
fn manifest_and_reports() {
    let e = env();
    put(&e.src.join("a.txt"), b"a");
    put(&e.src.join("d/b,\"q\".txt".replace('"', "'").as_str()), b"b");
    put(&e.src.join("=formula"), b"c");
    let r = good(JobSpec { checksums: true, hash: HashAlgo::Sha256, ..spec(&e) });
    let m = e.dst.join("list.sha256");
    fs::write(&m, r.to_manifest()).unwrap();
    assert_eq!(check_manifest(&m).unwrap().ok, 3);
    fs::write(e.dst.join("a.txt"), b"tampered").unwrap();
    fs::remove_file(e.dst.join("=formula")).unwrap();
    let c = check_manifest(&m).unwrap();
    assert_eq!((c.ok, c.changed.as_slice(), c.missing.as_slice()), (1, &["a.txt".to_string()][..], &["=formula".to_string()][..]));
    assert!(r.to_csv().contains("\"'=formula\""));
    assert!(r.to_html().contains("Copy complete"));
    assert!(serde_json::from_str::<serde_json::Value>(&r.to_json()).unwrap()["totals"]["filesDone"] == 3);
}

#[test]
fn sparse_and_permission_copies() {
    let e = env();
    let p = e.src.join("sparse");
    put(&p, b"");
    assert!(std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&p).status().unwrap().success());
    let f = File::options().write(true).open(&p).unwrap();
    f.set_len(64 * MB as u64).unwrap();
    drop(f);
    good(JobSpec { verify: Verify::Destination, permissions: true, ..spec(&e) });
    let mut got = vec![];
    File::open(e.dst.join("sparse")).unwrap().read_to_end(&mut got).unwrap();
    assert!(got.len() == 64 * MB && got.iter().all(|b| *b == 0));
}

#[test]
fn many_small_files() {
    let e = env();
    for i in 0..3000u64 {
        put(&e.src.join(format!("{}/{i}.dat", i % 40)), &noise(i + 1, (i as usize * 37) % 9000));
    }
    let r = good(JobSpec { verify: Verify::Destination, ..spec(&e) });
    assert_eq!(r.totals.files_done, 3000);
    for i in 0..3000u64 {
        assert!(fs::read(e.dst.join(format!("{}/{i}.dat", i % 40))).unwrap() == noise(i + 1, (i as usize * 37) % 9000));
    }
}

#[test]
fn hard_disk_modes_round_trip() {
    for mode in [DriveMode::HardDisk, DriveMode::SameHardDisk] {
        let e = env();
        for i in 0..200u64 {
            put(&e.src.join(format!("{}/{i}", i % 7)), &noise(i + 1, i as usize * 501));
        }
        // Larger than one 256 MB batch, so the read and write phases alternate.
        let big = noise(77, 300 * MB + 5);
        put(&e.src.join("big"), &big);
        let r = good(JobSpec { drive_mode: mode, verify: Verify::Destination, ..spec(&e) });
        assert_eq!(r.totals.files_done, 201);
        assert!(fs::read(e.dst.join("big")).unwrap() == big);
        for i in 0..200u64 {
            assert!(fs::read(e.dst.join(format!("{}/{i}", i % 7))).unwrap() == noise(i + 1, i as usize * 501));
        }
    }
}
