//! Playlists that fill themselves. The rules are kept on a server, and the songs are worked out on the device, from
//! every server it uses.

use crate::library::Song;
use crate::mixes::{Heard, genres};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

const DAY: i64 = 86_400_000;

/// How long ago something was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Age {
    pub days: u32,
    /// Longer ago than that, or never. Otherwise within those days.
    pub longer: bool,
}

impl Age {
    /// `at` is 0 for never.
    fn fits(&self, at: i64, now: i64) -> bool {
        (at < now - self.days as i64 * DAY) == self.longer
    }
}

/// A song must match every rule that is set. Rules of a newer app cannot be read at all, because leaving one out would
/// give the wrong songs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Rules {
    /// Only liked songs, or only others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liked: Option<bool>,
    /// One of these. Empty means all.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year_from: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year_to: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<Age>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plays_from: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plays_to: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played: Option<Age>,
    pub sort: Sort,
    /// The other way around.
    pub backward: bool,
    /// The most songs, after sorting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Each starts with what people look for first: A, the newest, or the most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sort {
    #[default]
    Added,
    Title,
    Artist,
    Year,
    Plays,
    Played,
    /// New each time.
    Random,
}

/// Any copy may have the tag.
fn year(s: &Song) -> i32 {
    s.sources.iter().map(|c| c.track.year).find(|y| *y > 0).unwrap_or(0)
}

/// The keys of the songs that match, in order. `liked` has every liked song.
pub fn fill(songs: &[Song], rules: &Rules, heard: &HashMap<String, Heard>, liked: &HashMap<String, i64>, now: i64, rng: &mut StdRng) -> Vec<String> {
    let wanted: Vec<String> = rules.genres.iter().map(|g| g.trim().to_lowercase()).collect();
    let get = |s: &Song| heard.get(&s.key).copied().unwrap_or_default();
    let fits = |s: &&Song| {
        let (h, y) = (get(s), year(s));
        !s.sources[0].audiobook
            && rules.liked.is_none_or(|on| liked.contains_key(&s.key) == on)
            && (wanted.is_empty() || genres(s).any(|g| wanted.contains(&g)))
            && rules.year_from.is_none_or(|from| y >= from)
            && rules.year_to.is_none_or(|to| y > 0 && y <= to)
            && rules.added.is_none_or(|a| a.fits(s.track().added, now))
            && rules.plays_from.is_none_or(|n| h.plays >= n as i64)
            && rules.plays_to.is_none_or(|n| h.plays <= n as i64)
            && rules.played.is_none_or(|a| a.fits(h.played, now))
    };
    let mut out: Vec<&Song> = songs.iter().filter(fits).collect();
    if rules.sort == Sort::Random {
        out.shuffle(rng);
    } else {
        let most = |f: &dyn Fn(&Song) -> i64, a: &Song, b: &Song| f(b).cmp(&f(a));
        let text = |f: &dyn Fn(&Song) -> String, a: &Song, b: &Song| f(a).cmp(&f(b));
        let title = |s: &Song| s.track().title.to_lowercase();
        out.sort_by(|a, b| {
            let c = match rules.sort {
                Sort::Title => text(&title, a, b),
                Sort::Artist => text(&|s| s.track().artist.to_lowercase(), a, b),
                Sort::Added => most(&|s| s.track().added, a, b),
                Sort::Year => most(&|s| year(s) as i64, a, b),
                Sort::Plays => most(&|s| get(s).plays, a, b),
                Sort::Played => most(&|s| get(s).played, a, b),
                Sort::Random => Ordering::Equal,
            };
            (if rules.backward { c.reverse() } else { c }).then_with(|| title(a).cmp(&title(b))).then_with(|| a.key.cmp(&b.key))
        });
    }
    out.truncate(rules.limit.map_or(usize::MAX, |n| n as usize));
    out.into_iter().map(|s| s.key.clone()).collect()
}

/// The genres to choose from, in alphabetical order, as the tags write them.
pub fn all_genres(songs: &[Song]) -> Vec<String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for s in songs.iter().filter(|s| !s.sources[0].audiobook) {
        for g in s.track().genre.split([';', ',', '/']).map(str::trim).filter(|g| !g.is_empty()) {
            out.entry(g.to_lowercase()).or_insert_with(|| g.to_owned());
        }
    }
    out.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Source, Track};
    use rand::SeedableRng;

    const NOW: i64 = 20_000 * DAY;

    /// Added as many days ago as the song's number.
    fn song(n: i64, title: &str, genre: &str, year: i32) -> Song {
        let track: Track = serde_json::from_value(serde_json::json!({"id": title, "library": 1, "title": title, "artist": "", "album": "", "albumArtist": "",
            "trackNo": 1, "discNo": 1, "year": year, "genre": genre, "durationMs": 1000, "codec": "flac", "sampleRate": 44100, "bitDepth": 16,
            "channels": 2, "bitrate": 0, "lossless": true, "gain": null, "albumGain": null, "art": "", "added": NOW - n * DAY, "size": 0, "ext": "flac"})).unwrap();
        Song { key: title.into(), sources: vec![Source { server: "a".into(), audiobook: false, track }] }
    }

    fn get(rules: Rules) -> Vec<String> {
        let mut book = song(1, "Book", "Jazz", 1990);
        book.sources[0].audiobook = true;
        let songs = [song(1, "Dawn", "Jazz; Soul", 1959), song(10, "amber", "jazz", 1999), song(100, "Cold", "Metal", 0), song(200, "Blue", "Rock/Jazz", 2020), book];
        let heard = HashMap::from([
            // Skipped yesterday, and played for the last time long ago.
            ("amber".to_owned(), Heard { plays: 5, recent: 0, last: NOW - DAY, played: NOW - 100 * DAY }),
            ("Blue".to_owned(), Heard { plays: 2, recent: 2, last: NOW - DAY, played: NOW - DAY }),
        ]);
        let liked = HashMap::from([("amber".to_owned(), 1), ("Blue".to_owned(), 2), ("Cold".to_owned(), 3)]);
        fill(&songs, &rules, &heard, &liked, NOW, &mut StdRng::seed_from_u64(1))
    }

    #[test]
    fn a_song_must_match_every_rule() {
        let jazz = Rules { genres: vec!["Jazz".into()], ..Default::default() };
        assert_eq!(get(Rules::default()), ["Dawn", "amber", "Cold", "Blue"], "all music, and no audiobooks");
        assert_eq!(get(jazz.clone()), ["Dawn", "amber", "Blue"]);
        assert_eq!(get(Rules { genres: vec!["metal".into(), "soul".into()], ..Default::default() }), ["Dawn", "Cold"]);
        assert_eq!(get(Rules { liked: Some(true), ..jazz.clone() }), ["amber", "Blue"]);
        assert_eq!(get(Rules { liked: Some(false), ..Default::default() }), ["Dawn"]);
        let quarter = Some(Age { days: 90, longer: true });
        assert_eq!(get(Rules { liked: Some(true), played: quarter, ..jazz }), ["amber"], "skipping a song is not playing it");
        assert_eq!(get(Rules { played: quarter, ..Default::default() }), ["Dawn", "amber", "Cold"], "never counts as long ago");
        assert_eq!(get(Rules { played: Some(Age { days: 7, longer: false }), ..Default::default() }), ["Blue"]);
        assert_eq!(get(Rules { added: Some(Age { days: 30, longer: false }), ..Default::default() }), ["Dawn", "amber"]);
        assert_eq!(get(Rules { added: Some(Age { days: 30, longer: true }), ..Default::default() }), ["Cold", "Blue"]);
        assert_eq!(get(Rules { plays_from: Some(1), plays_to: Some(3), ..Default::default() }), ["Blue"]);
        assert_eq!(get(Rules { plays_to: Some(0), ..Default::default() }), ["Dawn", "Cold"]);
    }

    #[test]
    fn songs_without_a_year_match_no_range() {
        assert_eq!(get(Rules { year_to: Some(1999), ..Default::default() }), ["Dawn", "amber"]);
        assert_eq!(get(Rules { year_from: Some(1960), year_to: Some(1999), ..Default::default() }), ["amber"]);
        assert_eq!(get(Rules { year_from: Some(1960), ..Default::default() }), ["amber", "Blue"]);
    }

    #[test]
    fn the_order_decides_which_songs_stay() {
        let by = |sort, backward| get(Rules { sort, backward, limit: Some(2), ..Default::default() });
        assert_eq!(by(Sort::Added, false), ["Dawn", "amber"]);
        assert_eq!(by(Sort::Added, true), ["Blue", "Cold"]);
        assert_eq!(by(Sort::Title, false), ["amber", "Blue"]);
        assert_eq!(by(Sort::Year, false), ["Blue", "amber"]);
        assert_eq!(by(Sort::Plays, false), ["amber", "Blue"]);
        assert_eq!(by(Sort::Played, false), ["Blue", "amber"]);
        assert_eq!(by(Sort::Random, false).len(), 2);
    }

    #[test]
    fn rules_stay_readable() {
        let r = Rules { liked: Some(true), played: Some(Age { days: 90, longer: true }), sort: Sort::Random, ..Default::default() };
        let text = serde_json::to_string(&r).unwrap();
        assert_eq!(text, r#"{"liked":true,"played":{"days":90,"longer":true},"sort":"random","backward":false}"#);
        assert_eq!(serde_json::from_str::<Rules>(&text).unwrap(), r);
        assert!(serde_json::from_str::<Rules>(r#"{"bpm":120}"#).is_err(), "a rule from a newer app");
    }

    #[test]
    fn genres_are_listed_once() {
        assert_eq!(all_genres(&[song(1, "a", "Soul; jazz", 0), song(1, "b", "Jazz/Ambient", 0)]), ["Ambient", "jazz", "Soul"]);
    }
}
