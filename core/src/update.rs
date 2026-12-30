//! Replaces the app with a new version, in the way each system allows.

use anyhow::{Result, anyhow, ensure};
use sonora_update as up;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
pub use up::{Release, VERSION, configured};

static FOUND: Mutex<Option<Release>> = Mutex::new(None);
static RECEIVED: AtomicU64 = AtomicU64::new(0);

/// Bytes of the running download so far.
pub fn received() -> u64 {
    RECEIVED.load(Relaxed)
}

pub fn file_name() -> String {
    if cfg!(target_os = "android") {
        let abi = match std::env::consts::ARCH {
            "aarch64" => "arm64-v8a",
            "arm" => "armeabi-v7a",
            a => a,
        };
        return format!("sonora-android-{abi}.apk");
    }
    format!("sonora-{}.{}", up::platform(), if cfg!(target_os = "linux") { "tar.gz" } else { "zip" })
}

/// Where this app is installed: the folder that holds its files, and what to start.
/// Asking the system again after an update would give the replaced app.
fn installed() -> Result<&'static (PathBuf, PathBuf)> {
    static AT: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    if AT.get().is_none() {
        let exe = std::env::current_exe()?;
        // On macOS the program is at Sonora.app/Contents/MacOS/Sonora.
        let start = if cfg!(target_os = "macos") { exe.ancestors().nth(3).map(Path::to_owned) } else { Some(exe) };
        let start = start.ok_or_else(|| anyhow!("The app cannot find its own files."))?;
        let dir = start.parent().ok_or_else(|| anyhow!("The app cannot find its own files."))?.to_owned();
        let _ = AT.set((dir, start));
    }
    Ok(AT.get().expect("set above"))
}

/// Looks for a newer version of the app.
pub async fn check() -> Result<Option<Release>> {
    let found = up::check(&file_name()).await?;
    *FOUND.lock().unwrap() = found.clone();
    Ok(found)
}

/// Downloads the version that [`check`] found and puts it in place. The old app keeps running until [`restart`].
/// On Android this returns the downloaded package, because only the system may install it. `cache` is for that file.
pub async fn install(cache: &Path) -> Result<Option<PathBuf>> {
    let release = FOUND.lock().unwrap().clone().ok_or_else(|| anyhow!("Look for updates first."))?;
    let name = file_name();
    let file = &release.files[&name];
    RECEIVED.store(0, Relaxed);
    let progress = |n| RECEIVED.store(n, Relaxed);
    if cfg!(target_os = "android") {
        let to = cache.join("update.apk");
        up::download(file, &to, progress).await?;
        return Ok(Some(to));
    }
    let (dir, start) = installed()?;
    // macOS runs a freshly downloaded app from a temporary read-only copy until it is moved.
    ensure!(!dir.to_string_lossy().contains("/AppTranslocation/"), "Move Sonora to the Applications folder first, then update it.");
    let new = up::stage(file, &name, dir, progress).await?;
    if cfg!(target_os = "macos") {
        let app = new.join(start.file_name().unwrap_or_default());
        if !app.exists() {
            std::fs::rename(new.join("Sonora.app"), app)?; // its owner renamed the installed one
        }
        up::swap(&new, dir, &up::work_dir(dir).join("old"))?;
    } else if cfg!(target_os = "linux") {
        up::swap(&new.join("sonora"), dir, &up::work_dir(dir).join("old"))?;
    }
    // Windows locks files that are in use, so there the new version does this once the old one has closed.
    Ok(None)
}

/// Starts the installed version in place of this one. Returns only when that fails.
pub fn restart() -> Result<()> {
    let (dir, start) = installed()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let _ = dir;
        Err(Command::new(start).args(std::env::args_os().skip(1)).exec().into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        if cfg!(windows) {
            let new = up::work_dir(dir).join("new").join("sonora");
            Command::new(new.join("sonora.exe")).arg(FINISH).arg(start).current_dir(dir).spawn()?;
        } else {
            let wait = "while kill -0 $0 2>/dev/null; do sleep 0.1; done; exec open -n \"$1\"";
            Command::new("/bin/sh").args(["-c", wait, &std::process::id().to_string()]).arg(start).spawn()?;
        }
        std::process::exit(0)
    }
}

/// The option that makes a new Windows version finish its own installation instead of opening.
pub const FINISH: &str = "--finish-update";

/// Runs in the new Windows version, from the folder it was unpacked in, after the old one closed.
pub fn finish(start: &Path) -> Result<()> {
    let dir = start.parent().ok_or_else(|| anyhow!("no folder"))?;
    let work = up::work_dir(dir);
    let mut tries = 0;
    let result = loop {
        // Files stay locked until the old app is gone, and sometimes a virus scanner holds them a little longer.
        match up::swap(&work.join("new").join("sonora"), dir, &work.join("old")) {
            Err(_) if tries < 100 => tries += 1,
            r => break r,
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    if let Err(e) = &result {
        let _ = std::fs::write(work.join("problem.txt"), format!("{e:#}"));
    }
    Command::new(start).current_dir(dir).spawn()?;
    result
}

/// Removes what the last update left behind. Returns why it failed, if it did.
pub fn clean_up() -> Option<String> {
    let work = up::work_dir(&installed().ok()?.0);
    let problem = std::fs::read_to_string(work.join("problem.txt")).ok();
    let _ = std::fs::remove_dir_all(work);
    problem
}
