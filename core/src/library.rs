//! One library made from the libraries of every server.

use crate::tempo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A track as a server describes it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub id: String,
    pub library: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: i32,
    pub disc_no: i32,
    pub year: i32,
    pub genre: String,
    pub duration_ms: i64,
    pub codec: String,
    pub sample_rate: i32,
    pub bit_depth: i32,
    pub channels: i32,
    pub bitrate: i32,
    pub lossless: bool,
    pub gain: Option<f64>,
    pub album_gain: Option<f64>,
    pub art: String,
    pub added: i64,
    pub size: i64,
    pub ext: String,
    /// Loudest sample, where 1 is the loudest possible.
    #[serde(default)]
    pub peak: Option<f64>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    /// Beats per minute as the tag has it. [`Song::bpm`] gives the real tempo.
    #[serde(default)]
    pub bpm: Option<f64>,
    /// In the Camelot notation, such as `8A`, or empty.
    #[serde(default)]
    pub musical_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub start_ms: i64,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LibraryInfo {
    pub id: i64,
    pub name: String,
    pub kind: String,
}

/// One copy of a song on one server.
#[derive(Clone, Debug)]
pub struct Source {
    pub server: String,
    pub track: Track,
    pub audiobook: bool,
}

/// A song in the combined library. Copies on several servers become one song.
#[derive(Clone, Debug)]
pub struct Song {
    pub key: String,
    /// Best quality first.
    pub sources: Vec<Source>,
}

impl Song {
    pub fn track(&self) -> &Track {
        &self.sources[0].track
    }
    /// Any copy may have them, because a .cue file can be on one server only.
    pub fn chapters(&self) -> &[Chapter] {
        self.sources.iter().map(|c| c.track.chapters.as_slice()).find(|c| !c.is_empty()).unwrap_or_default()
    }
    pub fn album_key(&self) -> String {
        album_key(self.track())
    }
    /// Any copy may have the tag.
    pub fn bpm(&self) -> Option<f64> {
        self.sources.iter().find_map(|c| tempo::bpm(&c.track))
    }
    pub fn musical_key(&self) -> &str {
        self.sources.iter().map(|c| &*c.track.musical_key).find(|k| !k.is_empty()).unwrap_or_default()
    }
}

pub(crate) fn norm(s: &str) -> String {
    let s: String = s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn artist_key(name: &str) -> String {
    let n = norm(name);
    if n.is_empty() { name.trim().to_owned() } else { n }
}

pub fn album_key(t: &Track) -> String {
    format!("{}|{}", artist_key(&t.album_artist), artist_key(&t.album))
}

/// The same recording gets the same key on every server.
/// The length is part of it, so a live or extended version with equal tags stays separate.
fn song_key(t: &Track) -> String {
    format!("{}|{}|{}|{}", album_key(t), t.disc_no.max(1), t.track_no, artist_key(&t.title))
}

/// Combines the tracks of all servers. Input order does not change the result.
pub fn merge(sources: impl IntoIterator<Item = Source>) -> Vec<Song> {
    let mut songs: BTreeMap<String, Vec<Source>> = BTreeMap::new();
    for s in sources {
        songs.entry(song_key(&s.track)).or_default().push(s);
    }
    let mut out = Vec::with_capacity(songs.len());
    for (key, mut copies) in songs {
        copies.sort_by(|a, b| {
            let rank = |s: &Source| (s.track.lossless, s.track.bit_depth, s.track.sample_rate, s.track.bitrate);
            rank(b).cmp(&rank(a)).then_with(|| (&a.server, &a.track.id).cmp(&(&b.server, &b.track.id)))
        });
        let mut groups: Vec<Vec<Source>> = Vec::new();
        for c in copies {
            match groups.iter_mut().find(|g| (g[0].track.duration_ms - c.track.duration_ms).abs() <= 3000) {
                Some(g) => g.push(c),
                None => groups.push(vec![c]),
            }
        }
        for (i, sources) in groups.into_iter().enumerate() {
            let key = if i == 0 { key.clone() } else { format!("{key}|{}", sources[0].track.duration_ms / 1000) };
            out.push(Song { key, sources });
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub text: String,
    /// Empty means all servers.
    pub servers: Vec<String>,
    pub lossless_only: bool,
    pub downloaded_only: bool,
    pub liked_only: bool,
    pub genre: Option<String>,
    pub audiobooks: bool,
    /// Also gives songs that cannot be played now, for playlists that show them greyed out.
    pub unavailable: bool,
    pub tempo: Option<TempoFilter>,
}

/// Every part that is set must fit.
#[derive(Clone, Debug, Default)]
pub struct TempoFilter {
    /// Lowest and highest beats per minute.
    pub bpm: Option<(f64, f64)>,
    /// Songs at half or double that tempo fit too.
    pub half_double: bool,
    /// Only songs without a tempo.
    pub no_bpm: bool,
    /// Camelot keys. Empty means all.
    pub keys: Vec<String>,
    /// Keys that mix well with those fit too.
    pub near_keys: bool,
    /// Only songs without a key.
    pub no_key: bool,
}

impl TempoFilter {
    fn fits(&self, s: &Song) -> bool {
        let (bpm, key) = (s.bpm(), s.musical_key());
        let tempo = match self.bpm {
            _ if self.no_bpm => bpm.is_none(),
            // Shown as whole numbers, so 173.98 is within 174 to 176. Nobody counts slower than 60 or faster than 200,
            // so "170 and up" does not find everything from 85.
            Some((from, to)) => bpm.is_some_and(|b| {
                let within = |b: f64| (from..=to).contains(&b.round());
                within(b) || self.half_double && (b <= 100.0 && within(b * 2.0) || b >= 120.0 && within(b / 2.0))
            }),
            None => true,
        };
        tempo
            && match &*self.keys {
                _ if self.no_key => key.is_empty(),
                [] => true,
                keys => keys.iter().any(|k| k == key || self.near_keys && tempo::fits(k, key)),
            }
    }
}

/// Whether a copy can be played now. `away` has the servers that cannot be reached.
pub fn available(c: &Source, away: &HashSet<String>, downloaded: &HashSet<(String, String)>) -> bool {
    !away.contains(&c.server) || downloaded.contains(&(c.server.clone(), c.track.id.clone()))
}

/// Applies filters. When servers are chosen, each song keeps only its copies on those servers.
/// Copies that cannot be played now are left out.
pub fn filter(songs: &[Song], f: &Filter, liked: &HashSet<String>, downloaded: &HashSet<(String, String)>, away: &HashSet<String>) -> Vec<Song> {
    let words: Vec<String> = norm(&f.text).split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect();
    songs
        .iter()
        .filter_map(|s| {
            if f.liked_only && !liked.contains(&s.key) {
                return None;
            }
            let mut sources: Vec<Source> = s
                .sources
                .iter()
                .filter(|c| {
                    c.audiobook == f.audiobooks
                        && (f.servers.is_empty() || f.servers.contains(&c.server))
                        && (!f.lossless_only || c.track.lossless)
                        && (!f.downloaded_only || downloaded.contains(&(c.server.clone(), c.track.id.clone())))
                })
                .cloned()
                .collect();
            if !away.is_empty() {
                let can = |c: &Source| available(c, away, downloaded);
                if !f.unavailable || sources.iter().any(can) {
                    sources.retain(can);
                }
            }
            let t = &sources.first()?.track;
            if f.genre.as_ref().is_some_and(|g| !t.genre.eq_ignore_ascii_case(g)) {
                return None;
            }
            if !words.is_empty() {
                let hay = norm(&format!("{} {} {} {}", t.title, t.artist, t.album, t.album_artist));
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    return None;
                }
            }
            let song = Song { key: s.key.clone(), sources };
            f.tempo.as_ref().is_none_or(|t| t.fits(&song)).then_some(song)
        })
        .collect()
}

/// Finds songs by the id a server uses for them.
pub fn index(songs: &[Song]) -> HashMap<(String, String), usize> {
    songs
        .iter()
        .enumerate()
        .flat_map(|(i, s)| s.sources.iter().map(move |c| ((c.server.clone(), c.track.id.clone()), i)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(server: &str, title: &str, ms: i64, lossless: bool, bits: i32) -> Source {
        Source {
            server: server.into(),
            audiobook: false,
            track: Track {
                id: format!("{server}-{title}-{ms}"), library: 1, title: title.into(), artist: "Mira Voss".into(), album: "Copper".into(),
                album_artist: "Mira Voss".into(), track_no: 1, disc_no: 0, year: 2024, genre: "Electronic".into(), duration_ms: ms,
                codec: "flac".into(), sample_rate: 44100, bit_depth: bits, channels: 2, bitrate: 0, lossless, gain: None, album_gain: None, peak: None, chapters: vec![], bpm: None, musical_key: String::new(),
                art: String::new(), added: 0, size: 0, ext: "flac".into(),
            },
        }
    }

    #[test]
    fn copies_become_one_song_with_the_best_first() {
        let a = merge([src("a", "Static Bloom", 40000, false, 0), src("b", "static  bloom!", 40900, true, 24), src("c", "Static Bloom", 40000, true, 16)]);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].sources.iter().map(|s| s.server.as_str()).collect::<Vec<_>>(), ["b", "c", "a"]);
    }

    #[test]
    fn a_tracklist_can_come_from_any_copy() {
        let mut b = src("b", "Mix", 40000, false, 0);
        b.track.chapters = vec![Chapter { start_ms: 0, title: "Opener".into() }];
        let all = merge([src("a", "Mix", 40000, true, 16), b]);
        assert_eq!((all[0].sources[0].server.as_str(), all[0].chapters().len()), ("a", 1));
    }

    #[test]
    fn other_lengths_stay_separate() {
        let a = merge([src("a", "Wire", 40000, true, 16), src("b", "Wire", 300000, true, 16)]);
        assert_eq!(a.len(), 2);
        assert_ne!(a[0].key, a[1].key);
    }

    #[test]
    fn filters_pick_the_copy_from_the_chosen_server() {
        let all = merge([src("a", "Wire", 40000, false, 0), src("b", "Wire", 40000, true, 24)]);
        let none = (HashSet::new(), HashSet::new());
        let only_a = filter(&all, &Filter { servers: vec!["a".into()], ..Default::default() }, &none.0, &none.1, &none.0);
        assert_eq!(only_a[0].sources[0].server, "a");
        let f = Filter { servers: vec!["a".into()], lossless_only: true, ..Default::default() };
        assert!(filter(&all, &f, &none.0, &none.1, &none.0).is_empty());
        assert_eq!(filter(&all, &Filter { text: "voss wir".into(), ..Default::default() }, &none.0, &none.1, &none.0).len(), 1);
        assert!(filter(&all, &Filter { text: "voss zzz".into(), ..Default::default() }, &none.0, &none.1, &none.0).is_empty());
    }

    #[test]
    fn tempo_and_key_filters() {
        let all = merge([("Slow", Some(87.0), "8A"), ("Fast", Some(173.98), "9A"), ("House", Some(124.0), "3B"), ("Bare", None, "")].map(|(title, bpm, key)| {
            let mut s = src("a", title, 40000, true, 16);
            (s.track.bpm, s.track.musical_key) = (bpm, key.into());
            s
        }));
        let none = HashSet::new();
        let get = |t: TempoFilter| filter(&all, &Filter { tempo: Some(t), ..Default::default() }, &none, &HashSet::new(), &none).iter().map(|s| s.track().title.clone()).collect::<Vec<_>>();
        let range = TempoFilter { bpm: Some((174.0, 176.0)), ..Default::default() };
        assert_eq!(get(range.clone()), ["Fast"]);
        assert_eq!(get(TempoFilter { half_double: true, ..range.clone() }), ["Fast", "Slow"]);
        assert_eq!(get(TempoFilter { bpm: Some((170.0, f64::MAX)), half_double: true, ..Default::default() }), ["Fast", "Slow"], "not twice 124");
        let key = TempoFilter { keys: vec!["8A".into()], ..Default::default() };
        assert_eq!(get(key.clone()), ["Slow"]);
        assert_eq!(get(TempoFilter { near_keys: true, ..key }), ["Fast", "Slow"]);
        assert_eq!(get(TempoFilter { no_bpm: true, ..Default::default() }), ["Bare"]);
        assert_eq!(get(TempoFilter { no_key: true, ..range }), Vec::<String>::new());
        assert_eq!(get(TempoFilter::default()).len(), 4);
    }

    #[test]
    fn songs_of_an_unreachable_server_are_left_out() {
        let all = merge([src("a", "Wire", 40000, false, 0), src("b", "Wire", 40000, true, 24), src("b", "Glass", 40000, true, 24), src("b", "Kept", 40000, true, 24)]);
        let (liked, away) = (HashSet::new(), HashSet::from(["b".to_owned()]));
        let kept = all.iter().find(|s| s.track().title == "Kept").unwrap().track().id.clone();
        let downloaded = HashSet::from([("b".to_owned(), kept)]);
        let get = |f: Filter| filter(&all, &f, &liked, &downloaded, &away).iter().map(|s| (s.track().title.clone(), s.sources[0].server.clone())).collect::<Vec<_>>();
        let is = |title: &str, server: &str| (title.to_owned(), server.to_owned());
        assert_eq!(get(Filter::default()), [is("Kept", "b"), is("Wire", "a")], "the download and the copy that is left");
        assert_eq!(get(Filter { unavailable: true, ..Default::default() }), [is("Glass", "b"), is("Kept", "b"), is("Wire", "a")]);
        assert!(get(Filter { servers: vec!["b".into()], text: "glass".into(), ..Default::default() }).is_empty());
    }

    #[test]
    fn names_without_letters_keep_their_own_key() {
        assert_ne!(artist_key("!!!"), artist_key("???"));
        assert_eq!(artist_key("AC/DC"), artist_key("ac dc"));
    }
}
