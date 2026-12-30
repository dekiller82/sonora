//! Makes a small Opus copy of a song, for listening over a mobile connection.

use crate::Decoder;
use crate::convert::{CHANNELS, Converter, to_stereo};
use anyhow::{Context, Result, ensure};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use opusic_sys as opus;
use std::io::Write;
use std::path::Path;

const RATE: u32 = 48_000;
/// 20 ms
const FRAME: usize = 960;

struct Encoder(*mut opus::OpusEncoder);

impl Encoder {
    fn new(kbps: u32) -> Result<Self> {
        let mut problem = 0;
        // SAFETY: plain values and a pointer to a local. The result is checked before use.
        let e = Self(unsafe { opus::opus_encoder_create(RATE as i32, CHANNELS as i32, opus::OPUS_APPLICATION_AUDIO, &mut problem) });
        ensure!(problem == 0 && !e.0.is_null(), "the Opus encoder did not start ({problem})");
        // SAFETY: the encoder is valid, and this request takes one integer.
        ensure!(unsafe { opus::opus_encoder_ctl(e.0, opus::OPUS_SET_BITRATE_REQUEST, kbps as i32 * 1000) } == 0, "bad bit rate");
        Ok(e)
    }

    /// Samples that the encoder adds at the start.
    fn delay(&self) -> Result<u16> {
        let mut n = 0i32;
        // SAFETY: the encoder is valid, and this request writes one integer.
        ensure!(unsafe { opus::opus_encoder_ctl(self.0, opus::OPUS_GET_LOOKAHEAD_REQUEST, &mut n as *mut i32) } == 0, "no delay known");
        Ok(n as u16)
    }

    fn encode(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        assert_eq!(frame.len(), FRAME * CHANNELS);
        let mut out = vec![0u8; 4000];
        // SAFETY: the input holds FRAME samples per channel, and the output is as long as stated.
        let n = unsafe { opus::opus_encode_float(self.0, frame.as_ptr(), FRAME as i32, out.as_mut_ptr(), out.len() as i32) };
        ensure!(n > 0, "Opus could not encode ({n})");
        out.truncate(n as usize);
        Ok(out)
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

/// Writes the sound of the file `from` as Ogg Opus. It has exactly the same length, so albums stay gapless.
pub fn encode(from: &Path, to: impl Write, kbps: u32) -> Result<()> {
    let ext = from.extension().unwrap_or_default().to_string_lossy();
    let mut dec = Decoder::open(Box::new(std::fs::File::open(from).context("open the song")?), &ext)?;
    let mut enc = Encoder::new(kbps)?;
    let delay = enc.delay()?;
    let mut ogg = PacketWriter::new(to);
    let serial = 1;

    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend(delay.to_le_bytes());
    head.extend(dec.rate.to_le_bytes());
    head.extend([0, 0, 0]);
    ogg.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)?;
    let mut tags = b"OpusTags".to_vec();
    for s in [6u32.to_le_bytes().as_slice(), b"Sonora", &0u32.to_le_bytes()] {
        tags.extend(s);
    }
    ogg.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)?;

    let (mut stereo, mut pcm) = (vec![], vec![]);
    let mut conv: Option<Converter> = None;
    let (mut frames, mut packets, mut ended) = (0u64, 0u64, false);
    // One packet is kept back, because the last one closes the stream.
    let mut held: Option<Vec<u8>> = None;
    loop {
        while !ended && pcm.len() < FRAME * CHANNELS {
            stereo.clear();
            let channels = dec.channels;
            match dec.next()? {
                Some(b) => to_stereo(b, channels, &mut stereo),
                None => ended = true,
            }
            let before = pcm.len();
            if dec.rate == RATE {
                pcm.extend_from_slice(&stereo);
            } else {
                if conv.is_none() {
                    conv = Some(Converter::new(dec.rate, RATE)?);
                }
                let c = conv.as_mut().expect("made above");
                c.push(&stereo, &mut pcm)?;
                if ended {
                    c.finish(&mut pcm)?;
                }
            }
            frames += ((pcm.len() - before) / CHANNELS) as u64;
        }
        let total = frames + delay as u64;
        if ended && packets * FRAME as u64 >= total {
            let last = held.take().context("the song is empty")?;
            ogg.write_packet(last, serial, PacketWriteEndInfo::EndStream, total)?;
            return Ok(());
        }
        pcm.resize(pcm.len().max(FRAME * CHANNELS), 0.0);
        let packet = enc.encode(&pcm[..FRAME * CHANNELS])?;
        pcm.drain(..FRAME * CHANNELS);
        if let Some(p) = held.replace(packet) {
            // A page per second makes seeking quick.
            let end = if packets.is_multiple_of(50) { PacketWriteEndInfo::EndPage } else { PacketWriteEndInfo::NormalPacket };
            ogg.write_packet(p, serial, end, packets * FRAME as u64)?;
        }
        packets += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_copy_sounds_the_same_and_is_as_long() {
        for name in ["a.flac", "a.mp3"] {
            let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio").join(name);
            let mut out = vec![];
            encode(&from, &mut out, 160).unwrap();
            let read = |src: Box<dyn crate::source::MediaSource>, ext| {
                let mut d = Decoder::open(src, ext).unwrap();
                let (mut all, rate) = (vec![], d.rate);
                while let Some(b) = d.next().unwrap() {
                    all.extend_from_slice(b);
                }
                (all, rate)
            };
            let (small, rate) = read(Box::new(std::io::Cursor::new(out)), "opus");
            let (full, full_rate) = read(Box::new(std::fs::File::open(&from).unwrap()), name.rsplit('.').next().unwrap());
            assert_eq!(rate, RATE);
            let (mut conv, mut want) = (Converter::new(full_rate, RATE).unwrap(), vec![]);
            conv.push(&full, &mut want).unwrap();
            conv.finish(&mut want).unwrap();
            assert_eq!(small.len(), want.len(), "{name}");
            let power = |x: &mut dyn Iterator<Item = f32>| x.map(|v| (v * v) as f64).sum::<f64>();
            let (error, signal) = (power(&mut small.iter().zip(&want).map(|(a, b)| a - b)), power(&mut want.iter().copied()));
            assert!(error < signal * 0.05, "{name}: {error} of {signal}");
        }
    }
}
