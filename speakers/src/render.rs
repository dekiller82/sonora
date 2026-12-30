//! Converted audio, made while it is sent.
//!
//! The size of every block is known beforehand: WAV is, and so is FLAC when its samples are stored
//! uncompressed. A converted song is therefore a normal file to the speaker, with a length and seeking,
//! although nothing is stored.

use crate::media::{Audio, OpenMedia};
use anyhow::Result;
use bytes::Bytes;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use sonora_media::Decoder;
use std::io;
use tokio::sync::mpsc;

const BLOCK: u64 = 4096;

/// Decodes a song to stereo at a chosen rate, starting anywhere.
pub struct Pcm {
    dec: Decoder,
    conv: Option<Converter>,
    ready: Vec<f32>,
    skip: usize,
    ended: bool,
}

impl Pcm {
    /// `from` counts frames at `rate`.
    pub fn open(open: &OpenMedia, ext: &str, rate: u32, from: u64) -> Result<Self> {
        let mut dec = Decoder::open(open()?, ext)?;
        let conv = if dec.rate == rate { None } else { Some(Converter::new(dec.rate, rate)?) };
        // The converter needs a little sound from before the starting point.
        let early = if conv.is_some() { from.min(rate as u64 / 10) } else { 0 };
        if from > 0 {
            dec.seek((from - early) as f64 / rate as f64)?;
        }
        Ok(Self { dec, conv, ready: Vec::new(), skip: early as usize * 2, ended: false })
    }

    /// Fills `out` with up to `frames` frames. An empty result means the end.
    pub fn read(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<()> {
        out.clear();
        while self.ready.len() < frames * 2 + self.skip && !self.ended {
            let (rate, channels) = (self.dec.rate, self.dec.channels);
            match self.dec.next()? {
                Some(block) => {
                    let stereo = to_stereo(block, channels);
                    match &mut self.conv {
                        Some(c) => c.push(&stereo, &mut self.ready)?,
                        None => self.ready.extend_from_slice(&stereo),
                    }
                }
                None => {
                    self.ended = true;
                    if let Some(c) = &mut self.conv {
                        c.finish(&mut self.ready)?;
                    }
                }
            }
            anyhow::ensure!(self.dec.rate == rate, "the sample rate changes inside the file");
        }
        self.ready.drain(..self.skip.min(self.ready.len()));
        self.skip = 0;
        out.extend(self.ready.drain(..(frames * 2).min(self.ready.len())));
        Ok(())
    }
}

fn to_stereo(block: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        2 => block.to_vec(),
        1 => block.iter().flat_map(|s| [*s, *s]).collect(),
        n => block
            .chunks_exact(n)
            .flat_map(|f| {
                let c = f[2] * 0.707;
                let (l, r) = if n >= 6 { (f[4] * 0.707, f[5] * 0.707) } else { (0.0, 0.0) };
                [(f[0] + c + l) * 0.414, (f[1] + c + r) * 0.414]
            })
            .collect(),
    }
}

struct Converter {
    fft: Fft<f32>,
    input: Vec<f32>,
    skip: usize,
    frames_in: u64,
    frames_out: u64,
    ratio: f64,
}

impl Converter {
    fn new(from: u32, to: u32) -> Result<Self> {
        let fft = Fft::new(from as usize, to as usize, 1024, 2, FixedSync::Input)?;
        let skip = fft.output_delay();
        Ok(Self { fft, input: vec![], skip, frames_in: 0, frames_out: 0, ratio: to as f64 / from as f64 })
    }

    fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.input.extend_from_slice(samples);
        self.frames_in += samples.len() as u64 / 2;
        let mut used = 0;
        while self.input.len() / 2 - used >= self.fft.input_frames_next() {
            let n = self.fft.input_frames_next();
            self.step(used, n, None, out)?;
            used += n;
        }
        self.input.drain(..used * 2);
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let total = (self.frames_in as f64 * self.ratio).round() as u64;
        while self.frames_out < total {
            let have = self.input.len() / 2;
            self.step(0, have, Some(have), out)?;
            self.input.clear();
        }
        out.truncate(out.len() - ((self.frames_out - total) as usize * 2).min(out.len()));
        Ok(())
    }

    fn step(&mut self, from: usize, frames: usize, partial: Option<usize>, out: &mut Vec<f32>) -> Result<()> {
        let input = InterleavedSlice::new(&self.input[from * 2..], 2, frames)?;
        let mut ix = Indexing::new();
        ix.partial_len = partial;
        let data = self.fft.process(&input, Some(&ix))?.take_data();
        let skip = self.skip.min(data.len() / 2);
        self.skip -= skip;
        self.frames_out += (data.len() / 2 - skip) as u64;
        out.extend_from_slice(&data[skip * 2..]);
        Ok(())
    }
}

/// Turns samples into whole numbers. A little noise replaces rounding errors when detail is lost.
pub struct Quantizer {
    scale: f32,
    dither: bool,
    seed: u32,
}

impl Quantizer {
    pub fn new(audio: &Audio, rate: u32, bits: u32) -> Self {
        let exact = audio.lossless && audio.bits <= bits && audio.rate == rate && audio.channels <= 2;
        Self { scale: (1u32 << (bits - 1)) as f32, dither: !exact && bits == 16, seed: 0x9E37_79B9 }
    }

    pub fn get(&mut self, s: f32) -> i32 {
        let mut v = s * self.scale;
        if self.dither {
            v += self.noise() - self.noise();
        }
        v.round().clamp(-self.scale, self.scale - 1.0) as i32
    }

    fn noise(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1 << 24) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Container {
    Flac,
    Wav,
    /// Samples alone, with the high byte first.
    L16,
}

/// A converted file, described completely by its format and length.
#[derive(Clone, Debug)]
pub struct Layout {
    pub container: Container,
    pub rate: u32,
    pub bits: u32,
    pub frames: u64,
    header: Vec<u8>,
}

impl Layout {
    pub fn new(codec: &str, rate: u32, bits: u32, frames: u64) -> Self {
        let container = match codec {
            "flac" => Container::Flac,
            "l16" => Container::L16,
            _ => Container::Wav,
        };
        let mut l = Self { container, rate, bits, frames, header: vec![] };
        l.header = match container {
            Container::Flac => l.flac_header(),
            Container::Wav => l.wav_header(),
            Container::L16 => vec![],
        };
        l
    }

    fn blocks(&self) -> u64 {
        self.frames.div_ceil(BLOCK)
    }

    /// Where a block starts, counted from the first one.
    fn start(&self, block: u64) -> u64 {
        let samples = (block * BLOCK).min(self.frames) * 2 * (self.bits / 8) as u64;
        if self.container != Container::Flac {
            return samples;
        }
        // Header, the block number in one to four bytes, a check byte, two channel headers, two check bytes.
        let numbers = [0x80, 0x800, 0x10000].iter().map(|n| block.saturating_sub(*n)).sum::<u64>() + block;
        let short_last = if block == self.blocks() && !self.frames.is_multiple_of(BLOCK) { 2 } else { 0 };
        samples + numbers + short_last + block * (4 + 1 + 2 + 2)
    }

    pub fn len(&self) -> u64 {
        self.header.len() as u64 + self.start(self.blocks())
    }

    fn wav_header(&self) -> Vec<u8> {
        let frame = 2 * self.bits / 8;
        let data = u32::try_from(self.frames * frame as u64).unwrap_or(u32::MAX - 36);
        let mut h = Vec::with_capacity(44);
        h.extend(b"RIFF");
        h.extend((data + 36).to_le_bytes());
        h.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        h.extend(self.rate.to_le_bytes());
        h.extend((self.rate * frame).to_le_bytes());
        h.extend((frame as u16).to_le_bytes());
        h.extend((self.bits as u16).to_le_bytes());
        h.extend(b"data");
        h.extend(data.to_le_bytes());
        h
    }

    fn flac_header(&self) -> Vec<u8> {
        let mut h = b"fLaC\0\0\0\x22".to_vec();
        h.extend((BLOCK as u16).to_be_bytes());
        h.extend((BLOCK as u16).to_be_bytes());
        h.extend([0; 6]); // smallest and largest frame: not stated
        let packed = (self.rate as u64) << 44 | 1 << 41 | (self.bits as u64 - 1) << 36 | self.frames;
        h.extend(packed.to_be_bytes());
        h.extend([0; 16]); // checksum of the audio: not stated
        // One seek point about every ten seconds.
        let step = (self.rate as u64 * 10 / BLOCK).max(1);
        let points: Vec<u64> = (0..self.blocks()).step_by(step as usize).collect();
        h.extend((0x8300_0000 | (points.len() as u32 * 18)).to_be_bytes());
        for b in points {
            h.extend((b * BLOCK).to_be_bytes());
            h.extend(self.start(b).to_be_bytes());
            h.extend(((self.frames - b * BLOCK).min(BLOCK) as u16).to_be_bytes());
        }
        h
    }

    fn encode(&self, block: u64, samples: &[i32]) -> Vec<u8> {
        let mut o = Vec::with_capacity(samples.len() * 3 + 32);
        match self.container {
            Container::Wav if self.bits == 24 => samples.iter().for_each(|s| o.extend(&s.to_le_bytes()[..3])),
            Container::Wav => samples.iter().for_each(|s| o.extend((*s as i16).to_le_bytes())),
            Container::L16 => samples.iter().for_each(|s| o.extend((*s as i16).to_be_bytes())),
            Container::Flac => {
                let frames = samples.len() / 2;
                let full = frames as u64 == BLOCK;
                let rate = match self.rate {
                    88_200 => 1,
                    176_400 => 2,
                    192_000 => 3,
                    32_000 => 8,
                    44_100 => 9,
                    48_000 => 10,
                    96_000 => 11,
                    _ => 0,
                };
                o.extend([0xFF, 0xF8, if full { 12 } else { 7 } << 4 | rate, if self.bits == 24 { 0x1C } else { 0x18 }]);
                match block as u32 {
                    n @ 0..0x80 => o.push(n as u8),
                    n @ 0x80..0x800 => o.extend([0xC0 | (n >> 6) as u8, 0x80 | (n & 63) as u8]),
                    n @ 0x800..0x10000 => o.extend([0xE0 | (n >> 12) as u8, 0x80 | (n >> 6 & 63) as u8, 0x80 | (n & 63) as u8]),
                    n => o.extend([0xF0 | (n >> 18) as u8, 0x80 | (n >> 12 & 63) as u8, 0x80 | (n >> 6 & 63) as u8, 0x80 | (n & 63) as u8]),
                }
                if !full {
                    o.extend((frames as u16 - 1).to_be_bytes());
                }
                o.push(crc(&o, 8, 0x07) as u8);
                for ch in 0..2 {
                    o.push(2); // stored as is
                    let it = samples[ch..].iter().step_by(2);
                    if self.bits == 24 {
                        it.for_each(|s| o.extend(&s.to_be_bytes()[1..]));
                    } else {
                        it.for_each(|s| o.extend((*s as i16).to_be_bytes()));
                    }
                }
                o.extend((crc16(&o)).to_be_bytes());
            }
        }
        o
    }

    /// Sends the bytes from `from` up to `to`. Ends early when the receiver goes away.
    pub fn write(&self, open: &OpenMedia, audio: &Audio, from: u64, to: u64, tx: &mpsc::Sender<io::Result<Bytes>>) -> Result<()> {
        let head = self.header.len() as u64;
        if from < head && tx.blocking_send(Ok(Bytes::copy_from_slice(&self.header[from as usize..head.min(to) as usize]))).is_err() {
            return Ok(());
        }
        let (from, to) = (from.saturating_sub(head), to.saturating_sub(head));
        if to <= from {
            return Ok(());
        }
        // The last block that starts at or before `from`.
        let (mut lo, mut hi) = (0, self.blocks());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if self.start(mid) <= from { lo = mid } else { hi = mid }
        }
        let mut pcm = Pcm::open(open, &audio.ext, self.rate, lo * BLOCK)?;
        let mut quantizer = Quantizer::new(audio, self.rate, self.bits);
        let mut buf = Vec::new();
        for b in lo..self.blocks() {
            let at = self.start(b);
            if at >= to {
                break;
            }
            let frames = (self.frames - b * BLOCK).min(BLOCK) as usize;
            pcm.read(frames, &mut buf)?;
            buf.resize(frames * 2, 0.0); // the file was a little shorter than it claimed
            let samples: Vec<i32> = buf.iter().map(|s| quantizer.get(*s)).collect();
            let bytes = Bytes::from(self.encode(b, &samples));
            let cut = from.saturating_sub(at) as usize..((to - at) as usize).min(bytes.len());
            if tx.blocking_send(Ok(bytes.slice(cut))).is_err() {
                return Ok(());
            }
        }
        Ok(())
    }
}

fn crc(data: &[u8], width: u32, poly: u16) -> u16 {
    let top = 1 << (width - 1);
    data.iter().fold(0, |mut c: u16, b| {
        c ^= (*b as u16) << (width - 8);
        for _ in 0..8 {
            c = if c & top != 0 { c << 1 ^ poly } else { c << 1 };
        }
        if width == 8 { c & 0xFF } else { c }
    })
}

fn crc16(data: &[u8]) -> u16 {
    static TABLE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| (0..=255u8).map(|b| crc(&[b], 16, 0x8005)).collect());
    data.iter().fold(0, |c, b| c << 8 ^ t[(c >> 8) as usize ^ *b as usize])
}

/// The length a converted song will have.
pub fn frames(open: &OpenMedia, audio: &Audio, rate: u32) -> Result<u64> {
    let exact = if audio.lossless { Decoder::open(open()?, &audio.ext)?.frames().map(|n| (n, audio.rate)) } else { None };
    Ok(match exact {
        Some((n, from)) => (n as f64 * rate as f64 / from as f64).round() as u64,
        None => audio.duration_ms.max(0) as u64 * rate as u64 / 1000,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Arc;

    /// A 24-bit file with samples that never repeat, and those samples.
    fn noise(rate: u32, frames: u64) -> (OpenMedia, Audio, Vec<i32>) {
        let mut q = Quantizer::new(&Audio::default(), rate, 24);
        let samples: Vec<i32> = (0..frames * 2).map(|_| ((q.noise() - 0.5) * 16_000_000.0) as i32).collect();
        let l = Layout::new("pcm", rate, 24, frames);
        let bytes = Arc::new([l.header.clone(), l.encode(0, &samples)].concat());
        let open: OpenMedia = Arc::new(move || Ok(Box::new(Cursor::new(bytes.to_vec()))));
        let audio = Audio { codec: "pcm".into(), ext: "wav".into(), rate, bits: 24, channels: 2, duration_ms: 0, lossless: true };
        (open, audio, samples)
    }

    fn collect(l: &Layout, open: &OpenMedia, audio: &Audio, from: u64, to: u64) -> Vec<u8> {
        let (tx, mut rx) = mpsc::channel(4);
        std::thread::scope(|s| {
            s.spawn(move || l.write(open, audio, from, to, &tx).unwrap());
            let mut out = vec![];
            while let Some(b) = rx.blocking_recv() {
                out.extend(b.unwrap());
            }
            out
        })
    }

    #[test]
    fn converted_files_are_exact_and_can_be_read_from_anywhere() {
        // Long enough for block numbers of one and two bytes.
        let (open, audio, samples) = noise(44_100, 600_001);
        for codec in ["flac", "pcm"] {
            let n = frames(&open, &audio, 44_100).unwrap();
            assert_eq!(n, 600_001);
            let l = Layout::new(codec, 44_100, 24, n);
            let whole = collect(&l, &open, &audio, 0, l.len());
            assert_eq!(whole.len() as u64, l.len());
            for (from, to) in [(0, 10), (5, 70_000), (400_000, 400_001), (2_500_000, l.len()), (l.len() - 1, l.len())] {
                assert!(collect(&l, &open, &audio, from, to) == whole[from as usize..to as usize], "{codec} {from}-{to}");
            }
            let ext = if codec == "flac" { "flac" } else { "wav" };
            let mut dec = Decoder::open(Box::new(Cursor::new(whole)), ext).unwrap();
            assert_eq!(dec.frames(), Some(n));
            let mut got = vec![];
            while let Some(b) = dec.next().unwrap() {
                got.extend(b.iter().map(|s| (s * 8_388_608.0) as i32));
            }
            assert!(got == samples, "{codec}");
            dec.seek(9.5).unwrap();
            let at = (9.5 * 44_100.0) as usize * 2;
            assert_eq!((dec.next().unwrap().unwrap()[0] * 8_388_608.0) as i32, samples[at], "{codec} seek");
        }
    }

    #[test]
    fn a_lower_rate_keeps_the_length_and_continues_between_ranges() {
        let (open, audio, _) = noise(96_000, 96_000);
        let l = Layout::new("flac", 48_000, 24, frames(&open, &audio, 48_000).unwrap());
        assert_eq!(l.frames, 48_000);
        let whole = collect(&l, &open, &audio, 0, l.len());
        assert_eq!(whole.len() as u64, l.len());
        let mut dec = Decoder::open(Box::new(Cursor::new(whole)), "flac").unwrap();
        let mut n = 0;
        while let Some(b) = dec.next().unwrap() {
            n += b.len() / 2;
        }
        assert_eq!(n, 48_000);
        // The same moment, reached from the start and from the middle.
        let (mut a, mut b) = (vec![], vec![]);
        let mut p = Pcm::open(&open, "wav", 48_000, 0).unwrap();
        p.read(30_000, &mut a).unwrap();
        Pcm::open(&open, "wav", 48_000, 20_000).unwrap().read(10_000, &mut b).unwrap();
        let worst = a[40_000..].iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
        assert!(worst < 0.001, "{worst}");
    }
}
