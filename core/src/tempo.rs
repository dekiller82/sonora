//! Tempo and key of songs: which ones fit together, and in what order.

use crate::library::{Song, Track, norm};
use rand::RngExt;
use rand::rngs::StdRng;

/// Drum and bass is often tagged at half its tempo, such as 87 for 174. This gives the real one.
pub fn bpm(t: &Track) -> Option<f64> {
    t.bpm.map(|b| if (75.0..=100.0).contains(&b) && is_fast(&t.genre) { b * 2.0 } else { b })
}

fn is_fast(genre: &str) -> bool {
    genre.split([';', ',', '/']).any(|g| {
        let g = norm(g);
        let has = |w: &str| g.split(' ').any(|x| x == w);
        (has("drum") || has("drums")) && has("bass") || ["dnb", "drumandbass", "drumnbass", "jungle", "neurofunk", "darkstep"].iter().any(|w| has(w)) || ["d b", "d n b", "d and b", "liquid funk"].contains(&&*g)
    })
}

/// How far two tempos are apart, where 0.03 is three percent. With `half`, 87 and 174 are the same.
pub fn apart(a: f64, b: f64, half: bool) -> f64 {
    let far = |a: f64| (a / b - 1.0).abs();
    if half { far(a).min(far(a * 2.0)).min(far(a / 2.0)) } else { far(a) }
}

/// The number and letter of a Camelot key, such as `8A`.
fn parts(key: &str) -> Option<(i32, char)> {
    let letter = key.chars().last().filter(|c| matches!(c, 'A' | 'B'))?;
    key[..key.len() - 1].parse().ok().filter(|n| (1..=12).contains(n)).map(|n| (n, letter))
}

/// Whether a change between two keys sounds smooth: the same one, a neighbour on the wheel, or its major or minor.
pub fn fits(a: &str, b: &str) -> bool {
    let (Some((n, x)), Some((m, y))) = (parts(a), parts(b)) else { return false };
    let steps = (n - m).rem_euclid(12);
    if x == y { matches!(steps, 0 | 1 | 11) } else { steps == 0 }
}

fn genres(s: &Song) -> Vec<String> {
    s.track().genre.split([';', ',', '/']).map(norm).filter(|g| !g.is_empty()).collect()
}

/// Puts songs in an order where each one fits the one before it, and takes the best `n`.
/// Artists do not follow themselves when there is a choice.
pub fn chain<'a>(first: &'a Song, rest: Vec<&'a Song>, n: usize, rng: &mut StdRng) -> Vec<&'a Song> {
    struct Item<'a> {
        song: &'a Song,
        bpm: Option<f64>,
        key: &'a str,
        extra: f64,
    }
    let wanted = genres(first);
    let mut rest: Vec<Item> = rest
        .into_iter()
        .map(|s| {
            let g = genres(s);
            let other = !wanted.is_empty() && !g.is_empty() && !g.iter().any(|g| wanted.contains(g));
            Item { song: s, bpm: s.bpm(), key: s.musical_key(), extra: rng.random::<f64>() * 0.5 + if other { 1.0 } else { 0.0 } }
        })
        .collect();
    let mut now = Item { song: first, bpm: first.bpm(), key: first.musical_key(), extra: 0.0 };
    let mut out = vec![];
    while out.len() < n && !rest.is_empty() {
        let cost = |i: &Item| {
            let key = if now.key.is_empty() || i.key.is_empty() { 1.5 } else if fits(now.key, i.key) { 0.0 } else { 3.0 };
            let tempo = match (now.bpm, i.bpm) {
                (Some(a), Some(b)) => apart(a, b, true) * 30.0,
                _ => 1.0,
            };
            let artist = if now.song.track().artist == i.song.track().artist { 1.0 } else { 0.0 };
            key + tempo + artist + i.extra
        };
        let best = (0..rest.len()).min_by(|a, b| cost(&rest[*a]).total_cmp(&cost(&rest[*b]))).unwrap_or(0);
        now = rest.swap_remove(best);
        out.push(now.song);
    }
    out
}

/// A mix that starts with `seed`: songs at about its tempo, each in a key that fits the one before.
/// Empty when the song has neither tag.
pub fn mix(songs: &[Song], seed: &Song, n: usize, rng: &mut StdRng) -> Vec<String> {
    let (bpm, key) = (seed.bpm(), seed.musical_key());
    if bpm.is_none() && key.is_empty() {
        return vec![];
    }
    let near = songs
        .iter()
        .filter(|s| s.key != seed.key && !s.sources[0].audiobook)
        .filter(|s| match (bpm, s.bpm()) {
            (Some(a), b) => b.is_some_and(|b| apart(a, b, true) <= 0.06),
            (None, _) => !s.musical_key().is_empty(),
        })
        .collect();
    let rest = chain(seed, near, n.saturating_sub(1), rng);
    if rest.is_empty() { vec![] } else { std::iter::once(seed).chain(rest).map(|s| s.key.clone()).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Source;
    use rand::SeedableRng;

    fn song(title: &str, genre: &str, bpm: Option<f64>, key: &str) -> Song {
        let track: Track = serde_json::from_value(serde_json::json!({"id": title, "library": 1, "title": title, "artist": title, "album": "", "albumArtist": title,
            "trackNo": 1, "discNo": 1, "year": 0, "genre": genre, "durationMs": 1000, "codec": "flac", "sampleRate": 44100, "bitDepth": 16,
            "channels": 2, "bitrate": 0, "lossless": true, "gain": null, "albumGain": null, "art": "", "added": 0, "size": 0, "ext": "flac",
            "bpm": bpm, "musicalKey": key})).unwrap();
        Song { key: title.into(), sources: vec![Source { server: "a".into(), audiobook: false, track }] }
    }

    #[test]
    fn half_tempo_tags_of_drum_and_bass_are_doubled() {
        for genre in ["Drum & Bass", "drum'n'bass", "Drum and Bass", "DnB", "D&B", "Electronic; Drum & Bass", "Jungle", "Liquid Drum & Bass"] {
            assert_eq!(song("x", genre, Some(87.0), "").bpm(), Some(174.0), "{genre}");
            assert_eq!(song("x", genre, Some(174.0), "").bpm(), Some(174.0), "{genre}");
        }
        for genre in ["", "Hip-Hop", "Bass", "Drum Machine"] {
            assert_eq!(song("x", genre, Some(87.0), "").bpm(), Some(87.0), "{genre}");
        }
        assert_eq!(song("x", "DnB", None, "").bpm(), None);
    }

    #[test]
    fn neighbours_on_the_wheel_fit() {
        for (a, b, ok) in [("8A", "8A", true), ("8A", "9A", true), ("12A", "1A", true), ("1B", "12B", true), ("8A", "8B", true), ("8A", "9B", false), ("8A", "10A", false), ("", "8A", false), ("", "", false)] {
            assert_eq!(fits(a, b), ok, "{a} {b}");
        }
    }

    #[test]
    fn a_mix_keeps_the_tempo_and_moves_through_fitting_keys() {
        let mut songs: Vec<Song> = (1..=12).map(|n| song(&format!("k{n}"), "DnB", Some(if n % 2 == 0 { 87.0 } else { 174.0 }), &format!("{n}A"))).collect();
        songs.push(song("house", "House", Some(124.0), "8A"));
        songs.push(song("untagged", "DnB", None, ""));
        let m = mix(&songs, &songs[7], 9, &mut StdRng::seed_from_u64(1));
        assert_eq!((m.len(), &*m[0]), (9, "k8"));
        assert!(!m.iter().any(|k| k == "house" || k == "untagged"));
        let key = |k: &String| songs.iter().find(|s| s.key == *k).unwrap().musical_key().to_owned();
        assert!(m.windows(2).all(|w| fits(&key(&w[0]), &key(&w[1]))), "{m:?}");
        assert!(mix(&songs, &songs[13], 9, &mut StdRng::seed_from_u64(1)).is_empty());
        assert!(mix(&songs, &songs[12], 9, &mut StdRng::seed_from_u64(1)).is_empty());
    }
}
