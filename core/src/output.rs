//! Sends samples to the sound device.

use crate::dsp::Equalizer;
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

pub const CHANNELS: usize = 2;

/// Values shared with the sound callback. It never locks and never waits.
#[derive(Default)]
pub struct Shared {
    pub paused: AtomicBool,
    /// Volume as `f32` bits. At exactly 1.0 samples pass through unchanged.
    pub volume: AtomicU32,
    /// Frames played since the stream opened.
    pub played: AtomicU64,
    /// Counts requests to drop buffered sound, and the last one that was done.
    pub flush: AtomicU64,
    pub flushed: AtomicU64,
    pub failed: AtomicBool,
    /// Equaliser gains in dB as `f32` bits, and a counter that goes up after each change.
    pub bands: [AtomicU32; 6],
    pub bands_rev: AtomicU64,
}

/// Takes buffered samples for the device.
pub struct Feed {
    ring: HeapCons<f32>,
    shared: Arc<Shared>,
    rate: u32,
    eq: Equalizer,
    eq_rev: u64,
}

impl Feed {
    /// Fills `out` with stereo samples, or silence when paused or out of data.
    pub fn fill(&mut self, out: &mut [f32]) {
        let want = self.shared.flush.load(Acquire);
        if self.shared.flushed.load(Relaxed) != want {
            self.ring.skip(self.ring.occupied_len());
            self.shared.flushed.store(want, Release);
        }
        let mut n = 0;
        if !self.shared.paused.load(Relaxed) {
            let whole = self.ring.occupied_len().min(out.len()) / CHANNELS * CHANNELS;
            n = self.ring.pop_slice(&mut out[..whole]);
            let rev = self.shared.bands_rev.load(Acquire);
            if rev != self.eq_rev {
                self.eq_rev = rev;
                self.eq.set(std::array::from_fn(|i| f32::from_bits(self.shared.bands[i].load(Relaxed))), self.rate);
            }
            self.eq.run(&mut out[..n]);
            let v = f32::from_bits(self.shared.volume.load(Relaxed));
            if v != 1.0 {
                out[..n].iter_mut().for_each(|s| *s *= v);
            }
            self.shared.played.fetch_add((n / CHANNELS) as u64, Release);
        }
        out[n..].fill(0.0);
    }
}

pub fn ring(rate: u32, shared: Arc<Shared>) -> (HeapProd<f32>, Feed) {
    let (p, c) = HeapRb::<f32>::new(rate as usize * CHANNELS * 3).split();
    (p, Feed { ring: c, shared, rate, eq: Default::default(), eq_rev: 0 })
}

/// An open sound device. Sound stops when it is dropped.
pub trait Output: Send {
    /// The rate the device really runs at.
    fn rate(&self) -> u32;
    /// Lets the device sleep while nothing plays.
    fn set_running(&self, on: bool);
}

pub type OpenOutput = Box<dyn Fn(u32, Arc<Shared>) -> Result<(HeapProd<f32>, Box<dyn Output>)> + Send>;

struct Device {
    stream: cpal::Stream,
    rate: u32,
}

impl Output for Device {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn set_running(&self, on: bool) {
        let r = if on { self.stream.play() } else { self.stream.pause() };
        if let Err(e) = r {
            tracing::warn!("sound device: {e}");
        }
    }
}

/// Names of the sound devices on this computer.
pub fn devices() -> Vec<String> {
    let Ok(list) = cpal::default_host().output_devices() else { return vec![] };
    list.filter_map(|d| d.description().ok().map(|d| d.name().to_owned())).collect()
}

/// Opens the sound device at the rate of the file when it can, so nothing has to be converted.
pub fn open_device(name: Option<&str>, rate: u32, shared: Arc<Shared>) -> Result<(HeapProd<f32>, Box<dyn Output>)> {
    let host = cpal::default_host();
    let named = name.and_then(|n| host.output_devices().ok()?.find(|d| d.description().is_ok_and(|d| d.name() == n)));
    let dev = named.or_else(|| host.default_output_device()).ok_or_else(|| anyhow!("No sound device was found."))?;
    let configs: Vec<_> = dev.supported_output_configs().context("The sound device could not be read.")?.collect();
    // More precise formats first.
    let rank = |f: SampleFormat| [SampleFormat::F32, SampleFormat::I32, SampleFormat::I24, SampleFormat::I16].iter().position(|x| *x == f);
    let best = |rate: u32| {
        configs
            .iter()
            .filter(|c| c.channels() as usize == CHANNELS && rank(c.sample_format()).is_some())
            .filter(|c| (c.min_sample_rate()..=c.max_sample_rate()).contains(&rate))
            .min_by_key(|c| rank(c.sample_format()))
            .map(|c| c.sample_format())
    };
    let (rate, format) = match best(rate) {
        Some(f) => (rate, f),
        None => {
            let d = dev.default_output_config().context("The sound device could not be read.")?;
            let r = d.sample_rate();
            (r, best(r).unwrap_or(d.sample_format()))
        }
    };
    // The default on Linux is a few milliseconds, which drops sound on PulseAudio and busy computers.
    let buffer_size = match configs.iter().find(|c| c.sample_format() == format).map(|c| c.buffer_size()) {
        Some(cpal::SupportedBufferSize::Range { min, max }) if cfg!(target_os = "linux") && *min < *max => cpal::BufferSize::Fixed((rate / 20).clamp(*min, *max / 2)),
        _ => cpal::BufferSize::Default,
    };
    let config = StreamConfig { channels: CHANNELS as u16, sample_rate: rate, buffer_size };
    let (prod, feed) = ring(rate, shared.clone());
    let stream = match format {
        SampleFormat::F32 => {
            let (mut feed, err) = (feed, on_error(shared));
            dev.build_output_stream(config, move |out: &mut [f32], _| feed.fill(out), err, None)
        }
        SampleFormat::I32 => converted::<i32>(&dev, config, feed, shared),
        SampleFormat::I24 => converted::<cpal::I24>(&dev, config, feed, shared),
        SampleFormat::I16 => converted::<i16>(&dev, config, feed, shared),
        f => return Err(anyhow!("The sound device uses an unsupported format ({f}).")),
    }
    .context("The sound device could not be opened.")?;
    stream.play()?;
    Ok((prod, Box::new(Device { stream, rate })))
}

fn on_error(shared: Arc<Shared>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        use cpal::ErrorKind::*;
        if !matches!(e.kind(), Xrun | RealtimeDenied) {
            shared.failed.store(true, Release); // the player opens the new default device
        }
    }
}

fn converted<T: SizedSample + FromSample<f32> + Send + 'static>(
    dev: &cpal::Device,
    config: StreamConfig,
    mut feed: Feed,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, cpal::Error> {
    let mut buf = Vec::new();
    dev.build_output_stream(
        config,
        move |out: &mut [T], _| {
            buf.resize(out.len(), 0.0);
            feed.fill(&mut buf);
            out.iter_mut().zip(&buf).for_each(|(o, s)| *o = T::from_sample(*s));
        },
        on_error(shared),
        None,
    )
}
