//! Lists of songs from cue sheets that lie next to long recordings.
//!
//! A sheet never adds songs to the library. It only gives an existing song its chapters, and a sheet of a CD
//! with one file per song changes nothing.

use crate::{App, db::next_rev, scan::Library};
use rusqlite::params;
use sonora_media::cue::{self, SheetFile};
use sonora_media::{Chapter, EXTENSIONS};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Sheets that were read, by place in the library, with their size and time. Most CDs that were saved as
/// files have one, and reading them all at each scan would take long on a slow disk.
pub type Known = HashMap<PathBuf, (i64, i64, Vec<SheetFile>)>;

pub struct Found {
    pub rel: String,
    pub path: PathBuf,
    pub size: i64,
    pub mtime: i64,
}

fn decode(b: &[u8]) -> String {
    let (text, _, bad) = encoding_rs::UTF_8.decode(b); // also UTF-16, when the file says so
    if bad { encoding_rs::WINDOWS_1252.decode(b).0.into_owned() } else { text.into_owned() }
}

fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// A name in lower case, without the ending of a sound file.
fn stem(name: &str) -> String {
    let name = name.to_lowercase();
    match name.rsplit_once('.') {
        Some((stem, ext)) if EXTENSIONS.contains(&ext) || ["wave", "ape", "wv", "tta", "tak"].contains(&ext) => stem.to_owned(),
        _ => name,
    }
}

/// The songs that a sheet lists for a file. The sheet may still have the name from before the recording was
/// converted or renamed.
fn songs<'a>(sheet: &'a [SheetFile], sheet_name: &str, file: &str) -> Option<&'a [Chapter]> {
    let sheet_name = sheet_name.to_lowercase();
    let own = sheet_name.strip_suffix(".cue").unwrap_or(&sheet_name);
    let found = sheet.iter().find(|f| stem(&f.name) == stem(file)).or(match sheet {
        [one] if stem(own) == stem(file) => Some(one),
        _ => None,
    })?;
    Some(&found.songs)
}

/// Stores the lists of a library, and forgets those of sheets that are gone. Returns how many songs changed.
pub fn apply(app: &App, lib: &Library, mut found: Vec<Found>, known: &mut Known) -> anyhow::Result<usize> {
    let at = |f: &Found| lib.path.join(&f.rel);
    known.retain(|p, _| !p.starts_with(&lib.path) || found.iter().any(|f| at(f) == *p));
    for f in &found {
        if known.get(&at(f)).is_some_and(|k| (k.0, k.1) == (f.size, f.mtime)) {
            continue;
        }
        // A real sheet has a few kilobytes.
        let sheet = if f.size > 1 << 20 { vec![] } else { cue::parse(&decode(&std::fs::read(&f.path)?)) };
        known.insert(at(f), (f.size, f.mtime, sheet));
    }
    // Only these can give a song its chapters. The one with the name of the recording goes first.
    found.retain(|f| known[&at(f)].2.iter().any(|s| s.songs.len() > 1));
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    let mut folders: HashMap<&str, Vec<&Found>> = HashMap::new();
    for f in &found {
        folders.entry(split(&f.rel).0).or_default().push(f);
    }
    let mut c = app.db.lock();
    let c = c.transaction()?;
    let tracks: Vec<(String, String, i64, Option<String>)> = c
        .prepare("SELECT t.id,t.relpath,t.duration_ms,s.chapters FROM tracks t LEFT JOIN tracklists s ON s.track_id=t.id WHERE t.library_id=? AND t.missing=0")?
        .query_map([lib.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for (id, rel, ms, now) in tracks {
        let (folder, file) = split(&rel);
        let mut sheets = folders.get(folder).cloned().unwrap_or_default();
        sheets.sort_by_key(|f| stem(split(&f.rel).1.trim_end_matches(".cue")) != stem(file));
        let list = sheets.iter().find_map(|f| {
            let list = songs(&known[&at(f)].2, split(&f.rel).1, file)?;
            // A sheet of another recording may go on after the end of this one.
            let list: Vec<_> = list.iter().filter(|c| c.start_ms < ms).map(|c| serde_json::json!({"startMs": c.start_ms, "title": c.title})).collect();
            (list.len() > 1).then(|| serde_json::Value::from(list).to_string())
        });
        if list == now {
            continue;
        }
        match list {
            Some(l) => c.execute("INSERT INTO tracklists VALUES(?1,?2) ON CONFLICT(track_id) DO UPDATE SET chapters=?2", params![id, l])?,
            None => c.execute("DELETE FROM tracklists WHERE track_id=?", [&id])?,
        };
        c.execute("UPDATE tracks SET rev=? WHERE id=?", params![next_rev(&c)?, id])?;
        changed += 1;
    }
    c.commit()?;
    Ok(changed)
}

/// Reads the sheets inside of long recordings that were indexed before Sonora knew about them. Runs once.
/// Ends early when `stop` says so, and starts over the next time.
pub fn look_inside(app: &App, mut stop: impl FnMut() -> bool) -> anyhow::Result<usize> {
    if app.db.setting("sheets_inside").is_some() {
        return Ok(0);
    }
    // FLAC files that are in the list already may have the marks for pauses and the end of the CD as songs.
    let files: Vec<(String, String, String, String)> = app
        .db
        .lock()
        .prepare(
            "SELECT t.id,l.path,t.relpath,t.chapters FROM tracks t JOIN libraries l ON l.id=t.library_id
             WHERE t.missing=0 AND ((t.duration_ms>=600000 AND t.chapters='[]' AND t.relpath NOT LIKE '%.m4_') OR (t.codec='flac' AND t.chapters<>'[]'))",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut changed, mut away) = (0, false);
    for (id, root, rel, now) in files {
        if stop() {
            return Ok(changed);
        }
        let path = Path::new(&root).join(rel);
        if !path.exists() {
            away = true;
            continue;
        }
        let list = chapters(&path);
        if list != now {
            let c = app.db.lock();
            c.execute("UPDATE tracks SET chapters=?,rev=? WHERE id=?", params![list, next_rev(&c)?, id])?;
            changed += 1;
        }
    }
    // The drive of a library that is not there now gets its turn later.
    if !away {
        app.db.set_setting("sheets_inside", "1")?;
    }
    Ok(changed)
}

/// The chapters inside of a file, as they are stored.
pub fn chapters(path: &Path) -> String {
    let list: serde_json::Value = sonora_media::chapters(path).into_iter().map(|c| serde_json::json!({"startMs": c.start_ms, "title": c.title})).collect();
    list.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan;

    fn sheet(file: &str, songs: &[(&str, &str)]) -> String {
        let mut s = format!("PERFORMER \"Odd Meridian\"\nFILE \"{file}\" WAVE\n");
        for (i, (title, at)) in songs.iter().enumerate() {
            s += &format!("  TRACK {:02} AUDIO\n    TITLE \"{title}\"\n    INDEX 01 {at}\n", i + 1);
        }
        s
    }

    #[test]
    fn sheets_give_existing_songs_their_chapters() {
        let dir = std::env::temp_dir().join(format!("sonora-cue-{}", crate::random_hex(4)));
        let music = dir.join("music");
        std::fs::create_dir_all(dir.join("art")).unwrap();
        let put = |name: &str, from: &str| {
            let to = music.join(name);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio").join(from), to).unwrap();
        };
        let write = |name: &str, text: &[u8]| std::fs::write(music.join(name), text).unwrap();
        let two = [("One", "00:00:00"), ("Two", "00:00:30")];
        // Converted after the sheet was made, and an accent from before Unicode.
        put("Mixes/Night.flac", "a.flac");
        write("Mixes/Night.cue", &encoding_rs::WINDOWS_1252.encode(&sheet("Night.wav", &[("Café", "00:00:00"), ("Two", "00:00:30"), ("After the end", "90:00:00")])).0);
        // Renamed without its sheet's text.
        put("Mixes/Renamed.mp3", "a.mp3");
        write("Mixes/Renamed.mp3.CUE", sheet("old name.mp3", &two).as_bytes());
        // One file per song, with a sheet for the CD.
        put("CD/01 One.flac", "a.flac");
        put("CD/02 Two.flac", "b.flac");
        write("CD/CD.cue", b"FILE \"01 One.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nFILE \"02 Two.flac\" WAVE\nTRACK 02 AUDIO\nINDEX 01 00:00:00");
        // Two sheets for one recording, and one that leads out of its folder.
        put("Both/Set.flac", "b.flac");
        write("Both/A.cue", sheet("Set.flac", &[("Wrong", "00:00:00"), ("Two", "00:00:30")]).as_bytes());
        write("Both/Set.cue", sheet("Set.flac", &two).as_bytes());
        write("CD/away.cue", sheet("../Mixes/Night.flac", &two).as_bytes());

        let (app, _rx) = App::new(dir.clone(), 0, Default::default()).unwrap();
        app.db.lock().execute("INSERT INTO libraries(name,path) VALUES('Music',?)", [music.to_str().unwrap()]).unwrap();
        let scan = || {
            scan::scan_all(&app);
            let errors = app.scan_status.lock().unwrap().errors.clone();
            assert!(errors.is_empty(), "{errors:?}");
            let c = app.db.lock();
            let mut q = c.prepare("SELECT relpath,s.chapters,rev FROM tracks LEFT JOIN tracklists s ON track_id=id WHERE missing=0 ORDER BY relpath").unwrap();
            let rows: Vec<(String, Option<String>, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
            rows.into_iter()
                .map(|(rel, list, rev)| {
                    let list: Vec<serde_json::Value> = list.map(|l| serde_json::from_str(&l).unwrap()).unwrap_or_default();
                    (rel, list.iter().map(|c| c["title"].as_str().unwrap()).collect::<Vec<_>>().join(", "), rev)
                })
                .collect::<Vec<_>>()
        };
        let short = |v: &[(String, String, i64)]| v.iter().map(|x| (x.0.clone(), x.1.clone())).collect::<Vec<_>>();
        let is = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let first = scan();
        assert_eq!(
            short(&first),
            [is("Both/Set.flac", "One, Two"), is("CD/01 One.flac", ""), is("CD/02 Two.flac", ""), is("Mixes/Night.flac", "Café, Two"), is("Mixes/Renamed.mp3", "One, Two")]
        );
        assert_eq!(scan(), first, "nothing changes by itself");

        // Only the songs whose sheets changed get a new revision.
        write("Mixes/Night.cue", sheet("Night.flac", &[("New", "00:00:00"), ("Newer", "00:00:45")]).as_bytes());
        std::fs::remove_file(music.join("Mixes/Renamed.mp3.CUE")).unwrap();
        let after = scan();
        assert_eq!(short(&after)[3..], [is("Mixes/Night.flac", "New, Newer"), is("Mixes/Renamed.mp3", "")]);
        assert_eq!(first.iter().zip(&after).map(|(a, b)| b.2 > a.2).collect::<Vec<_>>(), [false, false, false, true, true]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sheets_inside_of_files() {
        use lofty::config::WriteOptions;
        use lofty::file::AudioFile;
        let dir = std::env::temp_dir().join(format!("sonora-cue-{}", crate::random_hex(4)));
        std::fs::create_dir_all(dir.join("art")).unwrap();
        let path = dir.join("Set.flac");
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio/a.flac"), &path).unwrap();
        let mut f = std::fs::File::open(&path).unwrap();
        let mut flac = lofty::flac::FlacFile::read_from(&mut f, Default::default()).unwrap();
        flac.vorbis_comments_mut().unwrap().insert("CUESHEET".into(), sheet("CDImage.wav", &[("One", "00:00:00"), ("Two", "00:01:00")]));
        flac.save_to_path(&path, WriteOptions::default()).unwrap();
        let want = r#"[{"startMs":0,"title":"One"},{"startMs":1000,"title":"Two"}]"#;
        assert_eq!(chapters(&path), want);

        // As a server from before has it: a long recording without chapters.
        let (app, _rx) = App::new(dir.clone(), 0, Default::default()).unwrap();
        app.db.lock().execute("INSERT INTO libraries(name,path) VALUES('Music',?)", [dir.to_str().unwrap()]).unwrap();
        scan::scan_all(&app);
        app.db.lock().execute("UPDATE tracks SET chapters='[]',duration_ms=3600000", []).unwrap();
        assert_eq!(look_inside(&app, || true).unwrap(), 0, "it waits while a scan is due");
        assert_eq!(look_inside(&app, || false).unwrap(), 1);
        assert_eq!(app.db.lock().query_row("SELECT chapters FROM tracks", [], |r| r.get::<_, String>(0)).unwrap(), want);
        assert_eq!(look_inside(&app, || panic!("once is enough")).unwrap(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
