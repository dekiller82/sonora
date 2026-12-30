//! Changes the rate and the channels of decoded sound.

use anyhow::Result;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

pub const CHANNELS: usize = 2;

/// Converts the rate of sound, keeping its exact length.
pub struct Converter {
    fft: Fft<f32>,
    input: Vec<f32>,
    skip: usize,
    /// Output frames still owed, so the converted song has exactly the right length.
    frames_in: u64,
    frames_out: u64,
    ratio: f64,
}

impl Converter {
    pub fn new(from: u32, to: u32) -> Result<Self> {
        let fft = Fft::new(from as usize, to as usize, 1024, CHANNELS, FixedSync::Input)?;
        let skip = fft.output_delay();
        Ok(Self { fft, input: Vec::new(), skip, frames_in: 0, frames_out: 0, ratio: to as f64 / from as f64 })
    }

    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.input.extend_from_slice(samples);
        self.frames_in += (samples.len() / CHANNELS) as u64;
        let mut used = 0;
        while self.input.len() / CHANNELS - used >= self.fft.input_frames_next() {
            let n = self.fft.input_frames_next();
            self.step(used, n, None, out)?;
            used += n;
        }
        self.input.drain(..used * CHANNELS);
        Ok(())
    }

    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let total = (self.frames_in as f64 * self.ratio).round() as u64;
        while self.frames_out < total {
            let have = self.input.len() / CHANNELS;
            self.step(0, have, Some(have), out)?;
            self.input.clear();
        }
        out.truncate(out.len() - ((self.frames_out - total) as usize * CHANNELS).min(out.len()));
        Ok(())
    }

    fn step(&mut self, from: usize, frames: usize, partial: Option<usize>, out: &mut Vec<f32>) -> Result<()> {
        let input = InterleavedSlice::new(&self.input[from * CHANNELS..], CHANNELS, frames)?;
        let mut ix = Indexing::new();
        ix.partial_len = partial;
        let data = self.fft.process(&input, Some(&ix))?.take_data();
        let skip = self.skip.min(data.len() / CHANNELS);
        self.skip -= skip;
        self.frames_out += (data.len() / CHANNELS - skip) as u64;
        out.extend_from_slice(&data[skip * CHANNELS..]);
        Ok(())
    }
}

/// Mixes any number of channels down to two.
pub fn to_stereo(block: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        2 => out.extend_from_slice(block),
        1 => out.extend(block.iter().flat_map(|s| [*s, *s])),
        n => out.extend(block.chunks_exact(n).flat_map(|f| {
            // Front left and right, with centre and surround channels mixed in.
            let c = f[2] * 0.707;
            let (l, r) = if n >= 6 { (f[4] * 0.707, f[5] * 0.707) } else { (0.0, 0.0) };
            [(f[0] + c + l) * 0.414, (f[1] + c + r) * 0.414]
        })),
    }
}
