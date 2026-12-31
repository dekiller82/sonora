//! Where the server keeps its data when the command line does not say it.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// A place of this program for this person.
fn home() -> Result<PathBuf> {
    let var = |n: &str| std::env::var_os(n).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(windows) {
        return Ok(var("LOCALAPPDATA").context("Windows does not say where programs keep their data")?.join("Sonora Server"));
    }
    let share = var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")));
    Ok(share.context("this account has no home folder")?.join("sonora-server"))
}

fn has_server(dir: &Path) -> bool {
    dir.join("sonora.db").exists()
}

/// The data folder, or the chosen one that is missing now. A new empty server in its place would look like lost data.
pub fn current() -> Result<Result<PathBuf, PathBuf>> {
    let next_to_program = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("sonora-data")));
    Ok(find(&home()?, next_to_program))
}

fn find(home: &Path, next_to_program: Option<PathBuf>) -> Result<PathBuf, PathBuf> {
    if let Ok(chosen) = std::fs::read_to_string(home.join("folder.txt")) {
        let chosen = PathBuf::from(chosen.trim());
        return if chosen.is_dir() { Ok(chosen) } else { Err(chosen) };
    }
    // sonora-server makes this one when it is started from its folder.
    Ok(next_to_program.filter(|d| has_server(d)).unwrap_or_else(|| home.join("data")))
}

/// The data folder that somebody means by picking this one, and whether a server is in it.
pub fn inside(picked: &Path) -> (PathBuf, bool) {
    let below = picked.join("sonora-data");
    if has_server(picked) {
        return (picked.into(), true);
    }
    let empty = std::fs::read_dir(picked).is_ok_and(|mut d| d.next().is_none());
    // Not between other files, such as the music itself.
    if empty { (picked.into(), false) } else { (below.clone(), has_server(&below)) }
}

pub fn remember(data: &Path) -> Result<()> {
    remember_in(&home()?, data)
}

fn remember_in(home: &Path, data: &Path) -> Result<()> {
    let text = data.to_str().context("its name has unusual characters")?;
    std::fs::create_dir_all(data)?;
    std::fs::create_dir_all(home)?;
    Ok(std::fs::write(home.join("folder.txt"), text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_right_folder() {
        let d = std::env::temp_dir().join(format!("sonora-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (home, old, music) = (d.join("home"), d.join("program/sonora-data"), d.join("music"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        assert_eq!(find(&home, Some(old.clone())), Ok(home.join("data")));
        std::fs::write(old.join("sonora.db"), "").unwrap();
        assert_eq!(find(&home, Some(old.clone())), Ok(old.clone()));

        assert_eq!(inside(&old), (old.clone(), true));
        assert_eq!(inside(&d.join("program")), (old.clone(), true));
        assert_eq!(inside(&music), (music.clone(), false));
        std::fs::write(music.join("song.flac"), "").unwrap();
        let new = music.join("sonora-data");
        assert_eq!(inside(&music), (new.clone(), false));

        remember_in(&home, &new).unwrap();
        assert_eq!(find(&home, Some(old.clone())), Ok(new.clone()));
        std::fs::remove_dir_all(&new).unwrap();
        assert_eq!(find(&home, Some(old)), Err(new));
        std::fs::remove_dir_all(d).unwrap();
    }
}
