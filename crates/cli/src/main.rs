use clap::{Args, Parser, Subcommand, ValueEnum};
use slipstream_engine::*;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Fast, verified, resumable file copying.
#[derive(Parser)]
#[command(name = "slip", version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Copy files and folders into a destination folder
    Copy(Job),
    /// Copy, then delete each original once its copy is safe
    Move(Job),
    /// Make the destination match the source folder, including removals
    Mirror(Job),
    /// Run a job saved as JSON
    Run { file: PathBuf },
    /// Check files against a checksum file
    Check { file: PathBuf },
    /// Print the checksum of files
    Hash {
        #[arg(long, default_value = "xxh3", value_parser = algo)]
        hash: HashAlgo,
        files: Vec<PathBuf>,
    },
    /// Show what kind of storage a path is on
    Drive { path: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum OnConflict { Update, Newer, Overwrite, Skip, KeepBoth }

#[derive(Clone, Copy, ValueEnum)]
enum VerifyArg { Off, Destination, Both }

#[derive(Clone, Copy, ValueEnum)]
enum Mode { Auto, HardDisk, SameHardDisk, Parallel }

#[derive(Args)]
struct Job {
    /// One or more sources, then the destination folder
    #[arg(required = true, num_args = 2..)]
    paths: Vec<PathBuf>,
    /// Another destination, written from the same read. Repeatable
    #[arg(long, value_name = "FOLDER")]
    also_to: Vec<PathBuf>,
    /// Copy what is inside each source folder, not the folder itself
    #[arg(long)]
    contents: bool,
    /// Read copies back from the device and compare checksums
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "destination")]
    verify: Option<VerifyArg>,
    /// xxh3, blake3, sha256, sha1, md5 or crc32
    #[arg(long, default_value = "xxh3", value_parser = algo)]
    hash: HashAlgo,
    /// What to do when a file already exists
    #[arg(long, value_enum, default_value = "update")]
    conflict: OnConflict,
    /// Only files matching this pattern, such as "*.jpg". Repeatable
    #[arg(long, value_name = "PATTERN")]
    include: Vec<String>,
    /// Leave out files and folders matching this pattern. Repeatable
    #[arg(long, value_name = "PATTERN")]
    exclude: Vec<String>,
    #[arg(long, value_parser = size)]
    min_size: Option<u64>,
    #[arg(long, value_parser = size)]
    max_size: Option<u64>,
    /// Only files changed in the last N days
    #[arg(long, value_name = "DAYS")]
    newer_than: Option<f64>,
    /// Only files not changed in the last N days
    #[arg(long, value_name = "DAYS")]
    older_than: Option<f64>,
    /// Speed limit per second, such as 50M
    #[arg(long, value_parser = size)]
    limit: Option<u64>,
    /// Mirror only: delete extra files instead of moving them to .slip-removed
    #[arg(long)]
    delete_permanently: bool,
    /// Copy access permissions too
    #[arg(long)]
    permissions: bool,
    /// Do not copy alternate data streams
    #[arg(long)]
    no_streams: bool,
    /// Always start large files from the beginning
    #[arg(long)]
    no_resume: bool,
    #[arg(long, default_value_t = 3)]
    retries: u32,
    /// Seconds to wait for a lost drive or share
    #[arg(long, default_value_t = 300)]
    reconnect_wait: u64,
    /// Ask the server to compress network traffic
    #[arg(long)]
    smb_compression: bool,
    /// How to treat the drives, if detection gets it wrong
    #[arg(long, value_enum, default_value = "auto")]
    drive_mode: Mode,
    /// Small files copied at once
    #[arg(long)]
    workers: Option<usize>,
    /// Requests in flight for each large file
    #[arg(long)]
    queue_depth: Option<usize>,
    /// Size of each request, in MB
    #[arg(long, value_name = "MB")]
    chunk: Option<usize>,
    /// Show what would happen, and change nothing
    #[arg(long, short = 'n')]
    dry_run: bool,
    /// Write a report. The extension picks the format: json, csv or html
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,
    /// Write a checksum file
    #[arg(long, value_name = "FILE")]
    checksums: Option<PathBuf>,
    #[arg(long, short)]
    quiet: bool,
}

fn algo(s: &str) -> Result<HashAlgo, String> {
    HashAlgo::from_name(s).ok_or_else(|| "use xxh3, blake3, sha256, sha1, md5 or crc32".into())
}

fn size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_uppercase();
    let t = t.trim_end_matches('B').trim_end_matches('I');
    let (n, mul) = match t.char_indices().last() {
        Some((i, 'K')) => (&t[..i], 1u64 << 10),
        Some((i, 'M')) => (&t[..i], 1 << 20),
        Some((i, 'G')) => (&t[..i], 1 << 30),
        Some((i, 'T')) => (&t[..i], 1 << 40),
        _ => (t, 1),
    };
    match n.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok((v * mul as f64) as u64),
        _ => Err("use a number with an optional K, M, G or T, such as 50M".into()),
    }
}

fn human(n: f64) -> String {
    let mut v = n;
    for u in ["B", "KB", "MB", "GB"] {
        if v < 1024.0 {
            return format!("{v:.0$} {u}", if u == "B" { 0 } else { 1 });
        }
        v /= 1024.0;
    }
    format!("{v:.2} TB")
}

fn spec(op: Operation, j: &Job) -> JobSpec {
    let (dest, sources) = j.paths.split_last().unwrap();
    let mut destinations = vec![dest.clone()];
    destinations.extend(j.also_to.iter().cloned());
    JobSpec {
        operation: op,
        sources: sources.to_vec(),
        destinations,
        contents_only: j.contents,
        conflict: match j.conflict {
            OnConflict::Update => Conflict::Update,
            OnConflict::Newer => Conflict::Newer,
            OnConflict::Overwrite => Conflict::Overwrite,
            OnConflict::Skip => Conflict::Skip,
            OnConflict::KeepBoth => Conflict::KeepBoth,
        },
        verify: match j.verify {
            Some(VerifyArg::Destination) => Verify::Destination,
            Some(VerifyArg::Both) => Verify::Both,
            Some(VerifyArg::Off) => Verify::Off,
            // A move deletes the original, so it checks the copy unless told not to.
            None if op == Operation::Move => Verify::Destination,
            None => Verify::Off,
        },
        hash: j.hash,
        filters: Filters {
            include: j.include.clone(),
            exclude: j.exclude.clone(),
            min_size: j.min_size,
            max_size: j.max_size,
            newer_than_days: j.newer_than,
            older_than_days: j.older_than,
        },
        removal: if j.delete_permanently { Removal::Permanent } else { Removal::Archive },
        permissions: j.permissions,
        streams: !j.no_streams,
        resume: !j.no_resume,
        retries: j.retries,
        reconnect_wait_secs: j.reconnect_wait,
        speed_limit: j.limit.filter(|l| *l > 0),
        checksums: j.checksums.is_some(),
        smb_compression: j.smb_compression,
        drive_mode: match j.drive_mode {
            Mode::Auto => DriveMode::Auto,
            Mode::HardDisk => DriveMode::HardDisk,
            Mode::SameHardDisk => DriveMode::SameHardDisk,
            Mode::Parallel => DriveMode::Parallel,
        },
        workers: j.workers,
        queue_depth: j.queue_depth,
        chunk_mib: j.chunk,
        ..Default::default()
    }
}

fn dry_run(spec: JobSpec) -> std::io::Result<ExitCode> {
    let p = preview(spec)?;
    println!("{} new, {} replaced, {} skipped, {} to write", p.new_files, p.replaced, p.skipped, human(p.bytes as f64));
    for r in &p.removed {
        println!("would remove  {r}");
    }
    for (d, n) in &p.short_of_space {
        println!("not enough space on {d}: {} short", human(*n as f64));
    }
    for e in &p.problems {
        eprintln!("problem  {e}");
    }
    Ok(if p.problems.is_empty() && p.short_of_space.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn run(spec: JobSpec, quiet: bool, report: Option<&Path>, sums: Option<&Path>) -> std::io::Result<ExitCode> {
    let job = Arc::new(start(spec)?);
    let j = job.clone();
    let _ = ctrlc::set_handler(move || j.cancel());
    if !quiet {
        let v = |v: &[VolumeInfo]| v.iter().map(|v| format!("{:?} ({})", v.kind, v.file_system)).collect::<Vec<_>>().join(", ");
        println!("{} to {}: {}", v(&job.sources), v(&job.destinations), job.tuning);
    }
    let live = !quiet && std::io::stdout().is_terminal();
    let mut last = 0u64;
    let mut rate = 0.0;
    let mut ticks = 0;
    while !job.is_finished() {
        std::thread::sleep(Duration::from_millis(10));
        ticks += 1;
        if live && ticks % 20 == 0 {
            let s = job.snapshot();
            let work = s.bytes_done + s.verify_done;
            let total = (s.bytes_total + s.verify_total).max(1);
            let now = work.saturating_sub(last) as f64 * 5.0;
            last = work;
            rate = if rate == 0.0 { now } else { rate * 0.8 + now * 0.2 };
            let left = if rate > 0.0 && !s.scanning { format!(", {:.0} s left", (total.saturating_sub(work)) as f64 / rate) } else { String::new() };
            let note = if s.waiting { " waiting for the drive or share" } else if s.scanning { " (still scanning)" } else { "" };
            print!("\r\x1b[K{:3.0}%  {}/s  {} of {} files{left}{note}", work as f64 * 100.0 / total as f64,
                human(rate), s.files_done + s.files_skipped + s.files_failed, s.files_total);
            let _ = std::io::stdout().flush();
        }
    }
    if live {
        print!("\r\x1b[K");
    }
    let r = job.wait().unwrap();
    let t = &r.totals;
    for f in r.files.iter().filter(|f| f.status == FileStatus::Failed) {
        eprintln!("failed  {}: {}", f.path, f.message.as_deref().unwrap_or("unknown problem"));
    }
    if let Some(e) = &r.error {
        eprintln!("{e}");
    }
    if !quiet {
        let secs = (t.elapsed_ms as f64 / 1000.0).max(0.001);
        let removed = r.files.iter().filter(|f| f.status == FileStatus::Removed).count();
        println!("{} done, {} skipped, {} failed{}. {} in {secs:.2} s ({}/s)", t.files_done, t.files_skipped, t.files_failed,
            if removed > 0 { format!(", {removed} removed") } else { String::new() }, human(t.bytes_done as f64), human(t.bytes_done as f64 / secs));
        if t.bytes_resumed > 0 {
            println!("{} of that was already there from an earlier run.", human(t.bytes_resumed as f64));
        }
        if t.cancelled && r.error.is_none() {
            println!("Stopped. Run the same command again to continue.");
        }
    }
    if let Some(p) = report {
        let text = match p.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref() {
            Some("csv") => r.to_csv(),
            Some("html" | "htm") => r.to_html(),
            _ => r.to_json(),
        };
        std::fs::write(p, text)?;
    }
    if let Some(p) = sums {
        std::fs::write(p, r.to_manifest())?;
    }
    Ok(if r.ok() { ExitCode::SUCCESS } else if t.cancelled && r.error.is_none() { ExitCode::from(130) } else { ExitCode::from(1) })
}

fn go(cli: Cli) -> std::io::Result<ExitCode> {
    let (op, j) = match cli.cmd {
        Cmd::Copy(j) => (Operation::Copy, j),
        Cmd::Move(j) => (Operation::Move, j),
        Cmd::Mirror(j) => (Operation::Mirror, j),
        Cmd::Run { file } => {
            let spec: JobSpec = serde_json::from_slice(&std::fs::read(file)?)?;
            return run(spec, false, None, None);
        }
        Cmd::Check { file } => {
            let r = check_manifest(&file)?;
            for (what, list) in [("changed", &r.changed), ("missing", &r.missing), ("unreadable", &r.unreadable)] {
                list.iter().for_each(|f| println!("{what}  {f}"));
            }
            println!("{} match, {} changed, {} missing, {} unreadable", r.ok, r.changed.len(), r.missing.len(), r.unreadable.len());
            let ok = r.changed.is_empty() && r.missing.is_empty() && r.unreadable.is_empty();
            return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::from(1) });
        }
        Cmd::Hash { hash, files } => {
            for f in files {
                println!("{} *{}", hash_file(&f, hash)?, f.display());
            }
            return Ok(ExitCode::SUCCESS);
        }
        Cmd::Drive { path } => {
            println!("{}", serde_json::to_string_pretty(&VolumeInfo::of(&path)?)?);
            return Ok(ExitCode::SUCCESS);
        }
    };
    let s = spec(op, &j);
    if j.dry_run {
        return dry_run(s);
    }
    run(s, j.quiet, j.report.as_deref(), j.checksums.as_deref())
}

fn main() -> ExitCode {
    go(Cli::parse()).unwrap_or_else(|e| {
        eprintln!("{e}");
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        for (s, n) in [("50M", 50 << 20), ("1.5k", 1536), ("2GiB", 2 << 30), ("7", 7), ("3 MB", 3 << 20)] {
            assert_eq!(super::size(s), Ok(n), "{s}");
        }
        assert!(super::size("fast").is_err() && super::size("-1").is_err());
    }
}
