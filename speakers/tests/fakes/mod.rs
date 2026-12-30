//! Pretend speakers. They speak the real protocols on this computer, fetch and decode what they are told
//! to play, and remember the samples.

pub mod airplay;
pub mod cast;
pub mod upnp;

use sonora_media::Decoder;
use sonora_speakers::{Audio, Event, Media, OpenMedia, State, Status};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;

pub const RATE: u32 = 44_100;

/// Samples that never repeat, so that a missing or doubled one is noticed.
pub fn noise(seed: u32, frames: usize) -> Vec<i32> {
    let mut x = seed * 7919 + 1;
    (0..frames * 2)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 18) as i32 - 8192 // loud enough to compare, never zero for long
        })
        .collect()
}

/// A WAV file as media. With 24 bits the samples keep their value, so they use only the lowest bits.
pub fn song(id: u64, samples: &[i32], rate: u32, bits: u32) -> Media {
    let bytes = samples.len() as u32 * bits / 8;
    let mut f = b"RIFF".to_vec();
    f.extend((bytes + 36).to_le_bytes());
    f.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    f.extend(rate.to_le_bytes());
    f.extend((rate * 2 * bits / 8).to_le_bytes());
    f.extend((2 * bits as u16 / 8).to_le_bytes());
    f.extend((bits as u16).to_le_bytes());
    f.extend(b"data");
    f.extend(bytes.to_le_bytes());
    samples.iter().for_each(|s| f.extend(&s.to_le_bytes()[..bits as usize / 8]));
    let open: OpenMedia = Arc::new(move || Ok(Box::new(Cursor::new(f.clone()))));
    let duration_ms = samples.len() as i64 / 2 * 1000 / rate as i64;
    let audio = Audio { codec: "pcm".into(), ext: "wav".into(), rate, bits, channels: 2, duration_ms, lossless: true };
    Media { open, artist: "Tom & <Jerry>".into(), audio, ..Media::file(id, &format!("Song {id}"), Audio::default(), "".into()) }
}

pub struct Fetched {
    pub mime: String,
    pub rate: u32,
    pub samples: Vec<f32>,
}

impl Fetched {
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.samples.len() as f64 / 2.0 / self.rate as f64)
    }
    pub fn as_bits(&self, bits: u32) -> Vec<i32> {
        self.samples.iter().map(|s| (s * (1u32 << (bits - 1)) as f32) as i32).collect()
    }
}

/// Downloads and decodes a song like a speaker does.
pub async fn fetch(url: &str) -> Option<Fetched> {
    let (host, path) = url.strip_prefix("http://")?.split_once('/')?;
    let mut tcp = tokio::net::TcpStream::connect(host).await.ok()?;
    tcp.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=0-\r\nConnection: close\r\n\r\n").as_bytes()).await.ok()?;
    let mut data = vec![];
    tcp.read_to_end(&mut data).await.ok()?;
    let end = data.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
    let field = |k: &str| head.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").trim().to_owned();
    let body = data.split_off(end + 4);
    if !head.starts_with("http/1.1 206") || field("content-length:") != body.len().to_string() {
        return None;
    }
    let ext = path.rsplit('.').next()?.to_owned();
    let mut dec = Decoder::open(Box::new(Cursor::new(body)), &ext).ok()?;
    let mut samples = vec![];
    while let Some(b) = dec.next().ok()? {
        samples.extend_from_slice(b);
    }
    Some(Fetched { mime: field("content-type:"), rate: dec.rate, samples })
}

/// A position that runs, pauses and jumps.
#[derive(Default)]
pub struct Clock {
    at: Duration,
    since: Option<Instant>,
}

impl Clock {
    pub fn now(&self) -> Duration {
        self.at + self.since.map_or(Duration::ZERO, |s| s.elapsed())
    }
    pub fn set(&mut self, at: Duration, running: bool) {
        *self = Self { at, since: running.then(Instant::now) };
    }
    pub fn running(&self) -> bool {
        self.since.is_some()
    }
}

/// What a speaker was told, for looking at afterwards.
pub type Log = Arc<Mutex<Vec<String>>>;

pub async fn expect(events: &mut UnboundedReceiver<Event>, wanted: Event) {
    let got = tokio::time::timeout(Duration::from_secs(12), events.recv()).await;
    assert_eq!(got.unwrap_or_else(|_| panic!("waited too long for {wanted:?}")), Some(wanted));
}

pub async fn until(state: &mut watch::Receiver<State>, status: Status) {
    let ok = tokio::time::timeout(Duration::from_secs(8), state.wait_for(|s| s.status == status)).await.is_ok();
    assert!(ok, "never became {status:?}, was {:?}", state.borrow().status);
}

pub fn near(state: &watch::Receiver<State>, ms: i64, slack: i64) {
    let at = state.borrow().position_ms();
    assert!((at - ms).abs() <= slack, "position is {at} ms, expected about {ms} ms");
}
