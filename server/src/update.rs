//! Replaces the server with a new version from the administration page, and restarts it.

use crate::api::{Admin, ApiError};
use crate::{App, Next, now_ms};
use anyhow::{Result, anyhow, ensure};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sonora_update as up;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

/// Name of the running program in the downloads, which can hold more than one.
pub static PROGRAM: OnceLock<&str> = OnceLock::new();
/// Tells a freshly updated server which program to restore when it cannot start.
const UPDATED: &str = "SONORA_UPDATED";
/// Tells the restored server which version could not start.
const FAILED: &str = "SONORA_UPDATE_FAILED";

#[derive(Default)]
pub struct Updates {
    found: Mutex<Option<up::Release>>,
    checked: AtomicU64,
    error: Mutex<Option<String>>,
    busy: AtomicBool,
    received: AtomicU64,
    restart: Notify,
    next: Mutex<Next>,
}

impl Updates {
    /// Keeps updates away until the server starts again, or `release` is called. False when one is going on.
    pub fn hold(&self) -> bool {
        !self.busy.swap(true, Relaxed)
    }

    pub fn release(&self) {
        self.busy.store(false, Relaxed);
    }

    /// Restarts the server for a reason other than a new version.
    pub fn start_again(&self) {
        *self.next.lock().unwrap() = Next::Restored;
        self.restart.notify_one();
    }

    /// Waits until the server has to stop for a restart.
    pub async fn ready(&self) {
        self.restart.notified().await;
    }

    pub fn next(&self) -> Next {
        *self.next.lock().unwrap()
    }
}

/// This program's file. Asking again after an update would give the replaced one.
fn exe() -> Result<&'static PathBuf> {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    if EXE.get().is_none() {
        let _ = EXE.set(std::env::current_exe()?);
    }
    Ok(EXE.get().expect("set above"))
}

fn file_name() -> String {
    format!("sonora-server-{}.{}", up::platform(), if cfg!(windows) { "zip" } else { "tar.gz" })
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/admin/update", get(status).post(install).put(choose)).route("/admin/update/check", post(check))
}

async fn status(State(app): State<Arc<App>>, _a: Admin) -> Json<Value> {
    Json(view(&app))
}

fn view(app: &App) -> Value {
    let u = &app.updates;
    let found = u.found.lock().unwrap().as_ref().map(|r| {
        json!({"version": r.version, "notes": r.notes, "date": r.date, "size": r.files[&file_name()].size})
    });
    json!({
        "version": up::VERSION, "configured": up::configured(), "available": found, "checkedAt": u.checked.load(Relaxed),
        "error": *u.error.lock().unwrap(), "failed": app.db.setting("update_failed"), "installing": u.busy.load(Relaxed), "received": u.received.load(Relaxed), "auto": auto(app), "check": checks(app),
    })
}

fn auto(app: &App) -> bool {
    checks(app) && app.db.setting("auto_update").as_deref() == Some("1")
}

/// Whether an administrator allowed looking for updates every day.
fn checks(app: &App) -> bool {
    app.db.setting("update_check").as_deref() == Some("1")
}

#[derive(Deserialize)]
struct Choice {
    auto: Option<bool>,
    check: Option<bool>,
}

async fn choose(State(app): State<Arc<App>>, _a: Admin, Json(b): Json<Choice>) -> Result<StatusCode, ApiError> {
    for (k, v) in [("auto_update", b.auto), ("update_check", b.check)] {
        if let Some(on) = v {
            app.db.set_setting(k, if on { "1" } else { "0" })?;
        }
    }
    if b.check == Some(true) && up::configured() {
        tokio::spawn(async move { look(&app).await });
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn check(State(app): State<Arc<App>>, _a: Admin) -> Json<Value> {
    look(&app).await;
    Json(view(&app))
}

async fn look(app: &App) {
    let result = up::check(&file_name()).await;
    app.updates.checked.store(now_ms() as u64, Relaxed);
    *app.updates.error.lock().unwrap() = result.as_ref().err().map(|e| format!("{e:#}"));
    if let Ok(found) = result {
        *app.updates.found.lock().unwrap() = found;
    }
}

/// Answers at once. The page follows the progress, and the server restarts at the end.
async fn install(State(app): State<Arc<App>>, _a: Admin) -> StatusCode {
    begin(app);
    StatusCode::ACCEPTED
}

fn begin(app: Arc<App>) {
    let Some(release) = app.updates.found.lock().unwrap().clone() else { return };
    if app.updates.busy.swap(true, Relaxed) {
        return;
    }
    tokio::spawn(async move {
        *app.updates.error.lock().unwrap() = None;
        app.updates.received.store(0, Relaxed);
        match replace(&app, &release).await {
            Ok(()) => {
                tracing::info!("Sonora {} is installed, restarting", release.version);
                *app.updates.next.lock().unwrap() = Next::Updated;
                app.updates.restart.notify_one();
            }
            Err(e) => {
                tracing::error!("update failed: {e:#}");
                *app.updates.error.lock().unwrap() = Some(format!("{e:#}"));
                app.updates.busy.store(false, Relaxed);
            }
        }
    });
}

async fn replace(app: &Arc<App>, release: &up::Release) -> Result<()> {
    let exe = exe()?;
    let (dir, name) = (exe.parent().ok_or_else(|| anyhow!("the program has no folder"))?, file_name());
    let new = up::stage(&release.files[&name], &name, dir, |n| app.updates.received.store(n, Relaxed)).await?;
    // The installed program may have another name than the one in the download.
    let program = new.join(exe.file_name().unwrap_or_default());
    let named = |n: &str| format!("{n}{}", std::env::consts::EXE_SUFFIX);
    let own = named(PROGRAM.get().copied().unwrap_or("sonora-server"));
    std::fs::rename(new.join(&own), &program)?;
    // A Linux server without a desktop has no use for the program with the icon. On Windows, everyone gets it.
    for other in ["sonora-server", "sonora-tray"].map(named) {
        if !cfg!(windows) && other != own && !dir.join(&other).exists() {
            let _ = std::fs::remove_file(new.join(&other));
        }
    }
    // Run it once first: a program for a newer system than this one must not replace a working one.
    let out = tokio::process::Command::new(&program).arg("--version").output().await;
    let runs = out.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim().ends_with(&format!(" {}", release.version)));
    ensure!(runs, "Sonora {} does not run on this computer, so nothing was changed.", release.version);
    let app = app.clone();
    tokio::task::spawn_blocking(move || crate::db::save_copy(&app.db.lock(), &app.dir.join("before-update.db"))).await??;
    up::swap(&new, dir, &up::work_dir(dir).join("old"))
}

/// Looks for a new version now and then once a day. Installs it when that is allowed and nobody listens.
pub async fn run(app: Arc<App>) {
    if let Ok(Some(dir)) = exe().map(|e| e.parent()) {
        let _ = std::fs::remove_dir_all(up::work_dir(dir)); // this version works, so the last one can go
    }
    if let Ok(v) = std::env::var(FAILED) {
        let _ = app.db.set_setting("update_failed", &v);
    }
    if !up::configured() {
        return;
    }
    loop {
        if checks(&app) && now_ms() as u64 - app.updates.checked.load(Relaxed) > 24 * 3_600_000 {
            look(&app).await;
        }
        let found = app.updates.found.lock().unwrap().as_ref().map(|r| r.version.to_string());
        if auto(&app) && !app.hub.playing() && found != app.db.setting("update_failed") {
            begin(app.clone());
        }
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
    }
}

/// Whether this start follows an update, and not a person or the system starting it.
pub fn just_updated() -> bool {
    [UPDATED, FAILED].iter().any(|v| std::env::var_os(v).is_some())
}

/// Starts the program again with the same options. Returns only when that fails.
fn start_again(exe: &Path, env: Option<(&str, &std::ffi::OsStr)>) -> anyhow::Error {
    let mut c = Command::new(exe);
    c.args(std::env::args_os().skip(1)).env_remove(UPDATED).env_remove(FAILED).envs(env);
    #[cfg(unix)]
    {
        // Keeps the process id, so systemd and Docker see one server that never stopped.
        use std::os::unix::process::CommandExt;
        c.exec().into()
    }
    #[cfg(not(unix))]
    match c.spawn() {
        Ok(_) => std::process::exit(0),
        Err(e) => e.into(),
    }
}

/// Call when the old server has let go of its port. `updated` says whether a new version is in place.
pub fn restart(updated: bool) -> anyhow::Error {
    match exe() {
        Ok(e) => start_again(e, updated.then(|| (UPDATED, e.as_os_str()))),
        Err(e) => e,
    }
}

/// When a new version cannot start, puts the last one back and runs it.
pub fn roll_back(problem: anyhow::Error) -> anyhow::Error {
    let Some(exe) = std::env::var_os(UPDATED).map(PathBuf::from) else { return problem };
    let Some(dir) = exe.parent() else { return problem };
    tracing::error!("the new version cannot start, going back to the last one: {problem:#}");
    let work = up::work_dir(dir);
    // The last version would refuse a database that this one has changed.
    if let Err(e) = crate::db::undo_migration() {
        return problem.context(format!("the database from before the update could not be put back: {e:#}"));
    }
    match up::swap(&work.join("old"), dir, &work.join("failed")) {
        Ok(()) => start_again(&exe, Some((FAILED, up::VERSION.as_ref()))),
        Err(e) => problem.context(format!("{e:#}")),
    }
}
