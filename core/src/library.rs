//! One library made from the libraries of every server.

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
    #[serde(default)]
    pub cues: Vec<CueSet>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub start_ms: i64,
    pub title: String,
}

/// The hotcues that one DJ program made for a song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CueSet {
    pub from: String,
    pub cues: Vec<Cue>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cue {
    /// Counts from zero. In Serato, loops come after the eight cues.
    pub slot: i64,
    pub start_ms: i64,
    /// A loop when this is set.
    #[serde(default)]
    pub end_ms: Option<i64>,
    pub name: String,
    pub color: u32,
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
    pub fn album_key(&self) -> String {
        album_key(self.track())
    }
    /// From the best copy that has any. Another copy counts only when it is cut the same.
    pub fn cues(&self) -> &[CueSet] {
        let best = self.track().duration_ms;
        let same = |s: &&Source| (s.track.duration_ms - best).abs() <= 100 && !s.track.cues.is_empty();
        self.sources.iter().find(same).map_or(&[], |s| &s.track.cues)
    }
}

fn norm(s: &str) -> String {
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
            Some(Song { key: s.key.clone(), sources })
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
                codec: "flac".into(), sample_rate: 44100, bit_depth: bits, channels: 2, bitrate: 0, lossless, gain: None, album_gain: None, peak: None, chapters: vec![], cues: vec![],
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
    fn cues_come_from_the_best_copy_that_fits() {
        let with = |mut s: Source, name: &str| {
            s.track.cues = vec![CueSet { from: name.into(), cues: vec![Cue { slot: 0, start_ms: 5, end_ms: None, name: String::new(), color: 0 }] }];
            s
        };
        let song = |other: i64| merge([src("a", "Wire", 40000, true, 24), with(src("b", "Wire", 40000 + other, true, 16), "Serato"), with(src("c", "Wire", 40000, false, 0), "Traktor")]).remove(0);
        assert_eq!(song(50).cues()[0].from, "Serato");
        assert_eq!(song(900).cues()[0].from, "Traktor", "a copy with other silence at the start has its cues elsewhere");
        // Libraries saved by an older version have none.
        let mut old = serde_json::to_value(&src("a", "Wire", 1, true, 16).track).unwrap();
        old.as_object_mut().unwrap().remove("cues");
        assert!(serde_json::from_value::<Track>(old).unwrap().cues.is_empty());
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
