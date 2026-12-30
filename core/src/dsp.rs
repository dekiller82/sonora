//! Speed without a change of pitch, and the equaliser.

use crate::output::CHANNELS;

/// Changes the speed of speech and music but keeps the pitch.
///
/// Repeats or drops short pieces of sound, and joins them where the waves match best (WSOLA).
pub struct Stretch {
    speed: f64,
    /// Frames in each piece, in each join, and how far to search for the best join.
    piece: usize,
    join: usize,
    search: usize,
    input: Vec<f32>,
    /// Where the next piece ideally starts in `input`, in frames.
    at: f64,
    /// End of the last piece, to blend into the next one.
    tail: Vec<f32>,
}

impl Stretch {
    pub fn new(speed: f64, rate: u32) -> Self {
        let ms = |n: usize| rate as usize * n / 1000;
        Self { speed, piece: ms(40), join: ms(12), search: ms(16), input: vec![], at: 0.0, tail: vec![] }
    }

    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        self.input.extend_from_slice(samples);
        while self.at as usize + self.search + self.piece + self.join <= self.input.len() / CHANNELS {
            let mut from = self.at as usize;
            if !self.tail.is_empty() {
                from += self.best_join(from);
                for (i, t) in self.tail.as_chunks::<CHANNELS>().0.iter().enumerate() {
                    let x = (i as f32 + 0.5) / self.join as f32;
                    for (c, t) in t.iter().enumerate() {
                        out.push(t * (1.0 - x) + self.input[(from + i) * CHANNELS + c] * x);
                    }
                }
                from += self.join;
            }
            let to = from + self.piece - self.join;
            out.extend_from_slice(&self.input[from * CHANNELS..to * CHANNELS]);
            self.tail.clear();
            self.tail.extend_from_slice(&self.input[to * CHANNELS..(to + self.join) * CHANNELS]);
            self.at += self.piece as f64 * self.speed;
            let used = (self.at as usize).min(self.input.len() / CHANNELS);
            self.input.drain(..used * CHANNELS);
            self.at -= used as f64;
        }
    }

    pub fn finish(&mut self, out: &mut Vec<f32>) {
        let quiet = vec![0.0; (self.search + self.piece + self.join) * CHANNELS];
        self.push(&quiet, out);
        self.input.clear();
        self.tail.clear();
    }

    /// How many frames after `from` the sound continues the last piece most smoothly.
    fn best_join(&self, from: usize) -> usize {
        let mono = |s: &[f32]| s.as_chunks::<CHANNELS>().0.iter().map(|f| f[0] + f[1]).collect::<Vec<f32>>();
        let old = mono(&self.tail);
        let new = mono(&self.input[from * CHANNELS..(from + self.search + self.join) * CHANNELS]);
        let mut power: f32 = new[..self.join].iter().map(|x| x * x).sum();
        let mut best = (f32::MIN, 0);
        for i in 0..self.search {
            let dot: f32 = old.iter().zip(&new[i..]).map(|(a, b)| a * b).sum();
            let score = dot / (power.max(0.0) + 1e-9).sqrt();
            if score > best.0 {
                best = (score, i);
            }
            power += new[i + self.join] * new[i + self.join] - new[i] * new[i];
        }
        best.1
    }
}

/// Middle of each equaliser band in Hz.
pub const BANDS: [f32; 6] = [60.0, 150.0, 400.0, 1000.0, 2400.0, 15000.0];

#[derive(Clone, Copy, Default)]
struct Band {
    b: [f32; 3],
    a: [f32; 2],
    z: [[f32; 2]; CHANNELS],
}

/// Boosts or cuts six bands. Runs in the sound callback, so it answers at once and never allocates.
#[derive(Default)]
pub struct Equalizer {
    bands: [Band; 6],
    /// Lowers everything by the largest boost, so that nothing can clip.
    before: f32,
    on: bool,
}

impl Equalizer {
    pub fn set(&mut self, gains: [f32; 6], rate: u32) {
        self.on = gains.iter().any(|g| *g != 0.0);
        self.before = 10f32.powf(-gains.iter().fold(0f32, |m, g| m.max(*g)) / 20.0);
        for ((band, hz), db) in self.bands.iter_mut().zip(BANDS).zip(gains) {
            // Peaking filter from the Audio EQ Cookbook by Robert Bristow-Johnson.
            let w = std::f32::consts::TAU * hz.min(rate as f32 * 0.45) / rate as f32;
            let (alpha, a) = (w.sin() / (2.0 * 0.8), 10f32.powf(db / 40.0));
            let a0 = 1.0 + alpha / a;
            band.b = [(1.0 + alpha * a) / a0, -2.0 * w.cos() / a0, (1.0 - alpha * a) / a0];
            band.a = [-2.0 * w.cos() / a0, (1.0 - alpha / a) / a0];
        }
    }

    pub fn run(&mut self, samples: &mut [f32]) {
        if !self.on {
            return;
        }
        for frame in samples.as_chunks_mut::<CHANNELS>().0 {
            for (c, s) in frame.iter_mut().enumerate() {
                let mut x = *s * self.before;
                for f in &mut self.bands {
                    let y = f.b[0] * x + f.z[c][0];
                    f.z[c][0] = f.b[1] * x - f.a[0] * y + f.z[c][1];
                    f.z[c][1] = f.b[2] * x - f.a[1] * y;
                    x = y;
                }
                *s = x;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, seconds: f32) -> Vec<f32> {
        (0..(48_000.0 * seconds) as usize).flat_map(|i| [(i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.5; 2]).collect()
    }
    fn crossings(s: &[f32]) -> f32 {
        s.windows(3).step_by(2).filter(|f| (f[0] < 0.0) != (f[2] < 0.0)).count() as f32
    }
    fn level(s: &[f32]) -> f32 {
        20.0 * (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt().log10()
    }

    #[test]
    fn speed_changes_length_but_not_pitch_or_level() {
        let input = tone(220.0, 4.0);
        for speed in [0.5, 0.8, 1.2, 2.0, 3.5] {
            let (mut s, mut out) = (Stretch::new(speed, 48_000), vec![]);
            input.chunks(2 * 1111).for_each(|c| s.push(c, &mut out));
            s.finish(&mut out);
            let want = input.len() as f64 / speed;
            assert!((out.len() as f64 / want - 1.0).abs() < 0.05, "{speed}: {} samples, expected {want}", out.len());
            let middle = &out[out.len() / 4..out.len() / 4 * 3];
            let pitch = crossings(middle) / middle.len() as f32 / (crossings(&input) / input.len() as f32);
            assert!((pitch - 1.0).abs() < 0.02, "{speed}: pitch changed by {pitch}");
            assert!((level(middle) - level(&input)).abs() < 0.3, "{speed}: level changed");
            let jump = middle.as_chunks::<2>().0.iter().zip(middle.as_chunks::<2>().0.iter().skip(1)).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
            assert!(jump < 0.03, "{speed}: click of {jump}");
        }
    }

    #[test]
    fn equaliser_moves_only_its_band() {
        let change = |gains, hz| {
            let mut e = Equalizer::default();
            e.set(gains, 48_000);
            let input = tone(hz, 1.0);
            let mut out = input.clone();
            e.run(&mut out);
            level(&out[48_000..]) - level(&input[48_000..])
        };
        assert_eq!(change([0.0; 6], 1000.0), 0.0);
        assert!((change([0.0, 0.0, 0.0, -9.0, 0.0, 0.0], 1000.0) + 9.0).abs() < 0.2);
        // A boost lowers the rest instead, so that the result stays within range.
        assert!(change([6.0, 0.0, 0.0, 0.0, 0.0, 0.0], 60.0).abs() < 0.2);
        assert!((change([6.0, 0.0, 0.0, 0.0, 0.0, 0.0], 5000.0) + 6.0).abs() < 0.2);
    }
}
