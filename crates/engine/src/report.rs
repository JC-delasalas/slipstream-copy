use crate::hash::{hash_file, HashAlgo};
use crate::options::JobSpec;
use crate::win;
use crate::Snapshot;
use serde::Serialize;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileStatus {
    Copied,
    Verified,
    Moved,
    Skipped,
    Removed,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRecord {
    pub source: String,
    /// Path inside the destination.
    pub path: String,
    pub size: u64,
    pub status: FileStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub spec: JobSpec,
    pub finished_at: String,
    pub totals: Snapshot,
    /// Why the job stopped early, if it did.
    pub error: Option<String>,
    pub files: Vec<FileRecord>,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn csv(s: &str) -> String {
    // A leading =, +, - or @ would run as a formula when a spreadsheet opens the file.
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() };
    format!("\"{}\"", s.replace('"', "\"\""))
}

pub fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

impl Report {
    pub fn ok(&self) -> bool {
        self.error.is_none() && !self.totals.cancelled && self.totals.files_failed == 0
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap()
    }

    pub fn to_csv(&self) -> String {
        let mut o = String::from("\u{feff}status,path,size,hash,source,message\r\n");
        for f in &self.files {
            let st = serde_json::to_value(f.status).unwrap();
            let _ = write!(
                o, "{},{},{},{},{},{}\r\n", st.as_str().unwrap(), csv(&f.path), f.size,
                f.hash.as_deref().unwrap_or(""), csv(&f.source), csv(f.message.as_deref().unwrap_or(""))
            );
        }
        o
    }

    pub fn to_html(&self) -> String {
        let t = &self.totals;
        let secs = t.elapsed_ms as f64 / 1000.0;
        let mut o = String::from(
            "<!doctype html><meta charset=utf-8><title>Slipstream report</title><style>\
             body{font:15px/1.5 'Segoe UI',sans-serif;margin:2rem;color:#16232e}table{border-collapse:collapse;width:100%}\
             td,th{text-align:left;padding:.35rem .7rem;border-bottom:1px solid #d5dde3;word-break:break-all}\
             .failed{color:#b3261e}.num{text-align:right;white-space:nowrap}</style>",
        );
        let list = |v: &[std::path::PathBuf]| v.iter().map(|p| esc(&win::display(p))).collect::<Vec<_>>().join("<br>");
        let _ = write!(
            o,
            "<h1>{}</h1><p>Finished {}. {} written in {secs:.1} s. {} files done, {} skipped, {} failed.</p>\
             <p><b>From</b> {}<br><b>To</b> {}</p>",
            if self.ok() { "Copy complete" } else { "Copy finished with problems" },
            esc(&self.finished_at), human(t.bytes_done), t.files_done, t.files_skipped, t.files_failed,
            list(&self.spec.sources), list(&self.spec.destinations)
        );
        if let Some(e) = &self.error {
            let _ = write!(o, "<p class=failed>{}</p>", esc(e));
        }
        o.push_str("<table><tr><th>Status<th>File<th class=num>Size<th>Checksum<th>Message");
        for f in &self.files {
            let st = serde_json::to_value(f.status).unwrap();
            let st = st.as_str().unwrap();
            let _ = write!(
                o, "<tr class={st}><td>{st}<td>{}<td class=num>{}<td>{}<td>{}", esc(&f.path), human(f.size),
                f.hash.as_deref().unwrap_or(""), esc(f.message.as_deref().unwrap_or(""))
            );
        }
        o.push_str("</table>");
        o
    }

    /// A checksum file in the common `hash *path` format, readable by other tools.
    pub fn to_manifest(&self) -> String {
        self.files
            .iter()
            .filter_map(|f| f.hash.as_ref().map(|h| format!("{h} *{}\n", f.path)))
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestResult {
    pub ok: u64,
    pub changed: Vec<String>,
    pub missing: Vec<String>,
    /// Files that exist but could not be read, with the reason.
    pub unreadable: Vec<String>,
}

/// Check the files next to a checksum file against it. The extension names the algorithm.
pub fn check_manifest(manifest: &Path) -> io::Result<ManifestResult> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let ext = manifest.extension().and_then(|e| e.to_str()).unwrap_or("");
    let algo = HashAlgo::from_name(ext).ok_or_else(|| {
        bad("The file extension must name the checksum type: xxh3, blake3, sha256, sha1, md5 or crc32")
    })?;
    let manifest = win::verbatim(manifest)?;
    let text = std::fs::read_to_string(&manifest)?;
    let root = manifest.parent().unwrap_or(Path::new("."));
    let mut r = ManifestResult::default();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let (want, name) = line.split_once(' ').ok_or_else(|| bad("This is not a checksum file"))?;
        let name = name.trim_start().trim_start_matches('*');
        let mut path = root.to_path_buf();
        path.extend(name.split(['/', '\\']).filter(|s| !s.is_empty() && *s != "." && *s != ".."));
        match hash_file(&path, algo) {
            Ok(h) if h.eq_ignore_ascii_case(want) => r.ok += 1,
            Ok(_) => r.changed.push(name.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => r.missing.push(name.into()),
            Err(e) => r.unreadable.push(format!("{name}: {e}")),
        }
    }
    Ok(r)
}
