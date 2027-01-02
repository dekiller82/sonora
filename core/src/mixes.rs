//! Playlists made from what someone listens to. Everything is worked out on the device.

use crate::library::Song;
use crate::tempo;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use std::collections::{BTreeMap, HashMap, HashSet};

/// What one listener did with a song.
#[derive(Clone, Copy, Debug, Default)]
pub struct Heard {
    pub plays: i64,
    /// Plays in the last 30 days.
    pub recent: i64,
    /// The last time it started, in milliseconds since 1970.
    pub last: i64,
    /// The last time it was heard for at least 30 seconds, as `plays` counts, or 0.
    pub played: i64,
}

#[derive(Clone, Debug)]
pub struct Mix {
    pub id: String,
    pub title: String,
    pub about: String,
    pub songs: Vec<String>,
}

const DAY: i64 = 86_400_000;
const LENGTH: usize = 50;
/// A mix with fewer songs is not worth showing.
const ENOUGH: usize = 5;

pub(crate) fn genres(s: &Song) -> impl Iterator<Item = String> + '_ {
    s.track().genre.split([';', ',', '/']).map(|g| g.trim().to_lowercase()).filter(|g| !g.is_empty())
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// The same text and day always give the same mix, on every device.
fn dice(name: &str, day: i64) -> StdRng {
    let seed = name.bytes().fold(day as u64 ^ 0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    StdRng::seed_from_u64(seed)
}

/// Draws songs, the heavier ones more often, and keeps songs of one artist apart.
fn draw(from: Vec<(&Song, f64)>, n: usize, rng: &mut StdRng) -> Vec<String> {
    let mut picked: Vec<(f64, &Song)> = from.into_iter().filter(|x| x.1 > 0.0).map(|(s, w)| (rng.random::<f64>().max(1e-12).powf(1.0 / w), s)).collect();
    picked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
    picked.truncate(n);
    let mut out: Vec<&Song> = vec![];
    let mut rest: Vec<&Song> = picked.into_iter().map(|p| p.1).collect();
    while !rest.is_empty() {
        let last = out.last().map(|s| s.track().album_artist.clone());
        let i = rest.iter().position(|s| Some(&s.track().album_artist) != last.as_ref()).unwrap_or(0);
        out.push(rest.remove(i));
    }
    out.into_iter().map(|s| s.key.clone()).collect()
}

pub fn mixes(songs: &[Song], heard: &HashMap<String, Heard>, liked: &HashSet<String>, now: i64) -> Vec<Mix> {
    let songs: Vec<&Song> = songs.iter().filter(|s| !s.sources[0].audiobook).collect();
    let get = |s: &Song| heard.get(&s.key).copied().unwrap_or_default();
    let love = |s: &Song| {
        let h = get(s);
        (1.0 + h.plays as f64).ln() + h.recent as f64 * 0.5 + if liked.contains(&s.key) { 1.5 } else { 0.0 }
    };
    let day = now.div_euclid(DAY);
    let mut out = vec![];
    let mut add = |id: &str, title: String, about: String, songs: Vec<String>| {
        if songs.len() >= ENOUGH {
            out.push(Mix { id: id.into(), title, about, songs });
        }
    };
    let top = |keep: &dyn Fn(&Heard) -> bool, rank: &dyn Fn(&Heard) -> i64| {
        let mut v: Vec<_> = songs.iter().filter(|s| keep(&get(s))).collect();
        v.sort_by_key(|s| (std::cmp::Reverse(rank(&get(s))), &s.key));
        v.into_iter().take(30).map(|s| s.key.clone()).collect::<Vec<_>>()
    };
    add("repeat", "On repeat".into(), "Songs you play a lot right now".into(), top(&|h| h.recent >= 2, &|h| h.recent));

    let mut by_genre: BTreeMap<String, Vec<&Song>> = BTreeMap::new();
    for s in &songs {
        for g in genres(s) {
            by_genre.entry(g).or_default().push(s);
        }
    }
    let taste: HashMap<&String, f64> = by_genre.iter().map(|(g, v)| (g, v.iter().map(|s| love(s)).sum())).collect();
    let mut best: Vec<_> = by_genre.iter().filter(|(_, v)| v.len() >= ENOUGH).collect();
    // Before there is any history, the largest genres come first.
    best.sort_by(|a, b| taste[b.0].total_cmp(&taste[a.0]).then(b.1.len().cmp(&a.1.len())).then(a.0.cmp(b.0)));
    for (i, (g, v)) in best.into_iter().take(6).enumerate() {
        let picked = draw(v.iter().map(|s| (*s, 1.0 + love(s))).collect(), LENGTH, &mut dice(g, day));
        add(&format!("daily-{}", i + 1), format!("Daily mix {}", i + 1), format!("{}, new every day", capital(g)), picked);
    }

    // Around the tempos that are heard most.
    let mut tagged: Vec<(f64, &Song)> = songs.iter().filter_map(|s| Some((s.bpm()?, *s))).collect();
    for i in 1..=2 {
        let near = |c: f64| tagged.iter().filter(move |x| tempo::apart(x.0, c, false) <= 0.03);
        let steps: HashSet<i32> = tagged.iter().map(|x| x.0.round() as i32).collect();
        let weigh = |c: i32| near(c as f64).map(|x| 0.2 + love(x.1)).sum::<f64>();
        let Some((_, c)) = steps.into_iter().map(|c| (weigh(c), c)).max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1))) else { break };
        let group: Vec<&Song> = near(c as f64).map(|x| x.1).collect();
        if group.len() < 15 {
            break;
        }
        let middle = near(c as f64).map(|x| x.0).sum::<f64>() / group.len() as f64;
        let mut rng = dice(&format!("tempo {c}"), day);
        let picked: HashSet<String> = draw(group.iter().map(|s| (*s, 1.0 + love(s))).collect(), LENGTH, &mut rng).into_iter().collect();
        let mut picked: Vec<&Song> = group.into_iter().filter(|s| picked.contains(&s.key)).collect();
        let first = picked.swap_remove(rng.random_range(0..picked.len()));
        let rest = tempo::chain(first, picked, LENGTH, &mut rng);
        add(&format!("tempo-{i}"), format!("{} BPM mix", middle.round()), "One tempo and keys that fit, new every day".into(), std::iter::once(first).chain(rest).map(|s| s.key.clone()).collect());
        tagged.retain(|x| tempo::apart(x.0, c as f64, false) > 0.06);
    }

    let taste_of = |s: &Song| genres(s).filter_map(|g| taste.get(&g)).fold(0.0, |m: f64, t| m.max(*t));
    let unheard = songs.iter().filter(|s| get(s).last == 0).map(|s| (*s, 1.0 + taste_of(s))).collect();
    add("unheard", "Not played yet".into(), "From your own library, new every week".into(), draw(unheard, 30, &mut dice("unheard", day / 7)));
    add("again", "Back again".into(), "Songs you loved and have not played for a while".into(), top(&|h| h.plays >= 2 && h.last < now - 45 * DAY, &|h| h.plays));

    let mut decades: BTreeMap<i32, Vec<&Song>> = BTreeMap::new();
    for s in songs.iter().filter(|s| s.track().year >= 1900) {
        decades.entry(s.track().year / 10 * 10).or_default().push(s);
    }
    let mut decades: Vec<_> = decades.into_iter().filter(|(_, v)| v.len() >= 15).collect();
    decades.sort_by(|a, b| b.1.iter().map(|s| love(s)).sum::<f64>().total_cmp(&a.1.iter().map(|s| love(s)).sum()).then(b.1.len().cmp(&a.1.len())));
    for (d, v) in decades.into_iter().take(3) {
        let name = if d < 2000 { format!("{}s", d % 100) } else { format!("{d}s") };
        let picked = draw(v.iter().map(|s| (*s, 1.0 + love(s))).collect(), LENGTH, &mut dice(&name, day));
        add(&format!("decade-{d}"), format!("{name} mix"), "New every day".into(), picked);
    }
    out
}

/// Songs that go well with `seeds`, without the seeds themselves.
pub fn similar(songs: &[Song], seeds: &[&Song], heard: &HashMap<String, Heard>, n: usize, rng: &mut StdRng) -> Vec<String> {
    let skip: HashSet<&str> = seeds.iter().map(|s| s.key.as_str()).collect();
    let artists: HashSet<&str> = seeds.iter().map(|s| s.track().album_artist.as_str()).collect();
    let wanted: HashSet<String> = seeds.iter().flat_map(|s| genres(s)).collect();
    let years: Vec<i32> = seeds.iter().map(|s| s.track().year).filter(|y| *y > 0).collect();
    let year = years.iter().sum::<i32>() / years.len().max(1) as i32;
    let from = songs
        .iter()
        .filter(|s| !s.sources[0].audiobook && !skip.contains(s.key.as_str()))
        .map(|s| {
            let t = s.track();
            let mut w = 0.02; // anything can appear when nothing fits
            if artists.contains(t.album_artist.as_str()) {
                w += 3.0;
            }
            if genres(s).any(|g| wanted.contains(&g)) {
                w += 2.0;
            }
            if year > 0 && t.year > 0 {
                w *= 1.0 + 1.0 / (1.0 + (t.year - year).abs() as f64 / 5.0);
            }
            (s, w * (1.0 + 0.2 * (1.0 + heard.get(&s.key).map_or(0, |h| h.plays) as f64).ln()))
        })
        .collect();
    draw(from, n, rng)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Source, Track};

    fn song(key: &str) -> Song {
        let track: Track = serde_json::from_value(serde_json::json!({"id": key, "library": 1, "title": key, "artist": "", "album": "", "albumArtist": "",
            "trackNo": 1, "discNo": 1, "year": 0, "genre": "", "durationMs": 1000, "codec": "flac", "sampleRate": 44100, "bitDepth": 16,
            "channels": 2, "bitrate": 0, "lossless": true, "gain": null, "albumGain": null, "art": "", "added": 0, "size": 0, "ext": "flac"})).unwrap();
        Song { key: key.into(), sources: vec![Source { server: "a".into(), audiobook: false, track }] }
    }

    #[test]
    fn mixes_follow_taste_and_stay_the_same_all_day() {
        let songs: Vec<Song> = (0..60)
            .map(|i| {
                let mut s = song(&format!("s{i:02}"));
                let t = &mut s.sources[0].track;
                t.genre = if i < 30 { "Jazz; Soul".into() } else { "Metal".into() };
                t.album_artist = format!("artist {}", i % 4);
                t.year = 1995;
                s
            })
            .collect();
        let now = 20_000 * DAY + 1000;
        let heard = |i: usize| (songs[i].key.clone(), Heard { plays: 9, recent: 3, last: now - DAY, ..Default::default() });
        let heard: HashMap<_, _> = (40..50).map(heard).collect();
        let all = mixes(&songs, &heard, &HashSet::new(), now);
        let titles: Vec<_> = all.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(titles, ["On repeat", "Daily mix 1", "Daily mix 2", "Daily mix 3", "Not played yet", "90s mix"]);
        assert_eq!(all[1].about, "Metal, new every day");
        assert_eq!(all[0].songs.len(), 10);
        assert!(all[4].songs.iter().all(|k| !heard.contains_key(k)));
        let again = mixes(&songs, &heard, &HashSet::new(), now + 3_600_000);
        assert_eq!(all[1].songs, again[1].songs);
        assert_ne!(all[1].songs, mixes(&songs, &heard, &HashSet::new(), now + DAY)[1].songs);

        // Most songs of one tempo make a mix of their own, and a few others do not.
        let mut tagged = songs.clone();
        for (i, s) in tagged.iter_mut().enumerate() {
            s.sources[0].track.bpm = Some(if i < 25 { 172.0 + (i % 4) as f64 } else { 60.0 + i as f64 });
            s.sources[0].track.musical_key = format!("{}A", i % 12 + 1);
        }
        let m = mixes(&tagged, &HashMap::new(), &HashSet::new(), now);
        let fast: Vec<_> = m.iter().filter(|m| m.id.starts_with("tempo")).collect();
        assert_eq!(fast[0].title, "173 BPM mix");
        assert_eq!(fast[0].songs.len(), 25);
        assert_eq!(m.iter().map(|m| &m.songs).collect::<Vec<_>>(), mixes(&tagged, &HashMap::new(), &HashSet::new(), now).iter().map(|m| &m.songs).collect::<Vec<_>>());

        let near = similar(&songs, &[&songs[0]], &heard, 20, &mut dice("x", 1));
        assert!(!near.contains(&songs[0].key) && near.len() == 20);
        let jazz = near.iter().filter(|k| songs.iter().position(|s| s.key == **k).unwrap() < 30).count();
        assert!(jazz > 12, "{jazz} of 20 fit");
    }
}
