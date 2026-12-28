//! Compares copy tools. Usage: bench <source-root> <dest-root> <slip.exe> <rounds> [set,...] [tool,...]
//! Each run starts with the source out of the OS cache and an empty destination.
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn files(d: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(d).unwrap().flatten() {
        if e.file_type().unwrap().is_dir() { files(&e.path(), out) } else { out.push(e.path()) }
    }
}
fn each(paths: &[PathBuf], f: impl Fn(&Path) + Sync) {
    let n = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| while let Some(p) = paths.get(n.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) { f(p) });
        }
    });
}
/// Opening a file unbuffered makes Windows drop its cached pages.
fn purge(paths: &[PathBuf]) {
    each(paths, |p| drop(File::options().read(true).custom_flags(0x2000_0000).open(p)));
}
fn flush(paths: &[PathBuf]) {
    each(paths, |p| { let _ = File::options().write(true).open(p).and_then(|f| f.sync_all()); });
}
fn make(root: &Path, set: &str) {
    if root.exists() { return }
    let mut x = 88172645463325252u64;
    let mut block = vec![0u8; 4 << 20];
    let mut fill = |b: &mut [u8]| for c in b.chunks_mut(8) {
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
    };
    let (small, medium, large) = match set {
        "large" => (0, 0, 2),
        "small" => (20000, 0, 0),
        _ => (5000, 120, 1),
    };
    for i in 0..small {
        let d = root.join(format!("s{:03}", i / 100));
        if i % 100 == 0 { fs::create_dir_all(&d).unwrap() }
        let n = 1024 + (i * 7919) % 32768;
        fill(&mut block[..n]);
        fs::write(d.join(format!("{i}.bin")), &block[..n]).unwrap();
    }
    fs::create_dir_all(root).unwrap();
    for i in 0..medium {
        let n: usize = (1 << 20) + (i * 104729) % (12 << 20);
        let mut f = File::create(root.join(format!("m{i}.bin"))).unwrap();
        for _ in 0..n.div_ceil(4 << 20) { fill(&mut block); f.write_all(&block).unwrap(); }
        f.set_len(n as u64).unwrap();
    }
    for i in 0..large {
        let mut f = File::create(root.join(format!("l{i}.bin"))).unwrap();
        for _ in 0..768 { fill(&mut block); f.write_all(&block).unwrap(); }
    }
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (src, dst, slip, rounds) = (Path::new(&a[0]), Path::new(&a[1]), &a[2], a[3].parse::<usize>().unwrap());
    let pick = |i: usize, all: &str| a.get(i).map_or(all.to_string(), |s| s.clone()).split(',').map(String::from).collect::<Vec<_>>();
    for set in pick(4, "large,small,mixed") {
        let from = src.join(&set);
        make(&from, &set);
        let mut list = vec![];
        files(&from, &mut list);
        flush(&list);
        let bytes: u64 = list.iter().map(|p| fs::metadata(p).unwrap().len()).sum();
        println!("\n{set}: {} files, {:.0} MB", list.len(), bytes as f64 / 1e6);
        let tools = pick(5, "slip,slip-verify,robocopy,robocopy-mt,robocopy-j,explorer");
        let mut times = vec![vec![]; tools.len()];
        for r in 0..rounds {
            for k in 0..tools.len() {
                let t = (k + r) % tools.len(); // rotate the order, so no tool always goes first
                let to = dst.join("out");
                let _ = fs::remove_dir_all(&to);
                fs::create_dir_all(&to).unwrap();
                purge(&list);
                std::thread::sleep(Duration::from_secs(2));
                let (f, o) = (from.to_str().unwrap(), to.to_str().unwrap());
                let full = to.join(&set);
                let tool = tools[t].as_str();
                let mut c = match tool {
                    _ if tool.starts_with("slip") => {
                        let mut c = Command::new(slip);
                        c.args(["copy", f, o]);
                        // slip:--workers=8:--chunk=4 passes extra options
                        tool.split(':').skip(1).for_each(|x| { c.arg(x); });
                        if tool.starts_with("slip-verify") { c.arg("--verify"); }
                        c
                    }
                    "explorer" => {
                        let mut c = Command::new("powershell");
                        c.args(["-NoProfile", "-Command", &format!("(New-Object -ComObject Shell.Application).NameSpace('{o}').CopyHere('{f}', 0x614)")]);
                        c
                    }
                    "teracopy" => {
                        let mut c = Command::new(r"C:\Program Files\TeraCopy\TeraCopy.exe");
                        c.args(["Copy", f, o, "/Close", "/OverwriteAll"]);
                        c
                    }
                    _ => {
                        let mut c = Command::new("robocopy");
                        c.args([f, full.to_str().unwrap(), "/E", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"]);
                        match tool { "robocopy-mt" => { c.arg("/MT:16"); } "robocopy-j" => { c.arg("/J"); } _ => {} }
                        c
                    }
                };
                let t0 = Instant::now();
                let s = c.stdout(Stdio::null()).status().unwrap();
                let done = t0.elapsed().as_secs_f64();
                let mut got = vec![];
                files(&full, &mut got);
                // Buffered tools exit with data still in memory. Tiny files are left out, because Defender
                // scans them when this opens them, which would be charged to the wrong tool.
                flush(&got.iter().filter(|p| fs::metadata(p).unwrap().len() >= 1 << 20).cloned().collect::<Vec<_>>());
                let safe = t0.elapsed().as_secs_f64();
                let n: u64 = got.iter().map(|p| fs::metadata(p).unwrap().len()).sum();
                if got.len() != list.len() || n != bytes { println!("  {tool}: INCOMPLETE ({} files, {n} bytes, {s})", got.len()); continue }
                eprintln!("    {tool} {done:.2} {safe:.2}");
                times[t].push((done, safe));
            }
        }
        let med = |mut v: Vec<f64>| { v.sort_by(f64::total_cmp); v.get(v.len() / 2).copied().unwrap_or(f64::NAN) };
        for (t, v) in tools.iter().zip(times) {
            let (d, s) = (med(v.iter().map(|x| x.0).collect()), med(v.iter().map(|x| x.1).collect()));
            println!("  {t:<34} done {d:6.2} s   on disk {s:6.2} s   {:6.0} MB/s   runs {:.2?}", bytes as f64 / 1e6 / s, v.iter().map(|x| x.1).collect::<Vec<_>>());
        }
        let _ = fs::remove_dir_all(dst.join("out"));
    }
}
