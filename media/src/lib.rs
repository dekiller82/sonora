//! Audio decoding shared by the server (waveforms) and the clients (playback).

pub mod convert;
pub mod small;
mod chapters;
pub mod cue;
pub use chapters::{Chapter, chapters};

use anyhow::{Context, Result, anyhow};
use std::sync::OnceLock;
use symphonia::core::codecs::audio::{well_known::CODEC_ID_OPUS, AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

/// File extensions that [`Decoder`] can play.
pub const EXTENSIONS: &[&str] = &[
    "flac", "mp3", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wav", "aif", "aiff", "caf", "mka",
];

fn codecs() -> &'static CodecRegistry {
    static REG: OnceLock<CodecRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut r = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut r);
        r.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
        r
    })
}

/// Decodes one file to interleaved `f32`, which holds 16-bit and 24-bit samples exactly.
pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    time_base: TimeBase,
    buf: Vec<f32>,
    skip_until: Option<f64>,
    lead_in: f64,
    frames: Option<u64>,
    pub rate: u32,
    pub channels: usize,
}

impl Decoder {
    pub fn open(src: Box<dyn MediaSource>, ext: &str) -> Result<Self> {
        let mut hint = Hint::new();
        hint.with_extension(ext);
        let stream = MediaSourceStream::new(src, Default::default());
        let format = symphonia::default::get_probe()
            .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
            .context("unsupported file format")?;
        let t = format.default_track(TrackType::Audio).ok_or_else(|| anyhow!("no audio track"))?;
        let track = t.id;
        let mut params = t.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| anyhow!("unknown codec"))?.clone();
        // In Ogg Opus, time zero lies a little into the first packet. The decoder only knows that for the
        // first packet it sees, which is wrong after a seek, so the offset is handled here instead.
        let mut lead_in = 0.0;
        if params.codec == CODEC_ID_OPUS && format.format_info().short_name == "ogg" {
            lead_in = t.delay.unwrap_or(0) as f64 / 48_000.0;
            if let Some(head) = params.extra_data.as_mut().filter(|d| d.len() >= 12) {
                head[10..12].fill(0);
            }
        }
        let mut time_base = t.time_base;
        if time_base.is_none() {
            time_base = params.sample_rate.and_then(TimeBase::try_from_recip);
        }
        let frames = t.num_frames;
        let decoder = codecs().make_audio_decoder(&params, &AudioDecoderOptions::default()).context("unsupported codec")?;
        let mut d = Self {
            time_base: time_base.ok_or_else(|| anyhow!("unknown time base"))?,
            rate: params.sample_rate.unwrap_or(0),
            channels: params.channels.as_ref().map_or(0, |c| c.count()),
            format,
            decoder,
            track,
            buf: Vec::new(),
            skip_until: (lead_in > 0.0).then_some(0.0),
            lead_in,
            frames,
        };
        // Some containers only reveal the real format in the first packet.
        if d.rate == 0 || d.channels == 0 {
            d.next()?.ok_or_else(|| anyhow!("no audio"))?;
            d.seek(0.0)?;
        }
        Ok(d)
    }

    /// Next block of interleaved samples, or `None` at the end.
    #[allow(clippy::should_implement_trait)] // lends its buffer, which an iterator cannot
    pub fn next(&mut self) -> Result<Option<&[f32]>> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(Error::ResetRequired) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if packet.track_id != self.track {
                continue;
            }
            let start = self.time_base.calc_time_saturating(packet.pts.saturating_add(packet.trim_start)).as_secs_f64() - self.lead_in;
            let audio = match self.decoder.decode(&packet) {
                Ok(a) => a,
                Err(Error::DecodeError(_)) => continue, // one damaged packet should not stop the song
                Err(e) => return Err(e.into()),
            };
            if audio.frames() == 0 {
                continue;
            }
            self.rate = audio.spec().rate();
            self.channels = audio.spec().channels().count();
            audio.copy_to_vec_interleaved(&mut self.buf);
            let mut from = 0;
            if let Some(t) = self.skip_until {
                let frames = ((t - start) * self.rate as f64).round().max(0.0) as usize;
                if frames >= audio.frames() {
                    continue;
                }
                from = frames * self.channels;
                self.skip_until = None;
            }
            return Ok(Some(&self.buf[from..]));
        }
    }

    /// The number of samples per channel that the file states. Exact for lossless files.
    pub fn frames(&self) -> Option<u64> {
        self.frames
    }

    /// Seeks to an exact sample position.
    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        // Start a little early: MP3, AAC and Opus frames depend on the ones before them.
        let time = Time::try_from_secs_f64((seconds - 0.12).max(0.0)).ok_or_else(|| anyhow!("bad seek position"))?;
        self.format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track) })?;
        self.decoder.reset();
        self.skip_until = Some(seconds.max(0.0));
        Ok(())
    }
}

/// What a file reader must implement to be decoded.
pub mod source {
    pub use symphonia::core::io::MediaSource;
}
