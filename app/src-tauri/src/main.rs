#![windows_subsystem = "windows"]
mod queue;
mod shell;

use queue::{JobView, Queue};
use serde::Serialize;
use slipstream_engine::{check_manifest, preview, JobSpec, ManifestResult, Preview, VolumeInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, State};

type Res<T> = Result<T, String>;
fn text(e: impl ToString) -> String {
    e.to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PathInfo {
    path: String,
    is_dir: bool,
    exists: bool,
    volume: Option<VolumeInfo>,
}

// Commands that touch a disk are async, so a sleeping drive or slow share never freezes the window.
async fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(text)
}

#[tauri::command]
async fn path_info(path: PathBuf) -> Res<PathInfo> {
    off_thread(move || PathInfo {
        path: path.display().to_string(),
        is_dir: path.is_dir(),
        exists: path.exists(),
        volume: VolumeInfo::of(&path).ok(),
    })
    .await
}

#[tauri::command]
async fn preview_job(spec: JobSpec) -> Res<Preview> {
    off_thread(move || {
        let mut p = preview(spec).map_err(text)?;
        // The window lists only the first of these. Sending a million would stall it.
        p.removed.truncate(500);
        p.problems.truncate(500);
        Ok(p)
    })
    .await?
}

#[tauri::command]
fn jobs(q: State<Arc<Queue>>) -> Vec<JobView> {
    q.view()
}
#[tauri::command]
async fn enqueue(q: State<'_, Arc<Queue>>, spec: JobSpec) -> Res<u64> {
    let q = q.inner().clone();
    off_thread(move || q.add(spec)).await
}
#[tauri::command]
fn job_action(q: State<Arc<Queue>>, id: u64, action: &str) -> Res<()> {
    q.act(id, action)
}
#[tauri::command]
fn set_limit(q: State<Arc<Queue>>, id: u64, limit: Option<u64>) {
    q.limit(id, limit)
}
#[tauri::command]
fn set_when_done(q: State<Arc<Queue>>, action: String) {
    q.when_done(action)
}
#[tauri::command]
async fn export_report(q: State<'_, Arc<Queue>>, id: u64, path: PathBuf) -> Res<()> {
    let q = q.inner().clone();
    off_thread(move || q.export(id, &path)).await?
}
#[tauri::command]
async fn verify_manifest(path: PathBuf) -> Res<ManifestResult> {
    off_thread(move || check_manifest(&path).map_err(text)).await?
}

/// SLIPSTREAM_DATA keeps everything in one chosen folder, for tests and for running from a USB stick.
fn data_dir(usual: tauri::Result<PathBuf>) -> Res<PathBuf> {
    std::env::var_os("SLIPSTREAM_DATA").map(PathBuf::from).map_or_else(|| usual.map_err(text), Ok)
}

#[tauri::command]
fn load_saved(app: tauri::AppHandle) -> Res<serde_json::Value> {
    let p = data_dir(app.path().app_config_dir())?.join("saved-jobs.json");
    match std::fs::read(p) {
        Ok(b) => serde_json::from_slice(&b).map_err(text),
        Err(_) => Ok(serde_json::json!([])),
    }
}
#[tauri::command]
fn store_saved(app: tauri::AppHandle, saved: serde_json::Value) -> Res<()> {
    let dir = data_dir(app.path().app_config_dir())?;
    queue::write_json(&dir.join("saved-jobs.json"), &saved).map_err(text)
}

#[tauri::command]
fn explorer_menu(enable: Option<bool>) -> Res<bool> {
    if let Some(on) = enable {
        shell::set(on).map_err(text)?;
    }
    Ok(shell::is_set())
}

/// Paths handed over on the command line, by the Explorer menu or by dropping files on the icon.
fn paths_from(args: &[String], cwd: &Path) -> Vec<String> {
    args.iter()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .map(|a| cwd.join(a).display().to_string())
        .filter(|p| Path::new(p).exists())
        .collect()
}

#[tauri::command]
fn startup_paths() -> Vec<String> {
    paths_from(&std::env::args().collect::<Vec<_>>(), &std::env::current_dir().unwrap_or_default())
}

fn main() {
    tauri::Builder::default()
        // Selecting several files in Explorer starts the app once per file. This gathers them.
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            let _ = app.emit("paths", paths_from(&args, Path::new(&cwd)));
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let q = Queue::open(data_dir(app.path().app_local_data_dir())?);
            app.manage(q);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            path_info, preview_job, jobs, enqueue, job_action, set_limit, set_when_done, export_report,
            verify_manifest, load_saved, store_saved, explorer_menu, startup_paths
        ])
        .run(tauri::generate_context!())
        .expect("could not start Slipstream");
}
