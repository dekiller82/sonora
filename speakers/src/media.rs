//! What to play, and in which form a speaker can take it.

use bytes::Bytes;
use sonora_media::source::MediaSource;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

/// Opens the original file. It is called for each request a speaker makes, on a thread that may wait.
pub type OpenMedia = Arc<dyn Fn() -> anyhow::Result<Box<dyn MediaSource>> + Send + Sync>;

#[derive(Clone)]
pub struct Media {
    /// Chosen by the caller, to recognise the song in events.
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<Cover>,
    pub audio: Audio,
    pub open: OpenMedia,
    /// A link to the original file that works from any device in the home, if there is one. Cast devices
    /// then fetch it without going through this device.
    pub direct: Option<String>,
}

impl Media {
    pub fn file(id: u64, title: &str, audio: Audio, path: PathBuf) -> Self {
        let open: OpenMedia = Arc::new(move || Ok(Box::new(std::fs::File::open(&path)?)));
        Self { id, title: title.into(), artist: String::new(), album: String::new(), cover: None, audio, open, direct: None }
    }
}

impl fmt::Debug for Media {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Media({}, {:?}, {:?})", self.id, self.title, self.audio)
    }
}

/// A JPEG or PNG picture.
#[derive(Clone)]
pub struct Cover {
    pub mime: String,
    pub bytes: Bytes,
}

/// The format of a file, as the Sonora server describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audio {
    /// `flac`, `alac`, `pcm`, `mp3`, `aac`, `opus` or `vorbis`.
    pub codec: String,
    /// The file name extension, without a dot.
    pub ext: String,
    pub rate: u32,
    /// Zero for lossy files.
    pub bits: u32,
    pub channels: u32,
    pub duration_ms: i64,
    pub lossless: bool,
}

/// One format that a speaker plays, up to a rate and depth.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// As in [`Audio::codec`], and `l16` for bare samples and `airplay` for its fixed stream.
    pub codec: &'static str,
    pub max_rate: u32,
    pub max_bits: u32,
    /// The name this speaker uses for the format.
    pub mime: String,
}

pub(crate) fn limit(codec: &'static str, max_rate: u32, max_bits: u32) -> Limit {
    let mime = match codec {
        "flac" => "audio/flac",
        "mp3" => "audio/mpeg",
        "aac" | "alac" => "audio/mp4",
        "opus" | "vorbis" => "audio/ogg",
        "l16" => "audio/L16",
        _ => "audio/wav",
    };
    Limit { codec, max_rate, max_bits, mime: mime.into() }
}

/// How a song is sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    /// The file goes to the speaker byte for byte.
    pub original: bool,
    /// Every sample arrives unchanged.
    pub lossless: bool,
    pub codec: String,
    pub rate: u32,
    pub bits: u32,
    pub(crate) mime: String,
}

fn right_container(a: &Audio) -> bool {
    let exts: &[&str] = match a.codec.as_str() {
        "flac" => &["flac"],
        "mp3" => &["mp3"],
        "aac" => &["m4a", "m4b", "mp4", "aac"],
        "alac" => &["m4a", "m4b", "mp4"],
        "opus" => &["opus", "ogg", "oga"],
        "vorbis" => &["ogg", "oga"],
        "pcm" => &["wav"],
        _ => &[],
    };
    exts.contains(&a.ext.to_ascii_lowercase().as_str())
}

/// The highest rate up to `max` that divides the original, which converts most cleanly.
fn fit(rate: u32, max: u32) -> u32 {
    if rate <= max {
        return rate;
    }
    (2..=16).filter(|n| rate.is_multiple_of(*n)).map(|n| rate / n).find(|r| *r <= max).filter(|r| *r >= 44_100).unwrap_or(max)
}

pub(crate) fn deliver(limits: &[Limit], a: &Audio) -> Delivery {
    if let Some(l) = limits.iter().find(|l| l.codec == a.codec)
        && right_container(a)
        && a.rate <= l.max_rate
        && a.bits <= l.max_bits
        && a.channels <= 2
    {
        let mime = if a.codec == "aac" && a.ext == "aac" { "audio/aac" } else { &l.mime };
        return Delivery { original: true, lossless: a.lossless, codec: a.codec.clone(), rate: a.rate, bits: a.bits, mime: mime.into() };
    }
    let l = ["flac", "pcm", "l16", "airplay"].iter().find_map(|c| limits.iter().find(|l| l.codec == *c)).cloned().unwrap_or_else(|| limit("pcm", 48_000, 16));
    // AirPlay runs at one fixed rate.
    let rate = if l.codec == "airplay" { l.max_rate } else { fit(a.rate, l.max_rate) };
    let bits = if a.lossless && a.bits <= 16 { 16 } else { l.max_bits.min(24) };
    let lossless = a.lossless && rate == a.rate && bits >= a.bits && a.channels <= 2;
    Delivery { original: false, lossless, codec: l.codec.into(), rate, bits, mime: l.mime }
}

/// What nearly every device understands, for when it turned down the first try.
pub(crate) fn plain(limits: &[Limit], a: &Audio) -> Delivery {
    let codecs = ["pcm", "l16", "flac"];
    let l = codecs.iter().find_map(|c| limits.iter().find(|l| l.codec == *c)).cloned().unwrap_or_else(|| limit("pcm", 48_000, 16));
    let l = Limit { max_rate: 48_000, max_bits: 16, ..l };
    deliver(&[l], &Audio { ext: "-".into(), ..a.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(codec: &str, ext: &str, rate: u32, bits: u32) -> Audio {
        Audio { codec: codec.into(), ext: ext.into(), rate, bits, channels: 2, duration_ms: 1000, lossless: bits > 0 }
    }

    #[test]
    fn sends_the_best_form_each_speaker_takes() {
        let cast = [limit("flac", 96_000, 24), limit("mp3", 48_000, 0)];
        let d = deliver(&cast, &audio("flac", "flac", 96_000, 24));
        assert!(d.original && d.lossless);
        let d = deliver(&cast, &audio("alac", "m4a", 44_100, 24));
        assert!(!d.original && d.lossless && d.codec == "flac" && d.bits == 24);
        let d = deliver(&cast, &audio("flac", "flac", 192_000, 24));
        assert!(!d.lossless && d.rate == 96_000);
        assert!(deliver(&cast, &audio("mp3", "mp3", 44_100, 0)).original);
        let sonos_s1 = [limit("flac", 48_000, 16)];
        let d = deliver(&sonos_s1, &audio("flac", "flac", 88_200, 24));
        assert!(!d.lossless && d.rate == 44_100 && d.bits == 16);
        let d = plain(&cast, &audio("flac", "flac", 96_000, 24));
        assert!(!d.original && d.rate == 48_000 && d.bits == 16);
        assert_eq!(fit(50_000, 48_000), 48_000);
    }
}
