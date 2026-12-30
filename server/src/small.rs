//! Small copies of songs for mobile connections. They are made when asked for, and the least used go first.

use crate::{App, scan};
use anyhow::{Result, anyhow, ensure};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const RATES: [u32; 3] = [96, 160, 256];
/// Room for a few hundred hours.
const KEEP: u64 = 4 << 30;

/// The file with the small copy, or `None` when there is no such track.
pub async fn copy(app: &Arc<App>, id: &str, kbps: u32) -> Result<Option<PathBuf>> {
    ensure!(RATES.contains(&kbps), "The server does not know this quality.");
    let Some((song, mtime, _)) = scan::track_path(app, id)? else { return Ok(None) };
    let dir = app.dir.join("small");
    let file = dir.join(format!("{id}-{mtime}-{kbps}.opus"));
    if used(&file) {
        return Ok(Some(file));
    }
    // One at a time, so that a whole queue does not slow the computer down.
    let _turn = app.small_turn.lock().await;
    if used(&file) {
        return Ok(Some(file));
    }
    let to = file.clone();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        let part = to.with_extension("part");
        let mut out = std::io::BufWriter::new(std::fs::File::create(&part)?);
        sonora_media::small::encode(&song, &mut out, kbps)?;
        out.into_inner().map_err(|e| anyhow!("{e}"))?.sync_all()?;
        std::fs::rename(&part, &to)?;
        make_room(&dir, KEEP)
    })
    .await??;
    Ok(Some(file))
}

/// Marks a copy as used now. False when it does not exist.
fn used(file: &Path) -> bool {
    std::fs::File::options().append(true).open(file).and_then(|f| f.set_modified(SystemTime::now())).is_ok()
}

fn make_room(dir: &Path, keep: u64) -> Result<()> {
    let mut files: Vec<_> = std::fs::read_dir(dir)?.flatten().filter_map(|f| Some((f.metadata().ok()?, f.path()))).collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0.modified().ok()));
    let mut total = 0;
    for (m, path) in files {
        total += m.len();
        if total > keep {
            // Someone may be listening to it on Windows. Then it goes next time.
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_used_copies_go_first() {
        let dir = std::env::temp_dir().join(format!("sonora-small-{}", crate::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            std::fs::write(dir.join(name), [0; 100]).unwrap();
            let f = std::fs::File::options().append(true).open(dir.join(name)).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(i as u64 * 60)).unwrap();
        }
        assert!(used(&dir.join("a")) && !used(&dir.join("d")));
        make_room(&dir, 250).unwrap();
        assert!(dir.join("a").exists() && !dir.join("b").exists() && dir.join("c").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
