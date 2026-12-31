//! Finds the copy in the library that is the same recording as a song from elsewhere, such as a streaming service.
//!
//! Playing the wrong version is worse than missing a match, so a live take, remix or edit only matches its own kind.

use crate::library::{Song, Source};
use std::collections::{BTreeSet, HashMap};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// A song as the other catalogue describes it.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub duration_ms: i64,
    /// Kilobits per second of the lossy stream it would be played with.
    pub kbps: i32,
}

/// Copies of one recording differ by a little silence, other versions usually by more.
const SLACK_MS: i64 = 3000;

/// Words that make it another recording.
const VERSIONS: [&str; 24] = [
    "live", "remix", "mix", "edit", "acoustic", "instrumental", "demo", "karaoke", "cover", "unplugged", "extended", "vip", "dub", "bootleg",
    "rework", "flip", "slowed", "sped", "nightcore", "orchestral", "acapella", "session", "sessions", "rerecorded",
];
/// Words that only say where or how the same recording was published.
const EDITIONS: [&str; 15] = [
    "remaster", "remastered", "explicit", "clean", "mono", "stereo", "deluxe", "bonus", "album", "single", "original", "from", "feat", "ft", "featuring",
];

fn words(s: &str) -> Vec<String> {
    // Apostrophes are written in many ways or left out: don't, don’t, dont.
    let s: String = s.nfkd().filter(|c| !is_combining_mark(*c) && !matches!(c, '\'' | '’' | '‘' | '`')).flat_map(char::to_lowercase).collect();
    s.replace('&', " and ").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// The title without its additions, and what the additions say about the version.
#[derive(Debug, PartialEq)]
struct Title {
    name: String,
    version: BTreeSet<String>,
}

fn title(t: &str) -> Title {
    let mut name = String::new();
    let mut extras: Vec<String> = vec![];
    // Additions are in brackets, or after a dash with spaces around it.
    let mut inside: Option<(char, String)> = None;
    for c in t.chars() {
        match (&mut inside, c) {
            (None, '(' | '[') if !name.trim().is_empty() => inside = Some((if c == '(' { ')' } else { ']' }, String::new())),
            (Some((end, text)), c) if c == *end => {
                extras.push(std::mem::take(text));
                inside = None;
            }
            (Some((_, text)), c) => text.push(c),
            (None, c) => name.push(c),
        }
    }
    extras.extend(inside.map(|i| i.1));
    let mut parts = name.split(" - ");
    let mut kept = parts.next().unwrap_or_default().to_owned();
    let mut version = BTreeSet::new();
    for p in parts.map(str::to_owned).chain(extras) {
        let w = words(&p);
        let known = |list: &[&str]| w.iter().any(|w| list.contains(&w.as_str()));
        if known(&VERSIONS) {
            // The whole addition counts, so that remixes by two people stay apart. Its year and "version" do not.
            version.extend(w.into_iter().filter(|w| w != "version" && w != "original" && !(w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()))));
        } else if !known(&EDITIONS) {
            kept = format!("{kept} {p}"); // part of the name, such as "(I Can't Get No) Satisfaction"
        }
    }
    let mut name = words(&kept);
    if let Some(i) = name.iter().position(|w| w == "feat" || w == "ft" || w == "featuring").filter(|i| *i > 0) {
        name.truncate(i);
    }
    // Every song is a "mix" of itself: "Original Mix" and "Album Version" are the plain recording.
    if version.iter().all(|w| w == "mix") {
        version.clear();
    }
    Title { name: if name.is_empty() { t.trim().to_lowercase() } else { name.join(" ") }, version }
}

/// Each name in a list of artists that one tag holds.
fn people<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for n in names {
        let w = words(n);
        out.insert(w.join(" ")); // names such as "Simon & Garfunkel" also stay whole
        for part in n.split([',', ';', '/', '&']) {
            for p in words(part).split(|w| matches!(w.as_str(), "feat" | "ft" | "featuring" | "vs" | "x" | "with")) {
                out.insert(p.join(" "));
            }
        }
    }
    let the: Vec<_> = out.iter().filter_map(|n| n.strip_prefix("the ").map(str::to_owned)).collect();
    out.extend(the);
    out.remove("");
    out
}

/// The songs of a library, ready to look up many others.
pub struct Matcher<'a> {
    songs: &'a [Song],
    by_name: HashMap<String, Vec<usize>>,
}

impl<'a> Matcher<'a> {
    pub fn new(songs: &'a [Song]) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in songs.iter().enumerate() {
            if !s.sources[0].audiobook {
                by_name.entry(title(&s.track().title).name).or_default().push(i);
            }
        }
        Self { songs, by_name }
    }

    /// The same recording in the library, whatever its quality.
    pub fn find(&self, w: &Wanted) -> Option<&'a Song> {
        let t = title(&w.title);
        let who = people(w.artists.iter().map(String::as_str));
        let album = title(&w.album).name;
        let near = |s: &Song| (s.track().duration_ms - w.duration_ms).abs();
        self.by_name
            .get(&t.name)?
            .iter()
            .map(|i| &self.songs[*i])
            .filter(|s| near(s) <= SLACK_MS && title(&s.track().title).version == t.version)
            .filter(|s| !people([s.track().artist.as_str(), s.track().album_artist.as_str()]).is_disjoint(&who))
            .min_by_key(|s| (title(&s.track().album).name != album, !s.track().lossless, near(s)))
    }

    /// The copy to play instead of the stream, if there is one that sounds at least as good.
    pub fn better(&self, w: &Wanted, usable: impl Fn(&Source) -> bool) -> Option<(&'a Song, &'a Source)> {
        let s = self.find(w)?;
        // The best copy comes first.
        let c = s.sources.iter().find(|c| usable(c))?;
        (c.track.lossless || c.track.bitrate >= w.kbps).then_some((s, c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Track, merge};

    fn song(title: &str, artist: &str, album: &str, ms: i64, lossless: bool, bitrate: i32) -> Source {
        let track = serde_json::from_value::<Track>(serde_json::json!({
            "id": format!("{title}{artist}{album}{ms}"), "library": 1, "title": title, "artist": artist, "album": album, "albumArtist": artist,
            "trackNo": 1, "discNo": 1, "year": 2000, "genre": "", "durationMs": ms, "codec": "", "sampleRate": 44100, "bitDepth": 16,
            "channels": 2, "bitrate": bitrate, "lossless": lossless, "gain": null, "albumGain": null, "art": "", "added": 0, "size": 0, "ext": "flac",
        }));
        Source { server: "a".into(), audiobook: false, track: track.unwrap() }
    }

    fn wanted(title: &str, artists: &[&str], ms: i64) -> Wanted {
        Wanted { title: title.into(), artists: artists.iter().map(|s| s.to_string()).collect(), album: String::new(), duration_ms: ms, kbps: 320 }
    }

    fn finds(have: (&str, &str), want: (&str, &[&str])) -> bool {
        let l = merge([song(have.0, have.1, "Album", 200_000, true, 900)]);
        Matcher::new(&l).find(&wanted(want.0, want.1, 201_000)).is_some()
    }

    #[test]
    fn the_same_recording_is_found_however_it_is_written() {
        assert!(finds(("Don't Stop Me Now", "Queen"), ("Don’t Stop Me Now - Remastered 2011", &["Queen"])));
        assert!(finds(("Déjà Vu (feat. Jay-Z)", "Beyoncé"), ("Deja Vu", &["Beyonce", "JAY-Z"])));
        assert!(finds(("Tarantula ft. $pyda", "Pendulum & Fresh"), ("Tarantula (feat. $pyda & Tenor Fly)", &["Pendulum", "Fresh"])));
        assert!(finds(("(I Can't Get No) Satisfaction", "The Rolling Stones"), ("(I Can't Get No) Satisfaction - Mono Version", &["Rolling Stones"])));
        assert!(finds(("Strobe (Original Mix)", "deadmau5"), ("Strobe", &["deadmau5"])));
        assert!(finds(("The Boxer", "Simon & Garfunkel"), ("The Boxer", &["Simon & Garfunkel"])));
        assert!(finds(("夜に駆ける", "YOASOBI"), ("夜に駆ける", &["YOASOBI"])));
    }

    #[test]
    fn other_versions_and_other_artists_are_not() {
        assert!(!finds(("One", "Metallica"), ("One - Live", &["Metallica"])));
        assert!(!finds(("One (Live)", "Metallica"), ("One", &["Metallica"])));
        assert!(!finds(("Hurt", "Nine Inch Nails"), ("Hurt", &["Johnny Cash"])));
        assert!(!finds(("Cracks (Flux Pavilion Remix)", "Freestylers"), ("Cracks - Ed Rush Remix", &["Freestylers"])));
        assert!(!finds(("Blinding Lights (Slowed)", "The Weeknd"), ("Blinding Lights", &["The Weeknd"])));
        let l = merge([song("Wire", "Mira", "Album", 200_000, true, 900)]);
        assert!(Matcher::new(&l).find(&wanted("Wire", &["Mira"], 260_000)).is_none(), "another length");
    }

    #[test]
    fn only_a_copy_that_sounds_as_good_replaces_the_stream() {
        let w = wanted("Wire", &["Mira"], 200_000);
        let plays = |lossless, bitrate, can: bool| {
            let l = merge([song("Wire", "Mira", "Album", 200_000, lossless, bitrate)]);
            Matcher::new(&l).better(&w, |_| can).is_some()
        };
        assert!(plays(true, 700, true));
        assert!(plays(false, 320, true));
        assert!(!plays(false, 192, true));
        assert!(!plays(true, 700, false), "its server cannot be reached");
    }

    #[test]
    fn the_copy_from_the_same_album_comes_first() {
        let l = merge([song("Wire", "Mira", "Best Of", 200_000, true, 900), song("Wire", "Mira", "Copper", 200_500, true, 900)]);
        let w = Wanted { album: "Copper (Deluxe Edition)".into(), ..wanted("Wire", &["Mira"], 200_000) };
        assert_eq!(Matcher::new(&l).find(&w).unwrap().track().album, "Copper");
    }
}
