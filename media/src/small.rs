//! Makes a small Opus copy of a song, for listening over a mobile connection.
//!
//! Every page of the copy holds one second and has a fixed size. So the size of the whole copy is known before anything
//! is encoded, and any part can be made on its own: playback starts at once, and seeking does not wait for what lies before.

use crate::Decoder;
use crate::convert::{CHANNELS, Converter, to_stereo};
use anyhow::{Context, Result, ensure};
use opusic_sys as opus;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const RATES: [u32; 3] = [96, 160, 256];
const RATE: u32 = 48_000;
/// 20 ms
const FRAME: usize = 960;
/// One second. That is a whole number of samples at every rate, so parts that are made apart fit together exactly.
const PACKETS: u64 = 50;

struct Encoder(*mut opus::OpusEncoder);

// SAFETY: the encoder is plain memory without ties to a thread, and only its owner uses it.
unsafe impl Send for Encoder {}

impl Encoder {
    fn new(kbps: u32) -> Result<Self> {
        let mut problem = 0;
        // SAFETY: plain values and a pointer to a local. The result is checked before use.
        let mut e = Self(unsafe { opus::opus_encoder_create(RATE as i32, CHANNELS as i32, opus::OPUS_APPLICATION_AUDIO, &mut problem) });
        ensure!(problem == 0 && !e.0.is_null(), "the Opus encoder did not start ({problem})");
        e.set(opus::OPUS_SET_BITRATE_REQUEST, kbps as i32 * 1000)?;
        e.set(opus::OPUS_SET_VBR_REQUEST, 0)?;
        Ok(e)
    }

    fn set(&mut self, what: i32, value: i32) -> Result<()> {
        // SAFETY: the encoder is valid, and the requests used here take one integer.
        ensure!(unsafe { opus::opus_encoder_ctl(self.0, what, value) } == 0, "Opus refused a setting ({what})");
        Ok(())
    }

    /// Samples that the encoder adds at the start.
    fn delay(&self) -> Result<u16> {
        let mut n = 0i32;
        // SAFETY: the encoder is valid, and this request writes one integer.
        ensure!(unsafe { opus::opus_encoder_ctl(self.0, opus::OPUS_GET_LOOKAHEAD_REQUEST, &mut n as *mut i32) } == 0, "no delay known");
        Ok(n as u16)
    }

    /// Adds a packet of exactly `size` bytes to `out`.
    fn encode(&mut self, frame: &[f32; FRAME * CHANNELS], size: usize, out: &mut Vec<u8>) -> Result<()> {
        let at = out.len();
        out.resize(at + size, 0);
        // SAFETY: the input holds FRAME samples per channel, and the output is as long as stated.
        let n = unsafe { opus::opus_encode_float(self.0, frame.as_ptr(), FRAME as i32, out[at..].as_mut_ptr(), size as i32) };
        ensure!(n == size as i32, "Opus could not encode ({n})");
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: made by opus_encoder_create and freed once.
            unsafe { opus::opus_encoder_destroy(self.0) }
        }
    }
}

/// The sound of a file: its rate, and how many samples per channel it has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Length {
    pub rate: u32,
    pub frames: u64,
}

impl Length {
    pub fn of(path: &Path) -> Result<Self> {
        let mut dec = open(path)?;
        let ext = path.extension().unwrap_or_default().to_ascii_lowercase();
        // These are often without a stated length, and then the reader only guesses.
        let guess = ext == "aac" || ext == "mp3" && !states_length(path)?;
        let frames = match dec.frames() {
            Some(n) if !guess => n,
            _ => dec.count()?,
        };
        Ok(Self { rate: dec.rate, frames })
    }
}

/// Whether the first frame of an MP3 file tells how long it is.
fn states_length(path: &Path) -> Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let mut tag = [0; 10];
    f.read_exact(&mut tag)?;
    let skip = if tag.starts_with(b"ID3") { 10 + tag[6..].iter().fold(0, |n, b| n << 7 | (*b & 127) as u64) } else { 0 };
    f.seek(SeekFrom::Start(skip))?;
    let mut start = vec![];
    f.take(4096).read_to_end(&mut start)?;
    Ok(start.windows(4).any(|w| [b"Xing", b"Info", b"VBRI"].contains(&w.try_into().expect("four bytes"))))
}

fn open(path: &Path) -> Result<Decoder> {
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    Decoder::open(Box::new(std::fs::File::open(path).context("open the song")?), &ext)
}

/// Where everything is in a copy.
#[derive(Clone, Debug)]
pub struct Plan {
    from: Length,
    kbps: u32,
    /// Samples at 48 kHz, with what the encoder adds at the start.
    total: u64,
    packets: u64,
    /// The two pages before the sound.
    pub head: Vec<u8>,
}

impl Plan {
    pub fn new(from: Length, kbps: u32) -> Result<Self> {
        ensure!(RATES.contains(&kbps), "this quality is not known");
        ensure!(from.frames > 0 && from.rate > 0, "the song is empty");
        let delay = Encoder::new(kbps)?.delay()?;
        let mut id = b"OpusHead\x01\x02".to_vec();
        id.extend(delay.to_le_bytes());
        id.extend(from.rate.to_le_bytes());
        id.extend([0, 0, 0]);
        let mut tags = b"OpusTags".to_vec();
        for s in [6u32.to_le_bytes().as_slice(), b"Sonora", &0u32.to_le_bytes()] {
            tags.extend(s);
        }
        let mut head = page(0, 2, 0, id.len(), &id);
        head.extend(page(1, 0, 0, tags.len(), &tags));
        let total = (from.frames as f64 * RATE as f64 / from.rate as f64).round() as u64 + delay as u64;
        Ok(Self { from, kbps, total, packets: total.div_ceil(FRAME as u64), head })
    }

    fn packet(&self) -> usize {
        self.kbps as usize * 1000 / 8 / PACKETS as usize
    }

    fn page_with(&self, packets: u64) -> u64 {
        27 + packets * (self.packet() / 255 + 1 + self.packet()) as u64
    }

    /// The size of every page with sound, except for the last one, which can be smaller.
    pub fn page(&self) -> u64 {
        self.page_with(PACKETS)
    }

    pub fn pages(&self) -> u64 {
        self.packets.div_ceil(PACKETS)
    }

    pub fn size(&self) -> u64 {
        let before = self.pages() - 1;
        self.head.len() as u64 + before * self.page() + self.page_with(self.packets - before * PACKETS)
    }
}

/// Makes the pages of a copy, one after the other.
pub struct Small {
    plan: Plan,
    dec: Decoder,
    conv: Option<Converter>,
    enc: Encoder,
    pcm: Vec<f32>,
    ended: bool,
    at: u64,
    first: u64,
}

impl Small {
    pub fn open(path: &Path, plan: Plan, first: u64) -> Result<Self> {
        let mut dec = open(path)?;
        ensure!(dec.rate == plan.from.rate, "the file changed");
        // The second before is encoded too but not sent, so that the encoder is where it would be without the jump.
        let at = first.saturating_sub(1);
        let ended = at > 0 && !dec.seek_within(at as f64)?;
        let conv = (dec.rate != RATE).then(|| Converter::new(dec.rate, RATE)).transpose()?;
        Ok(Self { enc: Encoder::new(plan.kbps)?, plan, dec, conv, pcm: vec![], ended, at, first })
    }

    /// The next second, or `None` after the end.
    pub fn next_page(&mut self) -> Result<Option<Vec<u8>>> {
        while self.at < self.plan.pages() {
            let packets = (self.plan.packets - self.at * PACKETS).min(PACKETS);
            let need = packets as usize * FRAME * CHANNELS;
            self.fill(need)?;
            let size = self.plan.packet();
            let mut body = Vec::with_capacity(packets as usize * size);
            for (i, frame) in self.pcm[..need].as_chunks::<{ FRAME * CHANNELS }>().0.iter().enumerate() {
                // The first packet of a page does not build on the one before, which another run may have made.
                self.enc.set(opus::OPUS_SET_PREDICTION_DISABLED_REQUEST, (i == 0) as i32)?;
                self.enc.encode(frame, size, &mut body)?;
            }
            self.pcm.drain(..need);
            let at = self.at;
            self.at += 1;
            if at >= self.first {
                let last = self.at == self.plan.pages();
                let end = if last { self.plan.total } else { self.at * PACKETS * FRAME as u64 };
                return Ok(Some(page(at as u32 + 2, if last { 4 } else { 0 }, end, size, &body)));
            }
        }
        Ok(None)
    }

    /// Decodes until there are `need` samples. After the end of the song comes silence.
    fn fill(&mut self, need: usize) -> Result<()> {
        let mut stereo = vec![];
        while !self.ended && self.pcm.len() < need {
            stereo.clear();
            let channels = self.dec.channels;
            match self.dec.next()? {
                Some(b) => to_stereo(b, channels, &mut stereo),
                None => self.ended = true,
            }
            match &mut self.conv {
                Some(c) => {
                    c.push(&stereo, &mut self.pcm)?;
                    if self.ended {
                        c.finish(&mut self.pcm)?;
                    }
                }
                None => self.pcm.extend_from_slice(&stereo),
            }
        }
        self.pcm.resize(self.pcm.len().max(need), 0.0);
        Ok(())
    }
}

/// An Ogg page of packets that all have `size` bytes. Kind 2 starts the file and 4 ends it.
fn page(number: u32, kind: u8, end: u64, size: usize, body: &[u8]) -> Vec<u8> {
    let mut lengths = vec![];
    for p in body.chunks(size) {
        lengths.extend(std::iter::repeat_n(255, p.len() / 255));
        lengths.push((p.len() % 255) as u8);
    }
    let mut out = b"OggS\0".to_vec();
    out.push(kind);
    out.extend(end.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend(number.to_le_bytes());
    out.extend([0; 4]);
    out.push(lengths.len() as u8);
    out.extend(&lengths);
    out.extend(body);
    let sum = checksum(&out);
    out[22..26].copy_from_slice(&sum.to_le_bytes());
    out
}

fn checksum(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0; 256];
        let mut i = 0;
        while i < 256 {
            let (mut c, mut bit) = ((i as u32) << 24, 0);
            while bit < 8 {
                c = c << 1 ^ if c >> 31 == 1 { 0x04c1_1db7 } else { 0 };
                bit += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    data.iter().fold(0, |c, b| c << 8 ^ TABLE[(c >> 24) as usize ^ *b as usize])
}

/// What an app needs to know to play a copy from any point: the total size, the pages before the sound, and the size of a page.
#[derive(Clone)]
pub struct Shape {
    pub size: u64,
    pub head: Vec<u8>,
    pub page: u64,
}

impl Shape {
    /// The byte from which the sound at `seconds` can be decoded.
    fn offset(&self, seconds: f64) -> u64 {
        let pages = (self.size - self.head.len() as u64).div_ceil(self.page);
        // Opus needs a little sound before the point. The last page alone does not tell where it starts.
        let page = ((seconds - 0.12).max(0.0) as u64).min(pages.saturating_sub(2));
        self.head.len() as u64 + page * self.page
    }
}

/// Opens a copy. `read` gives its bytes from a point to the end. Seeking calls it again, instead of looking around in the file.
pub fn play<R: Read + Send + Sync + 'static>(shape: Shape, read: impl Fn(u64) -> R + Send + Sync + 'static) -> Result<Decoder> {
    ensure!(shape.page > 0 && shape.size > shape.head.len() as u64, "the server sent a damaged copy");
    Decoder::jumping(Box::new(move |seconds| Box::new(OneWay(std::io::Cursor::new(shape.head.clone()).chain(read(shape.offset(seconds)))))))
}

struct OneWay<R>(R);

impl<R: Read> Read for OneWay<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(out)
    }
}

impl<R> Seek for OneWay<R> {
    fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl<R: Read + Send + Sync> crate::source::MediaSource for OneWay<R> {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn audio(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio").join(name)
    }

    /// Twelve seconds with a drum twice a second and moving tones, which show every fault at a join.
    fn song(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("sonora-small-{name}-{}.wav", std::process::id()));
        let (rate, frames) = (44_100u32, 12 * 44_100 + 777u32);
        let mut out = b"RIFF".to_vec();
        out.extend((36 + frames * 4).to_le_bytes());
        out.extend(b"WAVEfmt ");
        for n in [16, 2 << 16 | 1, rate, rate * 4, 16 << 16 | 4] {
            out.extend(n.to_le_bytes());
        }
        out.extend(b"data");
        out.extend((frames * 4).to_le_bytes());
        for i in 0..frames {
            let t = i as f64 / rate as f64;
            let drum = (-(t % 0.5) * 30.0).exp() * (t % 0.5 * 700.0).sin();
            let tone = |hz: f64| (t * hz * std::f64::consts::TAU + 3.0 * (t * 2.0).sin()).sin() * 0.15;
            for v in [drum * 0.5 + tone(220.0) + tone(1300.0), drum * 0.5 + tone(330.0) + tone(2100.0)] {
                out.extend(((v * 30_000.0) as i16).to_le_bytes());
            }
        }
        std::fs::write(&path, out).unwrap();
        path
    }

    fn all(d: &mut Decoder) -> Vec<f32> {
        let mut out = vec![];
        while let Some(b) = d.next().unwrap() {
            out.extend_from_slice(b);
        }
        out
    }

    /// What the copy should sound like.
    fn wanted(path: &Path) -> Vec<f32> {
        let mut d = open(path).unwrap();
        let (mut conv, mut out) = (Converter::new(d.rate, RATE).unwrap(), vec![]);
        conv.push(&all(&mut d), &mut out).unwrap();
        conv.finish(&mut out).unwrap();
        out
    }

    fn error(a: &[f32], b: &[f32]) -> f64 {
        let power = |x: &mut dyn Iterator<Item = f32>| x.map(|v| (v * v) as f64).sum::<f64>();
        power(&mut a.iter().zip(b).map(|(a, b)| a - b)) / power(&mut b.iter().copied())
    }

    /// Makes every page on its own, as if the connection broke after each.
    fn apart(path: &Path, plan: &Plan) -> Vec<u8> {
        let mut out = plan.head.clone();
        for p in 0..plan.pages() {
            out.extend(Small::open(path, plan.clone(), p).unwrap().next_page().unwrap().unwrap());
        }
        out
    }

    #[test]
    fn a_small_copy_sounds_the_same_and_is_as_long() {
        for (name, path) in [("mp3", audio("a.mp3")), ("wav", song("same"))] {
            for kbps in RATES {
                let plan = Plan::new(Length::of(&path).unwrap(), kbps).unwrap();
                let mut whole = plan.head.clone();
                let mut s = Small::open(&path, plan.clone(), 0).unwrap();
                while let Some(p) = s.next_page().unwrap() {
                    whole.extend(p);
                }
                let want = wanted(&path);
                for file in [whole, apart(&path, &plan)] {
                    assert_eq!(file.len() as u64, plan.size());
                    // Any player can use it as a normal file.
                    let mut d = Decoder::open(Box::new(Cursor::new(file)), "opus").unwrap();
                    assert_eq!(d.rate, RATE);
                    let small = all(&mut d);
                    assert_eq!(small.len(), want.len(), "{name}");
                    let e = error(&small, &want);
                    assert!(e < 0.002, "{name} {kbps}: {e}");
                    // No click where one second meets the next.
                    for s in 1..small.len() / 2 / RATE as usize {
                        let near = (s * RATE as usize * 2 - 960)..(s * RATE as usize * 2 + 960);
                        let e = error(&small[near.clone()], &want[near]);
                        assert!(e < 0.01, "{name} {kbps} at {s} s: {e}");
                    }
                }
            }
        }
        std::fs::remove_file(song("same")).unwrap();
    }

    #[test]
    fn jumps_go_to_the_exact_sample() {
        let path = song("jumps");
        let plan = Plan::new(Length::of(&path).unwrap(), 160).unwrap();
        let shape = Shape { size: plan.size(), head: plan.head.clone(), page: plan.page() };
        let file = apart(&path, &plan);
        let mut d = play(shape, move |from| Cursor::new(file[from as usize..].to_vec())).unwrap();
        let want = wanted(&path);
        let seconds = want.len() as f64 / 2.0 / RATE as f64;
        assert_eq!(all(&mut d).len(), want.len());
        for t in [0.0, 0.05, 0.5, 1.0, 1.1, seconds / 2.0, seconds - 1.0, seconds - 0.05, 0.3, 7.25, 8.0] {
            d.seek(t).unwrap();
            let (got, want) = (all(&mut d), &want[(t * RATE as f64).round() as usize * 2..]);
            assert_eq!(got.len(), want.len(), "from {t}");
            assert!(error(&got[..got.len().min(9600)], want) < 0.02, "from {t}: {}", error(&got, want));
        }
        d.seek(seconds + 5.0).unwrap();
        assert!(d.next().unwrap().is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn songs_without_a_stated_length_are_counted() {
        let path = audio("a.mp3");
        assert!(states_length(&path).unwrap());
        let (stated, counted) = (Length::of(&path).unwrap().frames, open(&path).unwrap().count().unwrap());
        assert_eq!(stated, counted);
    }

    /// `SONORA_SONG=/a/long/mix.mp3 cargo test --release -p sonora-media how_fast -- --ignored --nocapture`
    #[test]
    #[ignore = "measures a file of your choice"]
    fn how_fast() {
        let path = std::path::PathBuf::from(std::env::var("SONORA_SONG").unwrap());
        let time = |what: &str, f: &mut dyn FnMut()| {
            let t = std::time::Instant::now();
            f();
            println!("{what}: {:?}", t.elapsed());
        };
        let mut length = None;
        time("length", &mut || length = Some(Length::of(&path).unwrap()));
        let plan = Plan::new(length.unwrap(), 160).unwrap();
        println!("{length:?}, {} pages, {} bytes", plan.pages(), plan.size());
        for p in [0, plan.pages() / 2, plan.pages() - 2] {
            time(&format!("first second from {p} s"), &mut || drop(Small::open(&path, plan.clone(), p).unwrap().next_page().unwrap().unwrap()));
        }
        let mut s = Small::open(&path, plan.clone(), 0).unwrap();
        time("a minute", &mut || (0..60).for_each(|_| drop(s.next_page().unwrap())));
    }
}
