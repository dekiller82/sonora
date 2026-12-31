//! Cue sheets: the list of songs in a long recording.

use crate::Chapter;

/// A sheet can describe several files. A CD that was saved as one file per song has a sheet with one song for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetFile {
    /// The name without folders. Often not up to date, because the sheet was made before the recording was converted.
    pub name: String,
    pub songs: Vec<Chapter>,
}

/// Reads as much of a sheet as makes sense. Lines that are unknown or damaged are skipped.
pub fn parse(text: &str) -> Vec<SheetFile> {
    let mut files: Vec<SheetFile> = vec![];
    let mut everyone = String::new();
    // Performer and title of the song that the lines are about now. Nothing before the first song, and in data tracks.
    let mut song: Option<(String, String)> = None;
    let mut in_songs = false;
    let mut count = 0;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        match &*word.to_ascii_uppercase() {
            "FILE" => {
                // The type of the file comes after the name, which is not always in quotes.
                let name = match rest.strip_prefix('"').and_then(|r| r.rsplit_once('"')) {
                    Some((name, _)) => name,
                    None => rest.rsplit_once(char::is_whitespace).map_or(rest, |(name, _)| name),
                };
                files.push(SheetFile { name: name.rsplit(['/', '\\']).next().unwrap_or_default().trim().to_owned(), songs: vec![] });
            }
            "TRACK" => {
                in_songs = true;
                let audio = rest.split_whitespace().nth(1).is_none_or(|t| t.eq_ignore_ascii_case("AUDIO"));
                song = audio.then(Default::default);
                count += 1;
            }
            "PERFORMER" if !in_songs => everyone = words(rest),
            "PERFORMER" => {
                if let Some(s) = &mut song {
                    s.0 = words(rest);
                }
            }
            "TITLE" => {
                if let Some(s) = &mut song {
                    s.1 = words(rest);
                }
            }
            "INDEX" => {
                // 01 is where the song starts. 00 is the pause before it.
                let Some((n, at)) = rest.split_once(char::is_whitespace) else { continue };
                if n.parse() != Ok(1) || files.len() > 1000 || count > 1000 {
                    continue;
                }
                let (Some(start_ms), Some((by, title))) = (time(at.trim()), song.take()) else { continue };
                let title = match (&*by, &*title) {
                    ("", "") => format!("Track {count}"),
                    (by, "") => by.to_owned(),
                    ("", title) => title.to_owned(),
                    (by, title) if by == everyone => title.to_owned(),
                    (by, title) => format!("{by} – {title}"),
                };
                if files.is_empty() {
                    files.push(SheetFile { name: String::new(), songs: vec![] });
                }
                files.last_mut().unwrap().songs.push(Chapter { start_ms, title });
            }
            _ => {}
        }
    }
    for f in &mut files {
        f.songs.sort_by_key(|c| c.start_ms);
        f.songs.dedup_by_key(|c| c.start_ms);
    }
    files
}

fn words(s: &str) -> String {
    let s = s.strip_prefix('"').map_or(s, |r| r.strip_suffix('"').unwrap_or(r));
    s.chars().filter(|c| !c.is_control()).take(300).collect::<String>().trim().to_owned()
}

/// Minutes, seconds and frames, of which there are 75 in a second.
fn time(s: &str) -> Option<i64> {
    let mut p = s.split(':').map(|p| p.parse::<u32>().ok().map(i64::from));
    let (m, sec, frames) = (p.next()??, p.next()??, p.next().unwrap_or(Some(0))?);
    (sec < 60 && frames < 75 && p.next().is_none()).then_some((m * 60 + sec) * 1000 + frames * 1000 / 75)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(f: &SheetFile) -> Vec<(i64, &str)> {
        f.songs.iter().map(|c| (c.start_ms, &*c.title)).collect()
    }

    #[test]
    fn a_mix() {
        let sheet = parse(concat!(
            "\u{feff}REM GENRE \"Drum & Bass\"\r\nPERFORMER \"Odd Meridian\"\r\nTITLE \"Night Shift, Live\"\r\nFILE \"C:\\Mixes\\Night \"Shift\".wav\" WAVE\r\n",
            "  TRACK 01 AUDIO\r\n    TITLE \"Loading Bay\"\r\n    PERFORMER \"Odd Meridian\"\r\n    INDEX 01 00:00:00\r\n",
            "  TRACK 02 AUDIO\r\n    TITLE \"Redshift\"\r\n    PERFORMER \"Nightferry\"\r\n    INDEX 00 04:58:00\r\n    INDEX 01 05:00:37\r\n    INDEX 02 06:00:00\r\n",
            "  track 03 audio\r\n    INDEX 01 125:30:74\r\n  TRACK 04 AUDIO\r\n    TITLE \"Broken\"\r\n    INDEX 01 99:99\r\n",
        ));
        assert_eq!(sheet.len(), 1);
        assert_eq!(sheet[0].name, "Night \"Shift\".wav");
        assert_eq!(songs(&sheet[0]), [(0, "Loading Bay"), (300_493, "Nightferry – Redshift"), (7_530_986, "Track 3")]);
    }

    #[test]
    fn one_file_per_song() {
        // Some programs put the pause before a song at the end of the file before it.
        let sheet = parse("FILE 01.flac WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE Two\nINDEX 00 03:00:00\nFILE \"02 Two.flac\" WAVE\nINDEX 01 00:00:00");
        assert_eq!(sheet.iter().map(|f| (&*f.name, f.songs.len())).collect::<Vec<_>>(), [("01.flac", 1), ("02 Two.flac", 1)]);
        assert_eq!(sheet[1].songs[0].title, "Two");
    }

    #[test]
    fn damage_does_no_harm() {
        assert!(parse("").is_empty());
        assert!(parse("FILE").iter().all(|f| f.songs.is_empty()));
        assert_eq!(songs(&parse("TRACK 01 AUDIO\nINDEX 01 00:01:00\nTRACK 02 MODE1/2352\nINDEX 01 01:00:00")[0]), [(1000, "Track 1")]);
        parse("INDEX 01 99999999999:00:00\nTRACK\nINDEX 01 4294967295:59:74\nFILE \"\nTITLE \"\nINDEX 01");
    }
}
