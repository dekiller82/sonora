//! Playing on another device of the same person: remote control, and moving the music between devices.
//!
//! While another device is controlled, the interface shows that device's player, and every button goes there.

use super::*;
use crate::library::Track;
use crate::player::Item;
use std::time::Instant;

/// How long a controlled device may be gone before this one lets go of it.
pub(super) const GONE: Duration = Duration::from_secs(20);
/// Most of what is sent about a queue, because servers take messages of at most 256 KB.
const ROOM: usize = 100_000;

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub this: bool,
    /// This device controls it now.
    pub controlled: bool,
    /// It lets the person's other devices control it, and knows how.
    pub controllable: bool,
    pub state: Value,
    pub(super) seen: Instant,
}

/// The player that the interface shows: the one of this device, or of the device it controls.
#[derive(Clone, Debug, Default)]
pub struct View {
    pub state: State,
    /// Name of the controlled device, empty for this one.
    pub device: String,
}

pub(super) struct Control {
    device: String,
    name: String,
    state: Value,
    /// When `state` was true.
    seen: Instant,
    here: bool,
    here_at: Instant,
    queue: Vec<Item>,
    /// Place of the first entry of `queue` in the whole queue there.
    first: usize,
    /// The queue there that `queue` shows, and the one that was asked for.
    token: String,
    asked: Option<(String, Instant)>,
    rev: u64,
    /// Volume that was set here. Late reports of earlier volumes must not move the slider back.
    volume: Option<(f64, Instant)>,
    volume_waits: bool,
    error: Option<String>,
}

pub(super) struct Connect {
    control: Mutex<Option<Control>>,
    /// Counts up when the view has to be made again.
    dirty: watch::Sender<u64>,
    view: watch::Sender<View>,
    /// Keeps apart the queues of several starts of the app.
    boot: String,
    /// Revisions of shown queues never repeat, and never equal those of the player here.
    revs: std::sync::atomic::AtomicU64,
    /// A device that was asked for its music, which may therefore start this player.
    awaited: Mutex<Option<(String, Instant)>>,
}

impl Default for Connect {
    fn default() -> Self {
        Self {
            control: Default::default(),
            dirty: watch::channel(0).0,
            view: watch::channel(View::default()).0,
            boot: random_id(),
            revs: (1 << 40).into(),
            awaited: Default::default(),
        }
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// Stands in for a song of a server that this device does not use.
fn stranger(key: &str, title: &str, artist: &str, duration_ms: i64) -> Arc<Song> {
    let track = Track {
        id: String::new(), library: 0, title: title.into(), artist: artist.into(), album: String::new(), album_artist: artist.into(),
        track_no: 0, disc_no: 0, year: 0, genre: String::new(), duration_ms, codec: String::new(), sample_rate: 0, bit_depth: 0,
        channels: 2, bitrate: 0, lossless: false, gain: None, album_gain: None, art: String::new(), added: 0, size: 0,
        ext: String::new(), peak: None, chapters: vec![], bpm: None, musical_key: String::new(),
    };
    Arc::new(Song { key: key.into(), sources: vec![Source { server: String::new(), track, audiobook: false }] })
}

/// The part of a long list around `index` that fits in one message.
fn window(sizes: &[usize], index: usize) -> std::ops::Range<usize> {
    let index = index.min(sizes.len());
    let (mut from, mut used) = (index, 0);
    while from > 0 && index - from < 50 && used + sizes[from - 1] < ROOM / 4 {
        from -= 1;
        used += sizes[from];
    }
    let mut to = index;
    while to < sizes.len() && to - from < 1000 && used + sizes[to] < ROOM {
        used += sizes[to];
        to += 1;
    }
    from..to
}

impl Control {
    fn known(&self) -> bool {
        self.state["key"].is_string()
    }

    fn position(&self) -> i64 {
        let s = &self.state;
        let ahead = if s["playing"] == true && s["loading"] != true { self.seen.elapsed().as_millis() as f64 * s["speed"].as_f64().unwrap_or(1.0) } else { 0.0 };
        let end = s["durationMs"].as_i64().filter(|d| *d > 0).unwrap_or(i64::MAX);
        (s["positionMs"].as_i64().unwrap_or(0).saturating_add(ahead as i64)).clamp(0, end)
    }

    fn at(&mut self, ms: i64) {
        self.state["positionMs"] = ms.into();
        self.seen = Instant::now();
    }

    /// Shows what a command will do before the device there tells it.
    fn expect(&mut self, c: &Value, rev: impl Fn() -> u64) {
        let uid = c["uid"].as_u64();
        match c["action"].as_str().unwrap_or_default() {
            a @ ("pause" | "resume") => {
                let ms = self.position();
                self.at(ms);
                self.state["playing"] = (a == "resume").into();
            }
            "seek" => self.at(c["positionMs"].as_i64().unwrap_or(0)),
            "volume" => {
                self.state["volume"] = c["volume"].clone();
                self.volume = c["volume"].as_f64().map(|v| (v, Instant::now()));
            }
            "shuffle" => self.state["shuffle"] = c["on"].clone(),
            "repeat" => self.state["repeat"] = c["mode"].clone(),
            "speed" => {
                let ms = self.position();
                self.at(ms);
                self.state["speed"] = c["speed"].clone();
            }
            "remove" => {
                self.queue.retain(|i| Some(i.uid) != uid);
                self.rev = rev();
            }
            "move" => {
                if let (Some(from), Some(to)) = (self.queue.iter().position(|i| Some(i.uid) == uid), c["to"].as_u64()) {
                    let item = self.queue.remove(from);
                    self.queue.insert((to as usize).saturating_sub(self.first).min(self.queue.len()), item);
                    self.rev = rev();
                }
            }
            _ => {}
        }
    }
}

impl Sonora {
    pub fn devices(&self) -> Vec<Device> {
        let controlled = self.connect.control.lock().unwrap().as_ref().map(|c| c.device.clone());
        let mut out: Vec<Device> = vec![];
        for l in self.links.read().unwrap().iter() {
            for d in l.devices.lock().unwrap().iter() {
                if !out.iter().any(|o| o.id == d.id) {
                    out.push(Device { controlled: controlled.as_ref() == Some(&d.id), ..d.clone() });
                }
            }
        }
        out
    }

    fn device(&self, id: &str) -> Result<Device> {
        self.devices().into_iter().find(|d| d.id == id && !d.this).ok_or_else(|| anyhow!("This device is no longer online."))
    }

    /// The player that the interface shows.
    pub fn view(&self) -> watch::Receiver<View> {
        self.connect.view.subscribe()
    }

    /// The queue that belongs to [`Self::view`].
    pub fn shown_queue(&self) -> Vec<Item> {
        match &*self.connect.control.lock().unwrap() {
            Some(c) => c.queue.clone(),
            None => self.player().queue(),
        }
    }

    pub(super) fn refresh(&self) {
        self.connect.dirty.send_modify(|n| *n += 1);
    }

    /// Whether the person's other devices may control this one.
    pub fn controllable(&self) -> bool {
        self.settings.lock().unwrap().controllable
    }

    /// A guest's music is the host's.
    fn obeys(&self) -> bool {
        self.controllable() && !self.is_guest()
    }

    pub fn set_controllable(&self, on: bool) -> Result<()> {
        {
            let mut s = self.settings.lock().unwrap();
            s.controllable = on;
            write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?;
        }
        self.tell_state();
        Ok(())
    }

    pub(super) fn tell_state(&self) {
        let msg = json!({"type": "state", "state": self.state_json()});
        for l in self.links.read().unwrap().iter() {
            let _ = l.outgoing.try_send(msg.clone());
        }
    }

    /// Makes the interface a remote control for another device, or shows this device's own player again.
    pub fn control(&self, device: Option<&str>) -> Result<()> {
        let new = match device {
            Some(id) => {
                ensure!(self.together().is_none(), "Stop listening together first.");
                let d = self.device(id)?;
                ensure!(d.controllable, "{} cannot be controlled. Update Sonora there, and check that it allows control in its Devices list.", d.name);
                // Two songs at once, of which only one can be stopped from here, would be confusing.
                self.player().set_playing(false);
                let now = Instant::now();
                Some(Control {
                    device: d.id, name: d.name, state: d.state, seen: d.seen, here: true, here_at: now, queue: vec![], first: 0,
                    token: String::new(), asked: None, rev: self.next_rev(), volume: None, volume_waits: false, error: None,
                })
            }
            None => None,
        };
        *self.connect.control.lock().unwrap() = new;
        self.refresh();
        self.emit(Event::Devices);
        Ok(())
    }

    fn next_rev(&self) -> u64 {
        self.connect.revs.fetch_add(1, SeqCst)
    }

    pub fn controlling(&self) -> Option<String> {
        self.connect.control.lock().unwrap().as_ref().map(|c| c.device.clone())
    }

    /// Sends a command to another device through a server that both use.
    pub fn send_command(&self, device: &str, command: Value) -> Result<()> {
        for l in self.links.read().unwrap().iter() {
            if l.devices.lock().unwrap().iter().any(|d| d.id == device) {
                l.outgoing.try_send(json!({"type": "command", "to": device, "command": command})).map_err(|_| anyhow!("The connection is busy. Try again."))?;
                return Ok(());
            }
        }
        bail!("This device is no longer online.")
    }

    /// Carries out a button of the player, on the device that is controlled or else here.
    pub fn press(self: &Arc<Self>, c: Value) {
        let to = {
            let mut control = self.connect.control.lock().unwrap();
            let Some(r) = &mut *control else {
                drop(control);
                let on = match c["action"].as_str().unwrap_or_default() {
                    "volume" => None,
                    "pause" => Some(true),
                    "resume" => Some(false),
                    _ => return if self.allowed() { self.act(&c) },
                };
                // A guest can silence only their own device.
                if on.is_none_or(|on| !self.hold(on)) {
                    self.act(&c);
                }
                return;
            };
            r.error = None;
            r.expect(&c, || self.next_rev());
            // A slider moves faster than a connection, so only the last volume of each moment is sent.
            if c["action"] == "volume" {
                if !std::mem::replace(&mut r.volume_waits, true) {
                    let app = Arc::downgrade(self);
                    self.rt.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        let Some(app) = app.upgrade() else { return };
                        let last = app.connect.control.lock().unwrap().as_mut().and_then(|r| {
                            r.volume_waits = false;
                            Some((r.device.clone(), r.volume?.0))
                        });
                        if let Some((device, v)) = last {
                            app.command(&device, json!({"action": "volume", "volume": v}));
                        }
                    });
                }
                None
            } else {
                Some(r.device.clone())
            }
        };
        if let Some(device) = to {
            self.command(&device, c);
        }
        self.refresh();
    }

    fn command(&self, device: &str, c: Value) {
        if let Err(e) = self.send_command(device, c) {
            self.show_error(device, e.to_string());
        }
    }

    fn show_error(&self, device: &str, e: String) {
        if let Some(c) = self.connect.control.lock().unwrap().as_mut().filter(|c| c.device == device) {
            c.error = Some(e);
        }
        self.refresh();
    }

    /// Tells a guest why nothing happens.
    fn allowed(&self) -> bool {
        self.own_choice().map_err(|e| self.note(e.to_string())).is_ok()
    }

    /// Plays songs on the device that is controlled, or else here. See [`Self::play`].
    pub fn start(&self, keys: &[String], index: usize, at_ms: Option<i64>) {
        let (device, shuffle) = match &mut *self.connect.control.lock().unwrap() {
            Some(c) => {
                c.error = None;
                (Some(c.device.clone()), c.state["shuffle"] == true)
            }
            None => (None, false),
        };
        let Some(device) = device else { return if self.allowed() { self.play(keys, index, at_ms) } };
        if index >= keys.len() {
            return;
        }
        let sizes: Vec<_> = keys.iter().map(|k| k.len() + 8).collect();
        let part = window(&sizes, index);
        let (keys, index) = if shuffle && part.len() < keys.len() {
            // A shuffled list must not be only the neighbours of the first song.
            let mut some = keys.to_vec();
            some.swap(0, index);
            use rand::seq::SliceRandom;
            some[1..].shuffle(&mut rand::rng());
            some.truncate(part.len().max(1));
            let mut room = ROOM;
            some.retain(|k| {
                let fits = k.len() + 8 <= room;
                room = room.saturating_sub(k.len() + 8);
                fits
            });
            (some, 0)
        } else {
            (keys[part.clone()].to_vec(), index - part.start)
        };
        self.command(&device, json!({"action": "play", "keys": keys, "index": index, "positionMs": at_ms}));
    }

    pub fn enqueue(self: &Arc<Self>, keys: &[String], next: bool) {
        let sizes: Vec<_> = keys.iter().map(|k| k.len() + 8).collect();
        let part = if self.controlling().is_some() { window(&sizes, 0) } else { 0..keys.len() };
        self.press(json!({"action": "enqueue", "keys": keys[part], "next": next}));
    }

    /// Moves the music that the interface shows to another device, and controls it there.
    pub fn transfer(&self, device: &str) -> Result<()> {
        ensure!(self.together().is_none(), "Stop listening together first.");
        match self.controlling() {
            Some(from) if from != device => self.send_command(&from, json!({"action": "hand_over", "to": device}))?,
            _ => self.hand_over(device)?,
        }
        // An older app can take the music, but not be controlled.
        if self.device(device)?.controllable { self.control(Some(device)) } else { self.control(None) }
    }

    /// Moves what plays on another device to this one.
    pub fn take(&self, device: &str) -> Result<()> {
        self.own_choice()?;
        let d = self.device(device)?;
        ensure!(d.controllable, "{} cannot hand over its music. Update Sonora there, and check that it allows control in its Devices list.", d.name);
        *self.connect.awaited.lock().unwrap() = Some((device.into(), Instant::now()));
        self.send_command(device, json!({"action": "hand_over"}))?;
        self.control(None)
    }

    /// Sends the queue of this player to another device and stops here.
    fn hand_over(&self, device: &str) -> Result<()> {
        let s = self.player().state().borrow().clone();
        let queue = self.player().queue();
        ensure!(s.current.is_some(), "Nothing plays here.");
        let sizes: Vec<_> = queue.iter().map(|i| i.song.key.len() + 16).collect();
        let part = window(&sizes, s.index);
        let keys: Vec<_> = queue[part.clone()].iter().map(|i| &i.song.key).collect();
        // Shuffled or not, the other device has to know the order without shuffle.
        let all = self.player().places();
        let order: Vec<_> = queue[part.clone()].iter().map(|i| (all.get(&i.uid).copied().unwrap_or(u64::MAX), i.uid)).collect();
        let mut sorted = order.clone();
        sorted.sort_unstable();
        let places: Vec<_> = order.iter().map(|p| sorted.partition_point(|x| x < p)).collect();
        self.send_command(device, json!({"action": "play", "keys": keys, "index": s.index.saturating_sub(part.start), "positionMs": s.position_ms,
            "places": places, "shuffle": s.shuffle, "repeat": s.repeat}))?;
        self.player().set_playing(false);
        Ok(())
    }

    /// A command that came through a server from another device of the same person.
    pub(super) fn obey(&self, from: &str, c: &Value) {
        let action = c["action"].as_str().unwrap_or_default();
        let answer = matches!(action, "queue_is" | "refused");
        if answer {
            return self.answered(from, c);
        }
        let awaited = action == "play" && self.connect.awaited.lock().unwrap().take_if(|a| a.0 == from).is_some_and(|a| a.1.elapsed() < GONE);
        if !awaited && !self.obeys() {
            return;
        }
        match action {
            "queue" => {
                if let Err(e) = self.send_command(from, self.queue_json()) {
                    tracing::warn!("cannot send the queue: {e:#}");
                }
            }
            "hand_over" => {
                if let Err(e) = self.hand_over(c["to"].as_str().unwrap_or(from)) {
                    tracing::warn!("cannot hand over: {e:#}");
                }
            }
            "play" => {
                // The music is wanted here now, so the interface shows this player.
                let _ = self.control(None);
                self.emit(Event::Sent);
                if !self.play_sent(c) {
                    let _ = self.send_command(from, json!({"action": "refused"}));
                }
            }
            _ => self.act(c),
        }
    }

    /// Returns false when none of the songs can be played here.
    fn play_sent(&self, c: &Value) -> bool {
        let keys: Vec<String> = serde_json::from_value(c["keys"].clone()).unwrap_or_default();
        let index = c["index"].as_u64().unwrap_or(0) as usize;
        let songs: Vec<_> = keys.iter().enumerate().filter_map(|(i, k)| Some((i, self.song(k).filter(|s| self.is_available(s))?))).collect();
        if songs.is_empty() {
            return false;
        }
        let places: Vec<u32> = serde_json::from_value(c["places"].clone()).unwrap_or_default();
        if places.len() != keys.len() || places.iter().collect::<HashSet<_>>().len() != keys.len() {
            self.play(&keys, index, c["positionMs"].as_i64());
            return true;
        }
        let first = songs.iter().position(|(i, _)| *i >= index).unwrap_or(0);
        let at = c["positionMs"].as_i64().filter(|_| songs[first].0 == index).unwrap_or_else(|| self.saved_position(&songs[first].1));
        let repeat = serde_json::from_value(c["repeat"].clone()).unwrap_or_default();
        self.player().take_over(songs.into_iter().map(|(i, s)| (s, places[i] as u64)).collect(), first, at.max(0), c["shuffle"] == true, repeat);
        true
    }

    /// Carries out a command on this device's own player.
    fn act(&self, c: &Value) {
        let p = self.player();
        let uid = c["uid"].as_u64();
        match c["action"].as_str().unwrap_or_default() {
            "pause" => p.set_playing(false),
            "resume" => p.set_playing(true),
            "next" => p.next(),
            "previous" => p.previous(),
            "seek" => p.seek(c["positionMs"].as_i64().unwrap_or(0)),
            "volume" => p.set_volume(c["volume"].as_f64().unwrap_or(1.0) as f32),
            "shuffle" => p.set_shuffle(c["on"] == true),
            "repeat" => p.set_repeat(serde_json::from_value(c["mode"].clone()).unwrap_or_default()),
            "speed" => {
                let speed = c["speed"].as_f64().unwrap_or(1.0).clamp(0.5, 3.5);
                if let Err(e) = self.set_sound(Sound { speed, ..p.sound() }) {
                    tracing::warn!("cannot save the speed: {e:#}");
                }
            }
            "sleep" => p.set_sleep(c["minutes"].as_u64().map(|m| Sleep::At(Instant::now() + Duration::from_secs(m.min(1440) * 60)))),
            "sleep_at_end" => self.sleep_at_end(),
            "enqueue" => {
                let keys: Vec<String> = serde_json::from_value(c["keys"].clone()).unwrap_or_default();
                p.enqueue(keys.iter().filter_map(|k| self.song(k).filter(|s| self.is_available(s))).collect(), c["next"] == true);
            }
            "remove" => uid.into_iter().for_each(|u| p.remove(u)),
            "jump" => uid.into_iter().for_each(|u| p.jump(u)),
            "move" => uid.into_iter().for_each(|u| p.move_to(u, c["to"].as_u64().unwrap_or(0) as usize)),
            other => tracing::warn!("unknown command {other}"),
        }
    }

    fn token(&self, s: &State) -> String {
        format!("{}-{}", self.connect.boot, s.queue_rev)
    }

    fn queue_json(&self) -> Value {
        let s = self.player().state().borrow().clone();
        let queue = self.player().queue();
        let sizes: Vec<_> = queue.iter().map(|i| i.song.key.len() + i.song.track().title.len() + i.song.track().artist.len() + 40).collect();
        let part = window(&sizes, s.index);
        let songs: Vec<_> = queue[part.clone()].iter().map(|i| json!([i.uid, i.song.key, i.song.track().title, i.song.track().artist])).collect();
        json!({"action": "queue_is", "token": self.token(&s), "first": part.start, "songs": songs})
    }

    /// An answer of the controlled device. Others are not listened to.
    fn answered(&self, from: &str, c: &Value) {
        {
            let mut control = self.connect.control.lock().unwrap();
            let Some(r) = control.as_mut().filter(|r| r.device == from) else { return };
            if c["action"] == "refused" {
                r.error = Some(format!("{} cannot play this. It may not be signed in to the same server.", r.name));
            } else {
                r.queue = c["songs"].as_array().into_iter().flatten().take(2000).filter_map(|i| {
                    let (key, song) = (i[1].as_str()?, i[1].as_str().and_then(|k| self.song(k)));
                    Some(Item { uid: i[0].as_u64()?, song: song.unwrap_or_else(|| stranger(key, &text(&i[2]), &text(&i[3]), 0)) })
                }).collect();
                (r.token, r.first, r.rev) = (text(&c["token"]), c["first"].as_u64().unwrap_or(0) as usize, self.next_rev());
            }
        }
        self.refresh();
    }

    pub(super) fn state_json(&self) -> Value {
        let s = self.player().state().borrow().clone();
        let mut v = json!({"playing": s.playing, "volume": s.volume, "controllable": self.obeys(), "shuffle": s.shuffle, "repeat": s.repeat,
            "queue": self.token(&s), "index": s.index, "queueLen": s.queue_len, "failed": s.error.is_some()});
        if let Some(i) = &s.current {
            let more = json!({"key": i.song.key, "title": i.song.track().title, "artist": i.song.track().artist, "uid": i.uid, "speed": s.speed,
                "positionMs": s.position_ms, "durationMs": s.duration_ms, "at": now_ms(), "loading": s.loading,
                "sleepMs": s.sleep.map(|t| match t { Sleep::At(t) => t.saturating_duration_since(Instant::now()).as_millis() as i64, _ => -1 })});
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        }
        v
    }

    /// What the interface shows while another device is controlled. Asks for the queue there when it changed.
    fn controlled_view(&self) -> Option<View> {
        let id = self.controlling()?;
        let now = self.devices().into_iter().find(|d| d.id == id);
        let mut control = self.connect.control.lock().unwrap();
        let c = control.as_mut().filter(|c| c.device == id)?;
        c.here = now.is_some();
        if let Some(d) = now {
            c.here_at = Instant::now();
            if d.seen > c.seen {
                (c.state, c.seen) = (d.state, d.seen);
                match c.volume {
                    Some((v, at)) if at.elapsed() < Duration::from_secs(1) => c.state["volume"] = v.into(),
                    _ => c.volume = None,
                }
            }
        }
        let gone = c.here_at.elapsed() > GONE;
        let refuses = c.here && c.state["controllable"] != true;
        if gone || refuses {
            let error = if gone { format!("{} is no longer connected.", c.name) } else { format!("{} does not allow control any more.", c.name) };
            *control = None;
            drop(control);
            self.emit(Event::Devices);
            return Some(View { state: State { error: Some(error), ..self.player().state().borrow().clone() }, device: String::new() });
        }
        let s = &c.state;
        let number = |k: &str| s[k].as_i64().unwrap_or(0);
        let (uid, index, len) = (number("uid").max(0) as u64, number("index").max(0) as usize, number("queueLen").max(0) as usize);
        let current = c.known().then(|| {
            let key = text(&s["key"]);
            let song = c.queue.iter().find(|i| i.uid == uid && i.song.key == key).map(|i| i.song.clone()).or_else(|| self.song(&key));
            Item { uid, song: song.unwrap_or_else(|| stranger(&key, &text(&s["title"]), &text(&s["artist"]), number("durationMs"))) }
        });
        let state = State {
            playing: s["playing"] == true, loading: s["loading"] == true, index, queue_len: len, position_ms: c.position(),
            duration_ms: number("durationMs"), shuffle: s["shuffle"] == true, repeat: serde_json::from_value(s["repeat"].clone()).unwrap_or_default(),
            volume: s["volume"].as_f64().unwrap_or(1.0) as f32, speed: s["speed"].as_f64().unwrap_or(1.0),
            sleep: s["sleepMs"].as_i64().map(|ms| if ms < 0 { Sleep::EndOfTrack } else { Sleep::At(c.seen + Duration::from_millis(ms as u64)) }),
            error: c.error.clone().or_else(|| (s["failed"] == true).then(|| format!("{} could not play a song.", c.name))),
            ..State::default()
        };
        // Until the queue comes, and when the song is not in the known part, the song that plays is shown alone.
        let shown = c.queue.iter().any(|i| i.uid == uid);
        if let Some(i) = current.as_ref().filter(|_| !shown) {
            (c.queue, c.first, c.rev) = (vec![i.clone()], index, self.next_rev());
        } else if current.is_none() && !c.queue.is_empty() {
            (c.queue, c.rev) = (vec![], self.next_rev());
        }
        let token = text(&c.state["queue"]);
        let end = c.first + c.queue.len();
        let stale = c.token != token || !shown || (end < len && index + 5 >= end);
        let ask = current.is_some() && c.here && stale && c.asked.as_ref().is_none_or(|(t, at)| *t != token || at.elapsed() > Duration::from_secs(5));
        if ask {
            c.asked = Some((token, Instant::now()));
        }
        let view = View { state: State { current, queue_rev: c.rev, ..state }, device: c.name.clone() };
        drop(control);
        if ask {
            let _ = self.send_command(&id, json!({"action": "queue"}));
        }
        Some(view)
    }
}

/// Keeps [`Sonora::view`] up to date.
pub(super) async fn show(app: Weak<Sonora>) {
    let Some((mut local, mut dirty)) = app.upgrade().map(|a| (a.player().state(), a.connect.dirty.subscribe())) else { return };
    loop {
        let Some(a) = app.upgrade() else { return };
        dirty.borrow_and_update();
        let here = local.borrow_and_update().clone();
        let remote = a.controlled_view();
        let wait = match &remote {
            Some(v) if v.device.is_empty() => Duration::from_millis(250), // it ended, so its message stays for a moment
            Some(v) if v.state.playing => Duration::from_millis(250),
            Some(_) => Duration::from_secs(1),
            None => Duration::from_secs(3600),
        };
        let controls = remote.as_ref().is_some_and(|v| !v.device.is_empty());
        a.connect.view.send_replace(remote.unwrap_or(View { state: here, device: String::new() }));
        drop(a);
        tokio::select! {
            r = local.changed(), if !controls => if r.is_err() { return },
            r = dirty.changed() => if r.is_err() { return },
            _ = tokio::time::sleep(wait) => {}
        }
    }
}
