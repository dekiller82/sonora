//! The tempo and key that DJ programs write into the tags of songs.

use crate::{App, db::next_rev, scan};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use rusqlite::{Connection, params};
use std::path::Path;

#[derive(Debug, Default, PartialEq)]
pub struct Tempo {
    /// Beats per minute as the tag has it. In drum and bass that is sometimes half the real tempo.
    pub bpm: Option<f64>,
    /// Always in the Camelot notation, such as `8A`. Empty when the tag is missing or unknown.
    pub key: String,
}

/// Picks both out of a file's tags. `get` gives the text of the first tag that is not empty.
pub fn from_tags(get: impl Fn(&[ItemKey]) -> String) -> Tempo {
    Tempo { bpm: bpm(&get(&[ItemKey::Bpm, ItemKey::IntegerBpm])), key: key(&get(&[ItemKey::InitialKey])).unwrap_or_default() }
}

fn bpm(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let n = s.find(|c: char| !c.is_ascii_digit() && c != '.').map_or(&*s, |end| &s[..end]);
    n.parse().ok().filter(|b| (20.0..=500.0).contains(b)).map(|b: f64| (b * 100.0).round() / 100.0)
}

/// Reads a key as DJ programs write it: `8A` (Camelot), `1m` (Open Key), or `Am`, `A minor` and `Abmaj`.
/// Some write several at once, such as `8A/Am`. Then the first one counts.
fn key(s: &str) -> Option<String> {
    one_key(s).or_else(|| s.split(['/', '|', ',', ';', '(', ')']).flat_map(|p| p.split(" - ")).find_map(one_key))
}

fn one_key(s: &str) -> Option<String> {
    let s = s.trim();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let n = s[..digits].parse::<u32>().ok().filter(|n| (1..=12).contains(n))?;
        return match s[digits..].trim() {
            "A" | "a" => Some(format!("{n}A")),
            "B" | "b" => Some(format!("{n}B")),
            "m" | "M" => Some(format!("{}A", (n + 6) % 12 + 1)),
            "d" | "D" => Some(format!("{}B", (n + 6) % 12 + 1)),
            _ => None,
        };
    }
    let mut c = s.chars();
    // H is what German calls B.
    let mut note = match c.next()?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' | 'H' => 11,
        _ => return None,
    };
    let mut rest = c.as_str().trim_start();
    for (sign, up) in [("#", 1), ("♯", 1), ("sharp", 1), ("♭", 11), ("flat", 11), ("b", 11)] {
        if let Some(r) = rest.strip_prefix(sign) {
            (note, rest) = (note + up, r);
            break;
        }
    }
    let minor = match rest.trim() {
        "" | "M" => false,
        "m" | "-" => true,
        r => match &*r.to_lowercase() {
            "maj" | "major" | "dur" => false,
            "min" | "minor" | "mi" | "moll" => true,
            _ => return None,
        },
    };
    // A minor key has the number of the major key with the same notes, three half tones up.
    // Each step on the wheel is seven half tones, and C major is number 8.
    let number = ((if minor { note + 3 } else { note }) * 7 + 7) % 12 + 1;
    Some(format!("{number}{}", if minor { 'A' } else { 'B' }))
}

/// Remembers what a file says, also when that is nothing, so that it is read only once.
pub fn save(c: &Connection, track: &str, t: &Tempo) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT INTO tempos VALUES(?1,?2,?3) ON CONFLICT(track_id) DO UPDATE SET bpm=?2,key=?3")?.execute(params![track, t.bpm, t.key])?;
    Ok(())
}

/// Reads the tags of songs that were indexed before Sonora knew about tempo. Returns how many had something.
/// Ends early when `stop` says so, and goes on from there the next time.
pub fn fill(app: &App, mut stop: impl FnMut() -> bool) -> anyhow::Result<usize> {
    let left: Vec<(String, String, String)> = {
        let c = app.db.lock();
        let mut q = c.prepare(
            "SELECT t.id,l.path,t.relpath FROM tracks t JOIN libraries l ON l.id=t.library_id
             WHERE t.missing=0 AND NOT EXISTS(SELECT 1 FROM tempos WHERE track_id=t.id) ORDER BY l.id,t.relpath",
        )?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let mut found = 0;
    for (id, root, rel) in left {
        if stop() {
            break;
        }
        let path = Path::new(&root).join(rel);
        let tempo = match read(&path) {
            Ok(t) => t,
            // The drive may be away. A damaged file does not get better by reading it again.
            Err(_) if !path.exists() => continue,
            Err(_) => Tempo::default(),
        };
        let mut c = app.db.lock();
        let c = c.transaction()?;
        // The song may be gone by now, with its library.
        if c.query_row("SELECT EXISTS(SELECT 1 FROM tracks WHERE id=?)", [&id], |r| r.get(0))? {
            save(&c, &id, &tempo)?;
            if tempo != Tempo::default() {
                c.execute("UPDATE tracks SET rev=? WHERE id=?", params![next_rev(&c)?, id])?;
                found += 1;
            }
        }
        c.commit()?;
    }
    Ok(found)
}

fn read(path: &Path) -> anyhow::Result<Tempo> {
    let options = ParseOptions::new().read_properties(false).read_cover_art(false);
    let file = Probe::open(path)?.options(options).guess_file_type()?.read()?;
    let tags: Vec<_> = file.primary_tag().into_iter().chain(file.tags()).collect();
    Ok(from_tags(|keys| scan::first_tag(&tags, keys)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_notation_becomes_camelot() {
        for (text, want) in [
            ("8A", "8A"), ("08a", "8A"), ("12B", "12B"), ("1m", "8A"), ("1d", "8B"), ("6m", "1A"), ("12d", "7B"),
            ("Am", "8A"), ("a minor", "8A"), ("C", "8B"), ("Cmaj", "8B"), ("CM", "8B"), ("G", "9B"), ("F#m", "11A"), ("Gbm", "11A"),
            ("F♯ min", "11A"), ("Bb", "6B"), ("bb", "6B"), ("Bbm", "3A"), ("B", "1B"), ("Bm", "10A"), ("Hm", "10A"), ("Abm", "1A"), ("G#min", "1A"),
            ("Db major", "3B"), ("D flat minor", "12A"), ("E-", "9A"), ("8A/Am", "8A"), ("Am / 8A", "8A"), ("8A - 174", "8A"), ("F minor (4A)", "4A"),
        ] {
            assert_eq!(key(text).as_deref(), Some(want), "{text}");
        }
        for text in ["", "o", "0A", "13A", "8", "8C", "All", "Hello", "174", "unknown"] {
            assert_eq!(key(text), None, "{text}");
        }
    }

    #[test]
    fn tempo_is_a_number_that_music_can_have() {
        for (text, want) in [("174", Some(174.0)), ("173,98", Some(173.98)), ("87.00 BPM", Some(87.0)), (" 0174 ", Some(174.0)), ("0", None), ("", None), ("fast", None), ("17400", None), ("1.2.3", None)] {
            assert_eq!(bpm(text), want, "{text}");
        }
    }

    /// The tags of each song as apps get them, and its revision.
    fn stored(app: &App) -> Vec<(String, Option<f64>, Option<String>, i64)> {
        let c = app.db.lock();
        let mut q = c.prepare("SELECT relpath,bpm,key,rev FROM tracks LEFT JOIN tempos ON track_id=id ORDER BY relpath").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn songs_from_before_an_update_get_their_tags() {
        use lofty::config::WriteOptions;
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};
        let dir = std::env::temp_dir().join(format!("sonora-tempo-{}", crate::random_hex(4)));
        let music = dir.join("music");
        std::fs::create_dir_all(dir.join("art")).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        let put = |from: &str, to: &str, kind: TagType, tags: &[(ItemKey, &str)]| {
            let to = music.join(to);
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio").join(from), &to).unwrap();
            let mut t = Tag::new(kind);
            for (k, v) in tags {
                assert!(t.insert_text(*k, (*v).into()), "{k:?}");
            }
            t.save_to_path(&to, WriteOptions::default()).unwrap();
        };
        put("a.flac", "1.flac", TagType::VorbisComments, &[(ItemKey::Bpm, "173.98"), (ItemKey::InitialKey, "Fm")]);
        put("a.mp3", "2.mp3", TagType::Id3v2, &[(ItemKey::IntegerBpm, "87"), (ItemKey::InitialKey, "9A")]);
        put("a.m4a", "3.m4a", TagType::Mp4Ilst, &[(ItemKey::IntegerBpm, "174"), (ItemKey::InitialKey, "1m")]);
        put("a.opus", "4.opus", TagType::VorbisComments, &[(ItemKey::TrackTitle, "Bare")]);
        std::fs::write(music.join("5.flac"), "not music").unwrap();

        let (app, _rx) = App::new(dir.clone(), 0, Default::default()).unwrap();
        app.db.lock().execute("INSERT INTO libraries(name,path) VALUES('Music',?)", [music.to_str().unwrap()]).unwrap();
        scan::scan_all(&app);
        let is = |rel: &str, bpm: Option<f64>, key: &str| (rel.to_owned(), bpm, Some(key.to_owned()));
        let want = vec![is("1.flac", Some(173.98), "4A"), is("2.mp3", Some(87.0), "9A"), is("3.m4a", Some(174.0), "8A"), is("4.opus", None, "")];
        let tags = |v: &[(String, Option<f64>, Option<String>, i64)]| v.iter().map(|x| (x.0.clone(), x.1, x.2.clone())).collect::<Vec<_>>();
        let first = stored(&app);
        assert_eq!(tags(&first), want);
        assert_eq!(fill(&app, || false).unwrap(), 0);

        // As a library looks that an earlier version made.
        app.db.lock().execute("DELETE FROM tempos", []).unwrap();
        let mut turns = 0;
        assert_eq!(fill(&app, || { turns += 1; turns > 1 }).unwrap(), 1, "it stops when a scan is due");
        assert_eq!(fill(&app, || false).unwrap(), 2, "and goes on");
        let after = stored(&app);
        assert_eq!(tags(&after), want);
        // Apps fetch only the songs that have something new.
        assert_eq!(first.iter().zip(&after).map(|(a, b)| b.3 > a.3).collect::<Vec<_>>(), [true, true, true, false]);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
