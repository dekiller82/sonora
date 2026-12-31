//! The queue and the playback thread.
//!
//! One thread decodes into a ring buffer that the sound callback empties. The next song is opened
//! early and its samples follow the last sample of the current one, so there is no gap.

mod remote;
pub use remote::{Remote, RemoteEvent, RemoteState, RemoteStatus};

use crate::dsp::Stretch;
use crate::library::Song;
use crate::now_ms;
use crate::output::{CHANNELS, OpenOutput, Output, SPARE, Shared};
use anyhow::Result;
use rand::seq::SliceRandom;
use ringbuf::HeapProd;
use ringbuf::traits::{Observer, Producer};
use serde::{Deserialize, Serialize};
use sonora_media::Decoder;
use sonora_media::convert::{Converter, to_stereo};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Unique per queue entry, because one song can be queued twice.
    pub uid: u64,
    pub song: Arc<Song>,
}

/// How the sound is shaped. With the default values, files play exactly as they are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    /// Seconds that two songs overlap. Zero plays them without a gap.
    pub crossfade: f64,
    /// Loudness in LUFS that every song is brought to.
    pub level: Option<f64>,
    /// Equaliser gains in dB.
    pub bands: [f32; 6],
    /// Speed of audiobooks and podcasts.
    pub speed: f64,
}

impl Default for Sound {
    fn default() -> Self {
        Self { crossfade: 0.0, level: None, bands: [0.0; 6], speed: 1.0 }
    }
}

/// When to stop playing on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sleep {
    At(Instant),
    /// At this position in the current item, such as the end of a chapter.
    Position(i64),
    EndOfTrack,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub playing: bool,
    pub loading: bool,
    pub current: Option<Item>,
    pub index: usize,
    pub queue_len: usize,
    /// Changes whenever the queue does.
    pub queue_rev: u64,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub volume: f32,
    /// Rate of the file and of the sound device. They are equal when nothing is converted.
    pub file_rate: u32,
    pub output_rate: u32,
    /// Speed of the current item.
    pub speed: f64,
    /// The volume of the current item was changed to match the others.
    pub levelled: bool,
    pub sleep: Option<Sleep>,
    /// Start and end of the part that repeats.
    pub looping: Option<(i64, i64)>,
    /// The sound comes from a speaker in the home, and `volume` is the speaker's.
    pub remote: bool,
    pub error: Option<String>,
}

/// One finished stretch of listening, for the statistics.
#[derive(Clone, Debug)]
pub struct Listened {
    pub song: Arc<Song>,
    pub at: i64,
    pub ms: i64,
}

/// The first moments after some places in a song, decoded beforehand, so that a jump there needs no waiting.
#[derive(Default)]
pub struct Clips {
    /// Key of the song.
    pub song: String,
    /// By position in milliseconds.
    pub at: HashMap<i64, Clip>,
}

#[derive(Clone)]
pub struct Clip {
    pub rate: u32,
    /// Stereo.
    pub samples: Arc<Vec<f32>>,
}

/// The frame that a decoder lands on when it seeks to `ms`.
fn frame_at(ms: i64, rate: u32) -> u64 {
    (ms as f64 / 1000.0 * rate as f64).round() as u64
}

/// Decodes the first moments after `ms`.
pub fn clip(dec: &mut Decoder, ms: i64, seconds: f64) -> Result<Clip> {
    dec.seek(ms as f64 / 1000.0)?;
    let (mut samples, want) = (vec![], (dec.rate as f64 * seconds) as usize * CHANNELS);
    while samples.len() < want {
        let channels = dec.channels;
        let Some(block) = dec.next()? else { break };
        to_stereo(block, channels, &mut samples);
    }
    Ok(Clip { rate: dec.rate, samples: Arc::new(samples) })
}

/// Opens a song for decoding. The counter is above zero while the player wants it to give up.
pub type OpenSong = Box<dyn Fn(&Song, Arc<AtomicUsize>) -> Result<Decoder> + Send>;

#[derive(Default)]
struct Queue {
    items: Vec<Item>,
    index: usize,
    next_uid: u64,
    rev: u64,
    shuffle: bool,
    repeat: Repeat,
}

impl Queue {
    fn add(&mut self, song: Arc<Song>) -> Item {
        self.next_uid += 1;
        Item { uid: self.next_uid, song }
    }
    fn find(&self, uid: u64) -> Option<usize> {
        self.items.iter().position(|i| i.uid == uid)
    }
    /// What plays on its own after the entry `uid`.
    fn after(&self, uid: u64) -> Option<Item> {
        let i = self.find(uid).unwrap_or(self.index);
        match self.repeat {
            Repeat::One => self.items.get(i).cloned(),
            Repeat::All => self.items.get((i + 1) % self.items.len().max(1)).cloned(),
            Repeat::Off => self.items.get(i + 1).cloned(),
        }
    }
    fn set_shuffle(&mut self, on: bool) {
        if self.items.is_empty() || on == self.shuffle {
            self.shuffle = on;
            return;
        }
        let current = self.items[self.index].uid;
        if on {
            self.items.swap(0, self.index);
            self.items[1..].shuffle(&mut rand::rng());
        } else {
            self.items.sort_by_key(|i| i.uid);
        }
        self.index = self.find(current).unwrap_or(0);
        self.shuffle = on;
        self.rev += 1;
    }
}

enum Cmd {
    Load { uid: u64, at_ms: i64 },
    Restore { uid: u64, at_ms: i64 },
    Seek(i64),
    /// Repeats from the first to the second position, or goes on after the end of the loop.
    Loop(Option<(i64, i64)>),
    ReopenOutput,
    /// Applies changed sound settings to what is playing.
    Retune,
    Sleep(Option<Sleep>),
    Remote(Option<Box<dyn Remote>>),
    RemoteVolume(f32),
    /// Stops and shows nothing, because the queue is empty.
    Clear,
    Wake,
    Quit,
}

pub struct Player {
    tx: Sender<Cmd>,
    interrupts: Arc<AtomicUsize>,
    queue: Arc<Mutex<Queue>>,
    shared: Arc<Shared>,
    sound: Arc<Mutex<Sound>>,
    clips: Arc<Mutex<Clips>>,
    state: watch::Receiver<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Player {
    pub fn new(open_song: OpenSong, open_output: OpenOutput, on_listened: Box<dyn Fn(Listened) + Send>) -> Self {
        let (tx, rx) = channel();
        let (state_tx, state) = watch::channel(State { volume: 1.0, ..Default::default() });
        let shared = Arc::new(Shared::default());
        shared.paused.store(true, Relaxed);
        shared.volume.store(1f32.to_bits(), Relaxed);
        let (queue, interrupts) = (Arc::new(Mutex::new(Queue::default())), Arc::new(AtomicUsize::new(0)));
        let sound = Arc::new(Mutex::new(Sound::default()));
        let clips = Arc::new(Mutex::new(Clips::default()));
        let engine = Engine {
            clips: clips.clone(), looping: None, splice: None,
            cast: None, sound: sound.clone(), tail: vec![], tail_at: 0, resume: None, sleep: None,
            rx, open_song, open_output, on_listened, state: state_tx, queue: queue.clone(), shared: shared.clone(),
            interrupts: interrupts.clone(), out: None, rates: HashMap::new(), current: None, next: None, segments: VecDeque::new(),
            pushed: 0, listening: None, error: None, failures: 0, running: false, file_rate: 0,
        };
        std::thread::Builder::new().name("player".into()).spawn(move || engine.run()).expect("start the player thread");
        Self { tx, interrupts, queue, shared, sound, clips, state }
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    pub fn queue(&self) -> Vec<Item> {
        lock(&self.queue).items.clone()
    }

    fn interrupt(&self, c: Cmd) {
        self.interrupts.fetch_add(1, SeqCst);
        let _ = self.tx.send(c);
    }

    fn load(&self, uid: u64, at_ms: i64) {
        self.interrupt(Cmd::Load { uid, at_ms });
    }

    /// Replaces the queue and starts at `index`.
    pub fn play(&self, songs: Vec<Arc<Song>>, index: usize, at_ms: i64) {
        if index >= songs.len() {
            return;
        }
        let uid = {
            let mut q = lock(&self.queue);
            q.items = songs.into_iter().map(|s| q.add(s)).collect();
            q.index = index;
            q.rev += 1;
            let uid = q.items[index].uid;
            if std::mem::take(&mut q.shuffle) {
                q.set_shuffle(true);
            }
            uid
        };
        self.shared.paused.store(false, Relaxed);
        self.load(uid, at_ms);
    }

    /// Puts back an earlier queue without playing it. Each song comes with its place before shuffling.
    pub fn restore(&self, songs: Vec<(Arc<Song>, u64)>, index: usize, at_ms: i64, shuffle: bool, repeat: Repeat) {
        let uid = {
            let mut q = lock(&self.queue);
            let Some(uid) = songs.get(index).map(|s| q.next_uid + 1 + s.1) else { return };
            let first = q.next_uid + 1;
            q.next_uid = first + songs.iter().map(|s| s.1).max().unwrap_or(0);
            q.items = songs.into_iter().map(|(song, place)| Item { uid: first + place, song }).collect();
            (q.index, q.shuffle, q.repeat) = (index, shuffle, repeat);
            q.rev += 1;
            uid
        };
        self.interrupt(Cmd::Restore { uid, at_ms });
    }

    pub fn enqueue(&self, songs: Vec<Arc<Song>>, next: bool) {
        {
            let mut q = lock(&self.queue);
            let at = if next && !q.items.is_empty() { q.index + 1 } else { q.items.len() };
            let new: Vec<_> = songs.into_iter().map(|s| q.add(s)).collect();
            q.items.splice(at..at, new);
            q.rev += 1;
        }
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn remove(&self, uid: u64) {
        {
            let mut q = lock(&self.queue);
            let Some(i) = q.find(uid).filter(|i| *i != q.index) else { return };
            q.items.remove(i);
            q.index -= (i < q.index) as usize;
            q.rev += 1;
        }
        let _ = self.tx.send(Cmd::Wake);
    }

    /// Takes out the songs that `keep` refuses, also the current one. Then the next song that stays goes on.
    pub fn retain(&self, keep: impl Fn(&Song) -> bool) {
        let next = {
            let mut q = lock(&self.queue);
            let stays: Vec<bool> = q.items.iter().map(|i| keep(&i.song)).collect();
            if stays.iter().all(|s| *s) {
                return;
            }
            let current_stays = stays[q.index];
            let before = stays[..q.index].iter().filter(|s| **s).count();
            let mut s = stays.into_iter();
            q.items.retain(|_| s.next().unwrap_or(true));
            q.index = before.min(q.items.len().saturating_sub(1));
            q.rev += 1;
            if current_stays { None } else { Some(q.items.get(q.index).map(|i| i.uid)) }
        };
        match next {
            None => drop(self.tx.send(Cmd::Wake)),
            Some(Some(uid)) => self.load(uid, 0),
            Some(None) => self.interrupt(Cmd::Clear),
        }
    }

    pub fn move_to(&self, uid: u64, to: usize) {
        {
            let mut q = lock(&self.queue);
            let Some(from) = q.find(uid) else { return };
            let current = q.items[q.index].uid;
            let item = q.items.remove(from);
            let to = to.min(q.items.len());
            q.items.insert(to, item);
            q.index = q.find(current).unwrap_or(0);
            q.rev += 1;
        }
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn jump(&self, uid: u64) {
        if lock(&self.queue).find(uid).is_some() {
            self.shared.paused.store(false, Relaxed);
            self.load(uid, 0);
        }
    }

    pub fn next(&self) {
        let uid = {
            let q = lock(&self.queue);
            let wrap = q.repeat != Repeat::Off;
            q.items.get(q.index + 1).or(if wrap { q.items.first() } else { None }).map(|i| i.uid)
        };
        if let Some(uid) = uid {
            self.load(uid, 0);
        }
    }

    /// Goes to the start of the song first, and to the previous song when already near the start.
    pub fn previous(&self) {
        let uid = {
            let q = lock(&self.queue);
            let back = self.state.borrow().position_ms < 3000 && q.index > 0;
            q.items.get(q.index - back as usize).map(|i| i.uid)
        };
        if let Some(uid) = uid {
            self.load(uid, 0);
        }
    }

    pub fn set_playing(&self, on: bool) {
        self.shared.paused.store(!on, Relaxed);
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn seek(&self, ms: i64) {
        self.interrupt(Cmd::Seek(ms.max(0)));
    }

    /// Jumps to the first position and repeats from there to the second. `None` plays the loop to its end and goes on.
    pub fn set_loop(&self, l: Option<(i64, i64)>) {
        match l.filter(|(a, b)| *a >= 0 && b - a >= SHORTEST_LOOP) {
            None if l.is_some() => {}
            // Goes on without interrupting, because what is being read is still wanted.
            None => drop(self.tx.send(Cmd::Loop(None))),
            l => self.interrupt(Cmd::Loop(l)),
        }
    }

    /// Places that jumps can start at without waiting. Replaces the earlier ones.
    pub fn set_clips(&self, c: Clips) {
        *lock(&self.clips) = c;
    }

    pub fn add_clip(&self, song: &str, ms: i64, c: Clip) {
        let mut clips = lock(&self.clips);
        if clips.song == song {
            clips.at.insert(ms, c);
        }
    }

    /// Moves playback to a speaker, or back to this device.
    pub fn set_remote(&self, r: Option<Box<dyn Remote>>) {
        self.interrupt(Cmd::Remote(r));
    }

    /// The volume of this device, also while a speaker plays.
    pub fn own_volume(&self) -> f32 {
        f32::from_bits(self.shared.volume.load(Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        if self.state.borrow().remote {
            let _ = self.tx.send(Cmd::RemoteVolume(v.clamp(0.0, 1.0)));
            return;
        }
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Relaxed);
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn set_shuffle(&self, on: bool) {
        lock(&self.queue).set_shuffle(on);
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn set_repeat(&self, r: Repeat) {
        lock(&self.queue).repeat = r;
        let _ = self.tx.send(Cmd::Wake);
    }

    pub fn sound(&self) -> Sound {
        lock(&self.sound).clone()
    }

    pub fn set_sound(&self, s: Sound) {
        self.shared.bands.iter().zip(s.bands).for_each(|(b, g)| b.store(g.to_bits(), Relaxed));
        self.shared.bands_rev.fetch_add(1, Release);
        let old = std::mem::replace(&mut *lock(&self.sound), s.clone());
        if old.level != s.level || old.speed != s.speed {
            self.interrupt(Cmd::Retune);
        }
    }

    pub fn set_sleep(&self, s: Option<Sleep>) {
        let _ = self.tx.send(Cmd::Sleep(s));
    }

    /// Call after choosing another sound device.
    pub fn output_changed(&self) {
        self.interrupt(Cmd::ReopenOutput);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.interrupt(Cmd::Quit);
    }
}

/// In milliseconds.
const SHORTEST_LOOP: i64 = 10;
/// Longer loops are decoded again each time, to save memory.
const LONGEST_KEPT_LOOP: i64 = 60_000;

struct Loop {
    uid: u64,
    /// In milliseconds.
    start: i64,
    end: i64,
    /// What was decoded since the start of the loop.
    body: Arc<Vec<f32>>,
    /// `body` holds all of it.
    whole: bool,
}

struct Track {
    item: Item,
    dec: Option<Decoder>,
    conv: Option<Converter>,
    stretch: Option<Stretch>,
    speed: f64,
    gain: f32,
    /// End of the song, kept back until it is known what it fades into.
    hold: VecDeque<f32>,
    /// Stereo samples at the output rate that did not fit in the buffer yet.
    pending: Vec<f32>,
    at: usize,
    ended: bool,
    /// Position after what was decoded, and in frames of the file.
    decoded_ms: i64,
    frame: u64,
    /// Sound to play before going on with the decoder, and how much of it is done.
    clip: Option<(Arc<Vec<f32>>, usize)>,
    /// The decoder is not at `frame` yet.
    away: bool,
    /// Frames per second of the file, also while there is no decoder.
    rate: u32,
    /// Where the sound begins in the buffer, and the frames of the file that came since.
    base: u64,
    fed: u64,
}

impl Track {
    /// The next block in stereo, or `None` at the end.
    fn read(&mut self) -> Result<Option<Vec<f32>>> {
        if let Some((samples, at)) = &mut self.clip {
            let from = *at;
            *at = samples.len().min(from + 4096 * CHANNELS);
            if from < *at {
                return Ok(Some(samples[from..*at].to_vec()));
            }
            self.clip = None;
        }
        let Some(dec) = &mut self.dec else { return Ok(None) };
        if self.away {
            dec.seek(self.frame as f64 / dec.rate.max(1) as f64)?;
            self.away = false;
        }
        let channels = dec.channels;
        let Some(block) = dec.next()? else { return Ok(None) };
        let mut stereo = Vec::with_capacity(block.len());
        to_stereo(block, channels, &mut stereo);
        self.rate = dec.rate;
        Ok(Some(stereo))
    }

    /// Goes on at another place.
    fn go(&mut self, ms: i64, clip: Option<Arc<Vec<f32>>>) {
        (self.decoded_ms, self.frame, self.away) = (ms, frame_at(ms, self.rate), true);
        self.clip = clip.map(|c| (c, 0));
    }
}

struct Segment {
    item: Item,
    start: u64,
    offset_ms: i64,
    speed: f64,
    levelled: bool,
    /// False when this continues the same listen, such as after a seek.
    fresh: bool,
}

struct Listening {
    item: Item,
    at: i64,
    ms: i64,
    /// Start of the part not yet counted in `ms`.
    from: u64,
}

struct Engine {
    rx: Receiver<Cmd>,
    open_song: OpenSong,
    open_output: OpenOutput,
    on_listened: Box<dyn Fn(Listened) + Send>,
    state: watch::Sender<State>,
    queue: Arc<Mutex<Queue>>,
    shared: Arc<Shared>,
    interrupts: Arc<AtomicUsize>,
    out: Option<(HeapProd<f32>, Box<dyn Output>)>,
    /// Rate the device gave for each rate that was asked for.
    rates: HashMap<u32, u32>,
    current: Option<Track>,
    next: Option<Track>,
    segments: VecDeque<Segment>,
    pushed: u64,
    listening: Option<Listening>,
    error: Option<String>,
    failures: u32,
    running: bool,
    file_rate: u32,
    sound: Arc<Mutex<Sound>>,
    /// End of the last song, which fades out under the current one.
    tail: Vec<f32>,
    tail_at: usize,
    sleep: Option<Sleep>,
    /// Where a restored song goes on once it is played.
    resume: Option<(u64, i64)>,
    cast: Option<remote::Cast>,
    clips: Arc<Mutex<Clips>>,
    looping: Option<Loop>,
    /// Sound to leave out as soon as something is ready after it, as in `Shared`.
    splice: Option<(u64, u64)>,
}

impl Engine {
    fn run(mut self) {
        let mut last_publish = Instant::now();
        loop {
            let playing = !self.shared.paused.load(Relaxed);
            let busy = self.current.is_some() && playing;
            let wait = match self.sleep {
                _ if self.cast.is_some() => Duration::from_millis(100),
                _ if busy => Duration::from_millis(40),
                Some(Sleep::At(t)) => t.saturating_duration_since(Instant::now()),
                _ => Duration::from_secs(3600),
            };
            let mut cmd = match self.rx.recv_timeout(wait) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let mut changed = cmd.is_some();
            while let Some(c) = cmd {
                if self.handle(c) {
                    self.finish_listening();
                    return;
                }
                cmd = self.rx.try_recv().ok();
            }
            if self.cast.is_some() {
                changed |= self.cast_step();
                changed |= self.fall_asleep();
                if changed || last_publish.elapsed() >= Duration::from_millis(250) {
                    self.publish(self.cast_loading());
                    last_publish = Instant::now();
                }
                continue;
            }
            if self.shared.failed.swap(false, AcqRel) {
                self.reopen_output();
                changed = true;
            }
            changed |= self.advance();
            changed |= self.fall_asleep();
            self.fill();
            // Short loops start over many times while the buffer fills.
            changed |= self.looping.is_some() && self.advance();
            changed |= self.finish_queue();
            self.set_running();
            if changed || last_publish.elapsed() >= Duration::from_millis(250) {
                self.publish(false);
                last_publish = Instant::now();
            }
        }
    }

    /// Returns true when the player must stop for good.
    fn handle(&mut self, c: Cmd) -> bool {
        if !matches!(c, Cmd::Wake | Cmd::Sleep(_) | Cmd::RemoteVolume(_) | Cmd::Loop(None)) {
            self.interrupts.fetch_sub(1, SeqCst);
        }
        if matches!(c, Cmd::Load { .. } | Cmd::Restore { .. } | Cmd::Seek(_) | Cmd::Remote(_) | Cmd::Clear) {
            self.looping = None;
        }
        match c {
            Cmd::Quit => return true,
            Cmd::Load { uid, at_ms } => {
                self.failures = 0;
                self.error = None;
                self.start(uid, at_ms, true);
            }
            Cmd::Restore { uid, at_ms } => {
                // Nothing is opened yet, because the server may be away and nobody asked for music.
                let item = { let q = lock(&self.queue); q.find(uid).map(|i| q.items[i].clone()) };
                if let (Some(item), true) = (item, self.segments.is_empty()) {
                    let (speed, levelled) = (self.speed_of(&item), self.gain_of(&item) != 1.0);
                    self.segments.push_back(Segment { item, start: self.pushed, offset_ms: at_ms, speed, levelled, fresh: true });
                    self.resume = Some((uid, at_ms));
                }
            }
            Cmd::Remote(r) => self.switch(r),
            Cmd::RemoteVolume(v) => self.cast_set_volume(v),
            // Speakers cannot repeat a part, so only the jump is left of a loop.
            Cmd::Seek(ms) | Cmd::Loop(Some((ms, _))) if self.cast.is_some() => self.cast_seek(ms),
            Cmd::ReopenOutput | Cmd::Retune | Cmd::Wake if self.cast.is_some() => {}
            Cmd::Seek(ms) => self.seek(ms),
            Cmd::Loop(Some((start, end))) => {
                let Some(item) = self.segments.front().map(|s| s.item.clone()) else { return false };
                // The parts of an audiobook are not music.
                self.looping = (self.speed_of(&item) == 1.0).then(|| Loop { uid: item.uid, start, end, body: Default::default(), whole: false });
                self.seek(start);
            }
            Cmd::Loop(None) => self.leave_loop(),
            Cmd::ReopenOutput => self.reopen_output(),
            Cmd::Retune => {
                self.advance();
                let front = self.segments.front().map(|s| (s.item.clone(), s.speed));
                if let (Some((item, speed)), true) = (front, self.current.is_some())
                    && (speed != self.speed_of(&item) || self.current.as_ref().is_some_and(|t| t.gain != self.gain_of(&item))) {
                        self.start(item.uid, self.position(), false);
                    }
            }
            Cmd::Sleep(s) => self.sleep = s,
            Cmd::Clear => {
                self.count_listening();
                self.finish_listening();
                self.shared.paused.store(true, Relaxed);
                self.cast_clear();
                self.flush();
                self.tail.clear();
                self.segments.clear();
                (self.current, self.next, self.resume, self.error) = (None, None, None, None);
            }
            Cmd::Wake => {
                // Playing again after the end of the queue starts the current song over.
                if self.current.is_none() && !self.shared.paused.load(Relaxed) {
                    let uid = { let q = lock(&self.queue); q.items.get(q.index).map(|i| i.uid) };
                    if let Some(uid) = uid {
                        let at_ms = self.resume.filter(|r| r.0 == uid).map_or(0, |r| r.1);
                        self.start(uid, at_ms, true);
                    }
                }
            }
        }
        false
    }

    fn interrupted(&self) -> bool {
        self.interrupts.load(SeqCst) > 0
    }

    /// Speed is for speech only.
    fn speed_of(&self, item: &Item) -> f64 {
        if item.song.sources[0].audiobook { lock(&self.sound).speed.clamp(0.5, 3.5) } else { 1.0 }
    }

    /// Factor that brings a song to the chosen loudness, but never so far that it clips.
    fn gain_of(&self, item: &Item) -> f32 {
        let Some(level) = lock(&self.sound).level else { return 1.0 };
        let t = item.song.track();
        // Songs of one album keep their differences when they play together.
        let album = {
            let q = lock(&self.queue);
            let i = q.find(item.uid).unwrap_or(q.index);
            let key = item.song.album_key();
            [i.checked_sub(1), Some(i + 1)].into_iter().flatten().filter_map(|j| q.items.get(j)).any(|o| o.uid != item.uid && o.song.album_key() == key)
        };
        // Songs that were not measured yet are treated like common modern recordings.
        let gain = if album { t.album_gain.or(t.gain) } else { t.gain.or(t.album_gain) }.unwrap_or(-7.0);
        let factor = 10f64.powf((gain + 18.0 + level) / 20.0);
        factor.min(1.0 / t.peak.unwrap_or(1.0).max(0.01)) as f32
    }

    /// Stops when the sleep timer says so.
    fn fall_asleep(&mut self) -> bool {
        let now = match self.sleep {
            Some(Sleep::At(t)) => t <= Instant::now(),
            Some(Sleep::Position(ms)) => self.position() >= ms,
            _ => false,
        };
        if now {
            self.sleep = None;
            self.shared.paused.store(true, Relaxed);
        }
        now
    }

    /// What follows the entry `uid`, unless the sleep timer stops before it.
    fn after(&self, uid: u64) -> Option<Item> {
        if self.sleep == Some(Sleep::EndOfTrack) { None } else { lock(&self.queue).after(uid) }
    }

    /// How long the end of a song overlaps the next one, in milliseconds.
    fn fade_ms(&self, t: &Track) -> i64 {
        if t.item.song.sources[0].audiobook {
            return 0;
        }
        ((lock(&self.sound).crossfade * 1000.0) as i64).min(t.item.song.track().duration_ms / 2)
    }

    fn seek(&mut self, ms: i64) {
        if let Some(uid) = self.segments.front().map(|s| s.item.uid)
            && !self.jump(uid, ms) {
                self.start(uid, ms, false);
            }
    }

    fn clip_at(&self, item: &Item, ms: i64, rate: u32) -> Option<Arc<Vec<f32>>> {
        let clips = lock(&self.clips);
        clips.at.get(&ms).filter(|c| clips.song == item.song.key && c.rate == rate).map(|c| c.samples.clone())
    }

    /// Goes to a place that is decoded already, without a gap. Returns false when that is not possible now.
    fn jump(&mut self, uid: u64, ms: i64) -> bool {
        let (Some(t), Some((ring, out))) = (&self.current, &self.out) else { return false };
        let room = ring.vacant_len() / CHANNELS >= out.rate() as usize / 2;
        let ready = t.item.uid == uid && t.stretch.is_none();
        let Some(clip) = self.clip_at(&t.item, ms, t.rate).filter(|_| ready && room && !self.shared.paused.load(Relaxed)) else { return false };
        self.count_listening();
        let t = self.current.as_mut().unwrap();
        t.pending.clear();
        t.at = 0;
        self.splice(0, ms, Some(clip));
        true
    }

    /// Plays the current pass of the loop to its end, and then what follows in the song.
    fn leave_loop(&mut self) {
        let Some(l) = self.looping.take() else { return };
        self.advance();
        let (Some(t), Some((_, out))) = (&mut self.current, &self.out) else { return };
        // Later passes are in the buffer already. An end that comes too soon to catch it is left to the next pass.
        let soon = self.shared.played.load(Acquire) + out.rate() as u64 / 20;
        let Some(from) = self.segments.iter().skip(1).map(|s| s.start).find(|s| *s >= soon) else { return };
        if t.item.uid != l.uid {
            return;
        }
        t.pending.truncate(t.at + from.saturating_sub(self.pushed) as usize * CHANNELS);
        if let Some(x) = &mut self.listening {
            x.ms += from.saturating_sub(x.from) as i64 * 1000 / out.rate() as i64;
        }
        self.splice(from, l.end, None);
    }

    /// Continues the current song at another place. The buffer up to there is left out from the frame `from`.
    fn splice(&mut self, from: u64, ms: i64, clip: Option<Arc<Vec<f32>>>) {
        let (Some(t), Some(front), Some((_, out))) = (&mut self.current, self.segments.front(), &self.out) else { return };
        let to = self.pushed + ((t.pending.len() - t.at) / CHANNELS) as u64;
        t.go(ms, clip);
        t.hold.clear();
        t.ended = false;
        (t.base, t.fed) = (to, 0);
        if t.conv.is_some() {
            t.conv = Converter::new(t.rate, out.rate()).ok();
        }
        self.tail.clear();
        let s = Segment { item: front.item.clone(), start: to, offset_ms: ms, speed: front.speed, levelled: front.levelled, fresh: false };
        self.segments.retain(|s| s.start < from);
        self.segments.push_back(s);
        if let Some(l) = &mut self.listening {
            l.from = to;
        }
        self.splice = Some((from, to));
    }

    /// Lets the sound callback leave out the part between, once there is something to play after it.
    fn join(&mut self, frames: u64) {
        if let Some((from, to)) = self.splice.take_if(|s| self.pushed > s.1 + frames) {
            self.shared.skip_from.store(from, Relaxed);
            self.shared.skip_to.store(to, Release);
        }
    }

    /// Plays the entry `uid` from `at_ms`, dropping whatever was buffered.
    fn start(&mut self, uid: u64, at_ms: i64, fresh: bool) {
        self.count_listening();
        self.resume = None;
        if fresh {
            self.finish_listening();
        }
        let item = {
            let mut q = lock(&self.queue);
            let Some(i) = q.find(uid) else { return };
            q.index = i;
            q.items[i].clone()
        };
        if self.cast.is_some() {
            return self.cast_start(item, at_ms);
        }
        self.flush();
        self.tail.clear();
        self.segments.clear();
        // Reuse the open decoder for a seek, or the song that was opened early.
        let mut dec = None;
        for t in [self.current.take(), self.next.take()].into_iter().flatten() {
            if t.item.uid == uid && dec.is_none() {
                dec = t.dec;
            }
        }
        let (speed, levelled) = (self.speed_of(&item), self.gain_of(&item) != 1.0);
        self.segments.push_back(Segment { item: item.clone(), start: self.pushed, offset_ms: at_ms, speed, levelled, fresh });
        if self.listening.is_none() {
            self.listening = Some(Listening { item: item.clone(), at: now_ms(), ms: 0, from: self.pushed });
        }
        self.publish(true);
        match self.open(item.clone(), dec, at_ms) {
            Ok(t) => {
                self.current = Some(t);
                self.prepare_output();
            }
            Err(_) if self.interrupted() => {}
            Err(e) => self.failed(item, e),
        }
    }

    fn open(&mut self, item: Item, dec: Option<Decoder>, at_ms: i64) -> Result<Track> {
        let had = dec.is_some();
        let mut dec = match dec {
            Some(d) => d,
            None => (self.open_song)(&item.song, self.interrupts.clone())?,
        };
        let clip = self.clip_at(&item, at_ms, dec.rate);
        if clip.is_none() && (had || at_ms > 0) {
            dec.seek(at_ms as f64 / 1000.0)?;
        }
        let mut t = self.track(item, Some(dec), at_ms);
        if clip.is_some() {
            t.go(at_ms, clip);
        }
        Ok(t)
    }

    fn track(&self, item: Item, dec: Option<Decoder>, at_ms: i64) -> Track {
        let (speed, gain) = (self.speed_of(&item), self.gain_of(&item));
        let rate = dec.as_ref().map_or(0, |d| d.rate);
        let frame = frame_at(at_ms, rate);
        Track { item, dec, frame, rate, clip: None, away: false, base: 0, fed: 0, conv: None, stretch: None, speed, gain, hold: VecDeque::new(), pending: vec![], at: 0, ended: false, decoded_ms: at_ms }
    }

    fn failed(&mut self, item: Item, e: anyhow::Error) {
        tracing::warn!("cannot play {}: {e:#}", item.song.key);
        self.error = Some(format!("“{}” could not be played: {}.", item.song.track().title, e.root_cause().to_string().trim_end_matches('.')));
        self.failures += 1;
        self.looping = None;
        let next = lock(&self.queue).after(item.uid).filter(|n| n.uid != item.uid);
        match next {
            Some(n) if self.failures < 5 => self.start(n.uid, 0, true),
            _ => {
                self.current = None;
                self.shared.paused.store(true, Relaxed);
            }
        }
    }

    /// Opens the sound device at the rate of the current song, unless it already fits.
    fn prepare_output(&mut self) {
        let Some(rate) = self.current.as_ref().and_then(|t| t.dec.as_ref()).map(|d| d.rate) else { return };
        let open_rate = self.out.as_ref().map(|o| o.1.rate());
        if open_rate.is_none() || self.rates.get(&rate).copied() != open_rate {
            self.out = None;
            (self.splice, _) = (None, self.shared.skip_to.store(0, SeqCst));
            self.shared.played.store(0, SeqCst);
            self.shared.flushed.store(self.shared.flush.load(SeqCst), SeqCst);
            let moved = self.pushed;
            self.pushed = 0;
            for s in &mut self.segments {
                s.start = s.start.saturating_sub(moved);
            }
            if let Some(l) = &mut self.listening {
                l.from = 0;
            }
            match (self.open_output)(rate, self.shared.clone()) {
                Ok(o) => {
                    self.rates.insert(rate, o.1.rate());
                    self.out = Some(o);
                    self.running = true;
                }
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    self.shared.paused.store(true, Relaxed);
                    self.current = None;
                    return;
                }
            }
        }
        let out_rate = self.out.as_ref().map_or(rate, |o| o.1.rate());
        if let Some(t) = &mut self.current {
            t.conv = if out_rate == rate { None } else { Converter::new(rate, out_rate).ok() };
            t.stretch = (t.speed != 1.0).then(|| Stretch::new(t.speed, out_rate));
            (t.base, t.fed) = (self.pushed, 0);
        }
        self.file_rate = rate;
    }

    fn reopen_output(&mut self) {
        self.advance();
        let at = self.position();
        self.count_listening();
        self.out = None;
        self.rates.clear();
        if let (Some(uid), true) = (self.segments.front().map(|s| s.item.uid), self.current.is_some()) {
            self.start(uid, at, false);
        }
    }

    fn flush(&mut self) {
        let Some((_, out)) = &self.out else { return };
        self.splice = None;
        self.shared.skip_to.store(0, Release);
        let want = self.shared.flush.fetch_add(1, AcqRel) + 1;
        out.set_running(true);
        self.running = true;
        let t = Instant::now();
        while self.shared.flushed.load(Acquire) != want {
            if t.elapsed() > Duration::from_millis(400) {
                self.out = None; // the device stopped answering, so open it again
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.pushed = self.shared.played.load(Acquire);
    }

    /// Moves decoded samples into the buffer until it is full.
    fn fill(&mut self) {
        self.fill_buffer();
        self.join(0);
    }

    fn fill_buffer(&mut self) {
        while !self.interrupted() {
            let (Some(t), Some((ring, out))) = (&mut self.current, &mut self.out) else { return };
            if t.at < t.pending.len() {
                let spare = if self.splice.is_some() { 0 } else { out.rate() as usize * SPARE * CHANNELS };
                let room = ring.vacant_len().saturating_sub(spare) / CHANNELS * CHANNELS;
                let n = room.min(t.pending.len() - t.at);
                ring.push_slice(&t.pending[t.at..t.at + n]);
                t.at += n;
                self.pushed += (n / CHANNELS) as u64;
                let (full, soon) = (t.at < t.pending.len(), out.rate() as u64 / 4);
                self.join(soon);
                if full {
                    self.open_next(false);
                    return;
                }
                continue;
            }
            t.pending.clear();
            t.at = 0;
            if t.ended {
                if !t.hold.is_empty() {
                    if !self.release_hold() {
                        return;
                    }
                    continue;
                }
                if !self.change_track() {
                    return;
                }
                continue;
            }
            // The last read was stopped for a jump. What is prepared plays while the song is opened again.
            if t.dec.is_none() && t.clip.as_ref().is_none_or(|(samples, at)| *at >= samples.len()) {
                match (self.open_song)(&t.item.song, self.interrupts.clone()) {
                    Ok(d) if d.rate == t.rate => (t.dec, t.away) = (Some(d), true),
                    Ok(_) => {
                        // Another copy, such as a small one.
                        let (uid, at) = (t.item.uid, self.position());
                        self.start(uid, at, false);
                        continue;
                    }
                    Err(_) if self.interrupts.load(SeqCst) > 0 => return,
                    Err(e) => {
                        let item = t.item.clone();
                        self.failed(item, e);
                        continue;
                    }
                }
            }
            let mut result = t.read();
            let rate = t.rate.max(1);
            let mut again = false;
            if let (Some(l), Ok(block)) = (self.looping.as_mut().filter(|l| l.uid == t.item.uid), &mut result) {
                let (start, end) = (frame_at(l.start, rate), frame_at(l.end, rate));
                match block {
                    Some(b) => {
                        b.truncate(end.saturating_sub(t.frame) as usize * CHANNELS);
                        if !l.whole && l.end - l.start <= LONGEST_KEPT_LOOP {
                            let body = Arc::make_mut(&mut l.body);
                            if t.frame == start {
                                body.clear();
                            }
                            // Only if nothing is missing, as when the sound device changed halfway.
                            if t.frame == start + (body.len() / CHANNELS) as u64 {
                                body.extend_from_slice(b);
                            }
                        }
                        again = t.frame + (b.len() / CHANNELS) as u64 >= end;
                    }
                    // The song ends inside the loop.
                    None if t.frame > start => {
                        *block = Some(vec![]);
                        again = true;
                    }
                    None => self.looping = None,
                }
            }
            let result = match result {
                Ok(Some(stereo)) => {
                    let frames = (stereo.len() / CHANNELS) as u64;
                    t.decoded_ms += frames as i64 * 1000 / rate as i64;
                    t.frame += frames;
                    t.fed += frames;
                    match &mut t.conv {
                        Some(c) => c.push(&stereo, &mut t.pending),
                        None => {
                            t.pending = stereo;
                            Ok(())
                        }
                    }
                }
                Ok(None) => {
                    t.ended = true;
                    t.conv.as_mut().map_or(Ok(()), |c| c.finish(&mut t.pending))
                }
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                t.dec = None; // a stopped read leaves the decoder in an unknown place
                let item = t.item.clone();
                if self.interrupted() {
                    return;
                }
                self.failed(item, e);
                continue;
            }
            if let (Some(l), true) = (&mut self.looping, again) {
                l.whole |= !l.body.is_empty() && t.frame == frame_at(l.start, rate) + (l.body.len() / CHANNELS) as u64;
                let start = t.base + (t.fed as f64 * out.rate() as f64 / rate as f64).round() as u64;
                self.segments.push_back(Segment { item: t.item.clone(), start, offset_ms: l.start, speed: 1.0, levelled: t.gain != 1.0, fresh: false });
                t.go(l.start, l.whole.then(|| l.body.clone()));
            }
            self.shape();
        }
    }

    /// Applies volume, speed and fades to what was just decoded.
    fn shape(&mut self) {
        let Some(fade_ms) = self.current.as_ref().map(|t| self.fade_ms(t)) else { return };
        let rate = self.out.as_ref().map_or(0, |o| o.1.rate()) as i64;
        let Some(t) = &mut self.current else { return };
        if let Some(s) = &mut t.stretch {
            let input = std::mem::take(&mut t.pending);
            s.push(&input, &mut t.pending);
            if t.ended {
                s.finish(&mut t.pending);
            }
        }
        if t.gain != 1.0 {
            t.pending.iter_mut().for_each(|s| *s *= t.gain);
        }
        if self.tail_at < self.tail.len() {
            let total = self.tail.len() as f32;
            for (s, old) in t.pending.iter_mut().zip(&self.tail[self.tail_at..]) {
                // Both together keep the same power.
                let x = self.tail_at as f32 / total * std::f32::consts::FRAC_PI_2;
                *s = *s * x.sin() + old * x.cos();
                self.tail_at += 1;
            }
            if self.tail_at >= self.tail.len() {
                self.tail = Vec::new();
            }
        }
        // The length in the file's header can be a little wrong, so start two seconds early.
        if fade_ms > 0 && self.looping.is_none() && t.item.song.track().duration_ms - t.decoded_ms < fade_ms + 2000 {
            t.hold.extend(t.pending.drain(..));
            let keep = (fade_ms * rate / 1000) as usize * CHANNELS;
            t.pending.extend(t.hold.drain(..t.hold.len().saturating_sub(keep)));
        }
    }

    /// Fades the end of the song into the next one, or plays it as it is when nothing fits.
    fn release_hold(&mut self) -> bool {
        self.open_next(true);
        if self.interrupted() {
            return false;
        }
        let out_rate = self.out.as_ref().map(|o| o.1.rate());
        let Some(t) = &mut self.current else { return false };
        let fades = self.next.as_ref().is_some_and(|n| {
            let (a, b) = (t.item.song.track(), n.item.song.track());
            // Songs that follow each other on an album often run into each other already.
            let album = t.item.song.album_key() == n.item.song.album_key() && a.disc_no == b.disc_no && a.track_no + 1 == b.track_no;
            let fits = n.dec.as_ref().is_some_and(|d| self.rates.get(&d.rate).copied() == out_rate);
            fits && !album && !n.item.song.sources[0].audiobook
        });
        let hold = Vec::from(std::mem::take(&mut t.hold));
        if fades {
            (self.tail, self.tail_at) = (hold, 0);
        } else {
            t.pending = hold;
        }
        true
    }

    /// Opens the following song early, so that it is ready when this one ends.
    fn open_next(&mut self, now: bool) {
        let Some(t) = &self.current else { return };
        let want = self.after(t.item.uid);
        let ready = self.next.as_ref().map(|n| n.item.uid);
        if ready.is_some() && ready != want.as_ref().map(|w| w.uid) {
            self.next = None; // the queue changed
        }
        let left = t.item.song.track().duration_ms - t.decoded_ms;
        if self.next.is_none() && (now || left < 20_000)
            && let Some(item) = want {
                match self.open(item.clone(), None, 0) {
                    Ok(t) => self.next = Some(t),
                    Err(_) if self.interrupted() => {}
                    // Kept as an empty track, so the failure is handled when its turn comes.
                    Err(_) => self.next = Some(self.track(item, None, 0)),
                }
            }
    }

    /// Continues with the next song. Returns false when there is nothing to push right now.
    fn change_track(&mut self) -> bool {
        self.open_next(true);
        if self.interrupted() {
            return false;
        }
        let Some(next) = &self.next else { return false };
        let Some(rate) = next.dec.as_ref().map(|d| d.rate) else {
            if self.shared.played.load(Acquire) < self.pushed {
                return false; // let the current song finish first
            }
            let item = self.next.take().unwrap().item;
            self.count_listening();
            self.finish_listening();
            self.start(item.uid, 0, true);
            return false;
        };
        let fits = self.rates.get(&rate).copied() == self.out.as_ref().map(|o| o.1.rate());
        if !fits && self.shared.played.load(Acquire) < self.pushed {
            return false; // the device must change its rate, so play out the buffer first
        }
        let next = self.next.take().unwrap();
        self.failures = 0;
        self.segments.push_back(Segment { item: next.item.clone(), start: self.pushed, offset_ms: 0, speed: next.speed, levelled: next.gain != 1.0, fresh: true });
        self.current = Some(next);
        if !fits {
            self.advance();
        }
        self.prepare_output();
        true
    }

    /// Notices when the listener reaches the next song in the buffer.
    fn advance(&mut self) -> bool {
        let played = self.shared.played.load(Acquire);
        let mut changed = false;
        while self.segments.get(1).is_some_and(|s| s.start <= played) {
            let start = self.segments[1].start;
            if let Some(l) = &mut self.listening {
                l.ms += self.out.as_ref().map_or(0, |o| start.saturating_sub(l.from) as i64 * 1000 / o.1.rate() as i64);
                l.from = l.from.max(start);
            }
            self.segments.pop_front();
            let s = &self.segments[0];
            let (item, fresh) = (s.item.clone(), s.fresh);
            if fresh {
                self.finish_listening();
                self.listening = Some(Listening { item: item.clone(), at: now_ms(), ms: 0, from: start });
            }
            let mut q = lock(&self.queue);
            if let Some(i) = q.find(item.uid) {
                q.index = i;
            }
            changed = true;
        }
        changed
    }

    /// Stops when the last song has been heard to its end.
    fn finish_queue(&mut self) -> bool {
        let over = self.current.as_ref().is_some_and(|t| t.ended && t.at >= t.pending.len())
            && self.next.is_none()
            && !self.interrupted()
            && self.shared.played.load(Acquire) >= self.pushed;
        if over {
            self.count_listening();
            self.finish_listening();
            self.current = None;
            self.shared.paused.store(true, Relaxed);
            // After the sleep timer, the next song waits for the morning.
            if self.sleep.take() == Some(Sleep::EndOfTrack)
                && let Some(next) = self.segments.front().and_then(|s| self.after(s.item.uid)) {
                    self.start(next.uid, 0, true);
                }
        }
        over
    }

    fn count_listening(&mut self) {
        let played = self.shared.played.load(Acquire);
        if let (Some(l), Some((_, out))) = (&mut self.listening, &self.out) {
            l.ms += played.saturating_sub(l.from) as i64 * 1000 / out.rate() as i64;
            l.from = played;
        }
    }

    fn finish_listening(&mut self) {
        if let Some(l) = self.listening.take().filter(|l| l.ms >= 1000) {
            (self.on_listened)(Listened { song: l.item.song, at: l.at, ms: l.ms });
        }
    }

    fn set_running(&mut self) {
        let want = !self.shared.paused.load(Relaxed) && self.current.is_some();
        if let Some((_, out)) = &self.out
            && want != self.running {
                out.set_running(want);
                self.running = want;
            }
    }

    fn position(&self) -> i64 {
        if let Some(ms) = self.cast_position() {
            return ms;
        }
        let Some(s) = self.segments.front() else { return 0 };
        let rate = self.out.as_ref().map_or(1, |o| o.1.rate()) as i64;
        s.offset_ms + (self.shared.played.load(Acquire).saturating_sub(s.start) as i64 as f64 * 1000.0 * s.speed) as i64 / rate
    }

    fn publish(&self, loading: bool) {
        let q = lock(&self.queue);
        let current = self.segments.front().map(|s| s.item.clone());
        let duration_ms = current.as_ref().map_or(0, |i| i.song.track().duration_ms);
        self.state.send_replace(State {
            playing: !self.shared.paused.load(Relaxed),
            loading,
            index: q.index,
            queue_len: q.items.len(),
            queue_rev: q.rev,
            position_ms: self.position().min(duration_ms.max(0)),
            duration_ms,
            current,
            shuffle: q.shuffle,
            repeat: q.repeat,
            volume: self.cast_volume().unwrap_or_else(|| f32::from_bits(self.shared.volume.load(Relaxed))),
            remote: self.cast.is_some(),
            file_rate: self.file_rate,
            output_rate: self.out.as_ref().map_or(0, |o| o.1.rate()),
            speed: self.segments.front().map_or(1.0, |s| s.speed),
            levelled: self.segments.front().is_some_and(|s| s.levelled),
            sleep: self.sleep,
            looping: self.looping.as_ref().map(|l| (l.start, l.end)),
            error: self.error.clone(),
        });
    }
}
