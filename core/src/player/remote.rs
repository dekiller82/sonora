//! Playback on a speaker in the home. The queue and the controls stay here, and the speaker makes the sound.

use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteStatus {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteState {
    pub status: RemoteStatus,
    pub position_ms: i64,
    /// From 0 to 1, once the speaker has told it.
    pub volume: Option<f32>,
}

/// Songs are named by the `uid` of their queue entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEvent {
    Started(u64),
    Finished(u64),
    /// Something else took over the speaker.
    Stopped,
    Failed(u64, String),
    /// The connection is gone.
    Lost(String),
}

/// A connected speaker. Dropping it stops the sound.
pub trait Remote: Send {
    fn play(&mut self, item: &Item, at_ms: i64) -> Result<()>;
    fn set_next(&mut self, item: Option<&Item>);
    fn set_playing(&mut self, on: bool);
    fn seek(&mut self, ms: i64);
    fn set_volume(&mut self, v: f32);
    fn state(&mut self) -> RemoteState;
    fn event(&mut self) -> Option<RemoteEvent>;
}

pub(super) struct Cast {
    remote: Box<dyn Remote>,
    state: RemoteState,
    /// What the speaker holds now, and what it plays after that.
    loaded: Option<u64>,
    next: Option<u64>,
    /// Where the current song starts once it is sent.
    from_ms: i64,
    /// `play` was called and its first event has not come yet.
    starting: bool,
    playing: bool,
    /// Last command, because the speaker reports the old state for a moment.
    commanded: Instant,
    ticked: Instant,
}

/// How long a speaker may take to follow a command.
const SETTLE: Duration = Duration::from_secs(4);

impl Engine {
    pub(super) fn cast_position(&self) -> Option<i64> {
        self.cast.as_ref().map(|c| if c.loaded.is_some() && !c.starting { c.state.position_ms } else { c.from_ms })
    }

    pub(super) fn cast_volume(&self) -> Option<f32> {
        self.cast.as_ref().map(|c| c.state.volume.unwrap_or(0.0))
    }

    pub(super) fn cast_loading(&self) -> bool {
        self.cast.as_ref().is_some_and(|c| c.loaded.is_some() && (c.starting || c.state.status == RemoteStatus::Loading) && !self.shared.paused.load(Relaxed))
    }

    /// Moves the current song to a speaker, or back to this device.
    pub(super) fn switch(&mut self, to: Option<Box<dyn Remote>>) {
        let at = self.position();
        let uid = self.segments.front().map(|s| s.item.uid);
        self.count_listening();
        self.finish_listening();
        self.flush();
        self.tail.clear();
        (self.current, self.next, self.out, self.running) = (None, None, None, false);
        self.pushed = 0;
        self.shared.played.store(0, SeqCst);
        self.shared.flushed.store(self.shared.flush.load(SeqCst), SeqCst);
        self.rates.clear();
        self.segments.iter_mut().for_each(|s| s.start = 0);
        self.cast = to.map(|remote| {
            let now = Instant::now();
            Cast { remote, state: Default::default(), loaded: None, next: None, from_ms: at, starting: false, playing: false, commanded: now, ticked: now }
        });
        if let Some(uid) = uid {
            self.start(uid, at, false);
        }
    }

    /// Shows the entry `uid` as current and sends it to the speaker, unless playback is paused.
    pub(super) fn cast_start(&mut self, item: Item, at_ms: i64) {
        self.segments.clear();
        self.segments.push_back(Segment { item, start: 0, offset_ms: at_ms, speed: 1.0, levelled: false, fresh: true });
        if let Some(c) = &mut self.cast {
            (c.loaded, c.next, c.from_ms, c.starting) = (None, None, at_ms, false);
            c.ticked = Instant::now();
        }
        self.publish(true);
        self.cast_load();
    }

    fn cast_load(&mut self) {
        let (Some(c), Some(s)) = (&mut self.cast, self.segments.front()) else { return };
        if self.shared.paused.load(Relaxed) || self.interrupts.load(SeqCst) > 0 {
            return;
        }
        let item = s.item.clone();
        match c.remote.play(&item, c.from_ms) {
            Ok(()) => {
                (c.loaded, c.starting, c.playing) = (Some(item.uid), true, true);
                c.commanded = Instant::now();
            }
            Err(e) => self.failed(item, e),
        }
    }

    /// Stops the speaker, because nothing is left to play.
    pub(super) fn cast_clear(&mut self) {
        let Some(c) = &mut self.cast else { return };
        if c.loaded.is_some() {
            c.remote.set_next(None);
            c.remote.set_playing(false);
        }
        (c.loaded, c.next, c.from_ms, c.starting, c.playing) = (None, None, 0, false, false);
    }

    pub(super) fn cast_seek(&mut self, ms: i64) {
        let Some(c) = &mut self.cast else { return };
        if c.loaded.is_some() {
            c.remote.seek(ms);
            c.state.position_ms = ms;
        }
        c.from_ms = ms;
    }

    pub(super) fn cast_set_volume(&mut self, v: f32) {
        if let Some(c) = &mut self.cast {
            c.remote.set_volume(v);
            c.state.volume = Some(v);
        }
    }

    /// Follows the speaker and passes on what changed here. Returns true when there is news.
    pub(super) fn cast_step(&mut self) -> bool {
        let mut changed = false;
        while let Some(e) = self.cast.as_mut().and_then(|c| c.remote.event()) {
            changed = true;
            self.cast_event(e);
        }
        let paused = self.shared.paused.load(Relaxed);
        let Some(c) = &mut self.cast else { return true };
        let before = c.state;
        c.state = c.remote.state();
        if c.state.volume.is_none() || c.commanded.elapsed() < Duration::from_millis(600) {
            c.state.volume = before.volume.or(c.state.volume);
        }
        changed |= before.status != c.state.status || before.volume != c.state.volume;
        let passed = c.ticked.elapsed().as_millis() as i64;
        c.ticked = Instant::now();
        if c.state.status == RemoteStatus::Playing && let Some(l) = &mut self.listening {
            l.ms += passed;
        }
        if c.loaded.is_some() {
            if c.playing == paused {
                c.remote.set_playing(!paused);
                c.playing = !paused;
                c.commanded = Instant::now();
            } else if c.commanded.elapsed() > SETTLE {
                // Someone used the buttons on the speaker itself.
                match c.state.status {
                    RemoteStatus::Paused if !paused => (c.playing, changed) = (false, true),
                    RemoteStatus::Playing if paused => (c.playing, changed) = (true, true),
                    _ => {}
                }
                self.shared.paused.store(!c.playing, Relaxed);
            }
        } else if !paused && !self.segments.is_empty() {
            self.cast_load();
        }
        self.cast_next();
        changed
    }

    /// Keeps the speaker's next song equal to the queue's.
    fn cast_next(&mut self) {
        let Some(uid) = self.cast.as_ref().filter(|c| !c.starting).and_then(|c| c.loaded) else { return };
        let want = self.after(uid);
        let Some(c) = &mut self.cast else { return };
        if c.next != want.as_ref().map(|w| w.uid) {
            c.next = want.as_ref().map(|w| w.uid);
            c.remote.set_next(want.as_ref());
        }
    }

    fn cast_event(&mut self, e: RemoteEvent) {
        let Some(c) = &mut self.cast else { return };
        match e {
            RemoteEvent::Started(uid) => {
                if std::mem::take(&mut c.starting) && c.loaded == Some(uid) {
                    self.failures = 0;
                    if self.listening.is_none() && let Some(s) = self.segments.front() {
                        self.listening = Some(Listening { item: s.item.clone(), at: now_ms(), ms: 0, from: 0 });
                    }
                    return;
                }
                let item = {
                    let mut q = lock(&self.queue);
                    let Some(i) = q.find(uid) else { return };
                    q.index = i;
                    q.items[i].clone()
                };
                (c.loaded, c.next, c.from_ms) = (Some(uid), None, 0);
                self.finish_listening();
                self.listening = Some(Listening { item: item.clone(), at: now_ms(), ms: 0, from: 0 });
                self.segments.clear();
                self.segments.push_back(Segment { item, start: 0, offset_ms: 0, speed: 1.0, levelled: false, fresh: true });
            }
            RemoteEvent::Finished(uid) if c.loaded == Some(uid) && c.next.is_none() => {
                (c.loaded, c.from_ms) = (None, 0);
                self.shared.paused.store(true, Relaxed);
                self.finish_listening();
                if self.sleep.take() == Some(Sleep::EndOfTrack) && let Some(next) = self.after(uid) {
                    self.start(next.uid, 0, true);
                }
            }
            RemoteEvent::Finished(_) => {}
            RemoteEvent::Stopped => {
                (c.loaded, c.from_ms) = (None, c.state.position_ms);
                self.shared.paused.store(true, Relaxed);
            }
            RemoteEvent::Failed(uid, message) => {
                tracing::warn!("speaker: {message}");
                let item = { let q = lock(&self.queue); q.find(uid).map(|i| q.items[i].clone()) };
                if c.loaded == Some(uid) {
                    c.loaded = None;
                    if let Some(item) = item {
                        self.failed(item, anyhow::anyhow!(message));
                    }
                }
            }
            RemoteEvent::Lost(message) => {
                // Not on to this device at once, which could be loud in the wrong place.
                self.shared.paused.store(true, Relaxed);
                self.switch(None);
                self.error = Some(message);
            }
        }
    }
}
