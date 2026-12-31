//! Plays real files into a captured output and compares every sample.

use sonora_core::library::{Song, Source, Track};
use sonora_core::output::{Feed, Output, Shared, ring};
use sonora_core::player::{Clips, Item, Listened, Player, Remote, RemoteEvent, RemoteState, RemoteStatus, Repeat, Sleep, Sound, State, clip};
use sonora_media::{Decoder, source::MediaSource};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn audio(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio").join(name)
}

fn decode(name: &str) -> Vec<f32> {
    let ext = name.rsplit('.').next().unwrap();
    let mut d = Decoder::open(Box::new(std::fs::File::open(audio(name)).unwrap()), ext).unwrap();
    let mut out = vec![];
    while let Some(b) = d.next().unwrap() {
        out.extend_from_slice(b);
    }
    out
}

fn song(file: &str) -> Arc<Song> {
    let track = Track {
        id: file.into(), library: 1, title: file.into(), artist: "x".into(), album: "x".into(), album_artist: "x".into(), track_no: 1,
        disc_no: 1, year: 0, genre: String::new(), duration_ms: 1000, codec: String::new(), sample_rate: 44100, bit_depth: 16, channels: 2,
        bitrate: 0, lossless: true, gain: None, album_gain: None, art: String::new(), added: 0, size: 0, ext: String::new(), peak: None, chapters: vec![], cues: vec![],
    };
    Arc::new(Song { key: file.into(), sources: vec![Source { server: "s".into(), track, audiobook: false }] })
}

struct FakeDevice {
    rate: u32,
    running: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
}
impl Output for FakeDevice {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn set_running(&self, on: bool) {
        self.running.store(on, SeqCst);
    }
}
impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.gone.store(true, SeqCst);
    }
}

struct Rig {
    player: Player,
    heard: Arc<Mutex<Vec<f32>>>,
    listened: Arc<Mutex<Vec<(String, i64)>>>,
    opened: Arc<Mutex<Vec<u32>>>,
}

/// `only_rate` acts like a device that supports a single sample rate. It runs about ten times faster than real time.
fn rig(only_rate: Option<u32>) -> Rig {
    rig_with(only_rate, |f, _| Box::new(f))
}

fn rig_with(only_rate: Option<u32>, source: fn(std::fs::File, Arc<AtomicUsize>) -> Box<dyn MediaSource>) -> Rig {
    let (heard, listened, opened) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (h, l, o) = (heard.clone(), listened.clone(), opened.clone());
    let player = Player::new(
        Box::new(move |s, cancel| {
            let name = &s.key;
            Decoder::open(source(std::fs::File::open(audio(name))?, cancel), name.rsplit('.').next().unwrap())
        }),
        Box::new(move |want, shared: Arc<Shared>| {
            let rate = only_rate.unwrap_or(want);
            o.lock().unwrap().push(rate);
            let (prod, mut feed): (_, Feed) = ring(rate, shared);
            let (running, gone) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
            let (r, g, h) = (running.clone(), gone.clone(), h.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0f32; rate as usize / 100 * 2];
                while !g.load(SeqCst) {
                    if r.load(SeqCst) {
                        let n = feed.fill(&mut buf);
                        h.lock().unwrap().extend_from_slice(&buf[..n]);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            Ok((prod, Box::new(FakeDevice { rate, running, gone }) as Box<dyn Output>))
        }),
        Box::new(move |x: Listened| l.lock().unwrap().push((x.song.key.clone(), x.ms))),
    );
    Rig { player, heard, listened, opened }
}

fn wait(p: &Player, what: &str, ok: impl Fn(&State) -> bool) -> State {
    let t = Instant::now();
    loop {
        let s = p.state().borrow().clone();
        if ok(&s) {
            return s;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}: {s:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn play_to_end(r: &Rig, files: &[&str]) -> Vec<f32> {
    r.player.play(files.iter().map(|f| song(f)).collect(), 0, 0);
    wait(&r.player, "start", |s| s.playing && !s.loading);
    wait(&r.player, "end", |s| !s.playing);
    r.heard.lock().unwrap().clone()
}

#[test]
fn lossless_files_play_bit_exact_and_without_gap() {
    let whole = [decode("a.flac"), decode("b.flac")].concat();
    assert_eq!(whole.len(), 2 * 2 * 44100);
    for files in [["a.flac", "b.flac"], ["a.m4a", "b.m4a"], ["a.flac", "b.m4a"]] {
        let r = rig(None);
        assert!(play_to_end(&r, &files) == whole, "{files:?} differs from the source");
        assert_eq!(*r.opened.lock().unwrap(), [44100], "the device must open once, at the rate of the file");
    }
}

#[test]
fn lossy_files_have_no_padding_at_the_joins() {
    for ext in ["mp3", "opus"] {
        let r = rig(None);
        let n = play_to_end(&r, &[&format!("a.{ext}"), &format!("b.{ext}")]).len() / 2;
        let rate = r.opened.lock().unwrap()[0] as usize;
        assert!(n.abs_diff(rate * 2) <= 2, "{ext}: {n} frames at {rate}");
    }
}

#[test]
fn seeking_lands_on_the_exact_sample() {
    for name in ["a.flac", "a.m4a", "a.mp3", "a.opus"] {
        let all = decode(name);
        let mut d = Decoder::open(Box::new(std::fs::File::open(audio(name)).unwrap()), name.rsplit('.').next().unwrap()).unwrap();
        for ms in [500, 100, 900, 0] {
            d.seek(ms as f64 / 1000.0).unwrap();
            let rate = d.rate as usize;
            let got = d.next().unwrap().unwrap().to_vec();
            let at = ms * rate / 1000 * 2;
            let n = got.len().min(200);
            let diff = got[..n].iter().zip(&all[at..at + n]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            let limit = if name.ends_with("flac") || name.ends_with("m4a") { 0.0 } else { 0.03 };
            assert!(diff <= limit, "{name} at {ms} ms is off by {diff}");
        }
    }
}

#[test]
fn a_device_with_another_rate_gets_converted_sound_of_the_right_length() {
    let r = rig(Some(48000));
    let heard = play_to_end(&r, &["a.flac", "b.flac"]);
    assert_eq!(heard.len() / 2, 96000);
    // No click where the songs meet: neighbouring samples stay close.
    let mid = &heard[2 * 47800..2 * 48200];
    let jump = mid.chunks(2).zip(mid[2..].chunks(2)).map(|(a, b)| (a[0] - b[0]).abs()).fold(0.0, f32::max);
    assert!(jump < 0.12, "jump of {jump}");
}

#[test]
fn controls_and_statistics() {
    let r = rig(None);
    let p = &r.player;
    p.play(["a.flac", "missing.flac", "b.flac"].map(song).to_vec(), 0, 0);
    p.set_playing(false);
    wait(p, "pause", |s| !s.playing && !s.loading && s.current.is_some());
    p.seek(600);
    let s = wait(p, "seek", |s| s.position_ms == 600);
    assert_eq!((s.file_rate, s.output_rate), (44100, 44100));
    p.next();
    // A file that cannot be opened is skipped and reported.
    let s = wait(p, "skip", |s| s.index == 2);
    assert!(s.error.unwrap().contains("missing.flac"));
    p.previous();
    wait(p, "previous", |s| s.index != 1 || s.error.is_some());
    let r = rig(None);
    r.player.set_repeat(Repeat::One);
    r.player.play(vec![song("a.flac"), song("b.flac")], 0, 0);
    let t = Instant::now();
    while r.listened.lock().unwrap().len() < 2 && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(r.listened.lock().unwrap()[..2], [("a.flac".to_string(), 1000), ("a.flac".to_string(), 1000)]);
}

#[test]
fn queue_edits_keep_the_current_song() {
    let r = rig(None);
    let p = &r.player;
    p.play((0..20).map(|_| song("a.flac")).collect(), 5, 0);
    p.set_playing(false);
    let s = wait(p, "load", |s| !s.playing && !s.loading && s.current.is_some());
    let now = s.current.unwrap().uid;
    p.set_shuffle(true);
    assert_eq!(p.queue()[0].uid, now);
    p.set_shuffle(false);
    assert_eq!(p.queue()[5].uid, now);
    p.enqueue(vec![song("b.flac")], true);
    assert_eq!(p.queue()[6].song.key, "b.flac");
    p.move_to(p.queue()[6].uid, 0);
    p.remove(p.queue()[1].uid);
    let s = wait(p, "index", |s| s.queue_len == 20);
    assert_eq!(p.queue()[s.index].uid, now);
}

fn changed(file: &str, f: impl Fn(&mut Source)) -> Arc<Song> {
    let mut s = (*song(file)).clone();
    f(&mut s.sources[0]);
    Arc::new(s)
}

fn play_songs(r: &Rig, songs: Vec<Arc<Song>>) -> Vec<f32> {
    r.player.play(songs, 0, 0);
    wait(&r.player, "start", |s| s.playing && !s.loading);
    wait(&r.player, "end", |s| !s.playing);
    r.heard.lock().unwrap().clone()
}

#[test]
fn songs_fade_into_each_other() {
    let (a, b) = (decode("a.flac"), decode("b.flac"));
    let r = rig(None);
    r.player.set_sound(Sound { crossfade: 0.3, ..Default::default() });
    let other = |s: &mut Source| s.track.album = "y".into();
    let heard = play_songs(&r, vec![song("a.flac"), changed("b.flac", other)]);
    let fade = 44100 * 3 / 10 * 2;
    assert_eq!(heard.len(), a.len() + b.len() - fade);
    let start = a.len() - fade;
    assert!(heard[..start] == a[..start] && heard[a.len()..] == b[fade..], "only the overlap may change");
    let mid = start + fade / 2;
    let half = std::f32::consts::FRAC_1_SQRT_2;
    assert!((heard[mid] - (a[mid] * half + b[fade / 2] * half)).abs() < 0.001);
    // Songs that follow each other on an album stay untouched.
    let r = rig(None);
    r.player.set_sound(Sound { crossfade: 0.3, ..Default::default() });
    let heard = play_songs(&r, vec![song("a.flac"), changed("b.flac", |s| s.track.track_no = 2)]);
    assert!(heard == [a, b].concat());
}

#[test]
fn volume_is_levelled_without_clipping() {
    let a = decode("a.flac");
    let level = |gain, peak, target| {
        let r = rig(None);
        r.player.set_sound(Sound { level: Some(target), ..Default::default() });
        let heard = play_songs(&r, vec![changed("a.flac", |s| (s.track.gain, s.track.peak) = (Some(gain), Some(peak)))]);
        assert_eq!(heard.len(), a.len());
        heard[20_001] / a[20_001]
    };
    assert!((level(-10.0, 1.0, -14.0) - 10f32.powf(-6.0 / 20.0)).abs() < 0.001);
    assert!((level(10.0, 0.5, -14.0) - 2.0).abs() < 0.001);
}

#[test]
fn audiobooks_play_at_another_speed_and_keep_their_position() {
    let r = rig(None);
    r.player.set_sound(Sound { speed: 2.0, ..Default::default() });
    let heard = play_songs(&r, vec![changed("a.flac", |s| s.audiobook = true)]);
    assert!((heard.len() as f64 / 44100.0 - 1.0).abs() < 0.1, "{}", heard.len());
    assert!(r.player.state().borrow().position_ms > 900);
    let music = rig(None);
    music.player.set_sound(Sound { speed: 2.0, ..Default::default() });
    assert!(play_songs(&music, vec![song("a.flac")]) == decode("a.flac"));
}

#[test]
fn sleep_timer_stops_and_the_next_song_waits() {
    let r = rig(None);
    r.player.set_playing(false);
    r.player.set_sleep(Some(Sleep::EndOfTrack));
    r.player.play(vec![song("a.flac"), song("b.flac")], 0, 0);
    let s = wait(&r.player, "sleep", |s| !s.playing && !s.loading && s.index == 1);
    assert_eq!((s.position_ms, s.sleep), (0, None));
    assert!(*r.heard.lock().unwrap() == decode("a.flac"));
    r.player.set_playing(true);
    wait(&r.player, "start", |s| s.playing);
    wait(&r.player, "end", |s| !s.playing);
    assert!(*r.heard.lock().unwrap() == [decode("a.flac"), decode("b.flac")].concat());

    let r = rig(None);
    r.player.set_sleep(Some(Sleep::At(Instant::now() + Duration::from_millis(40))));
    r.player.play(vec![song("a.flac"); 50], 0, 0);
    wait(&r.player, "sleep", |s| s.playing);
    let s = wait(&r.player, "sleep", |s| !s.playing);
    assert!(s.current.is_some() && s.index < 40);
}

/// A speaker that plays a song in 300 ms and does what it is told.
struct FakeSpeaker {
    log: Arc<Mutex<Vec<String>>>,
    events: std::collections::VecDeque<RemoteEvent>,
    now: Option<(u64, i64, Instant)>,
    next: Option<u64>,
    paused: bool,
    lose: Arc<AtomicBool>,
}
impl FakeSpeaker {
    fn say(&self, s: impl Into<String>) {
        self.log.lock().unwrap().push(s.into());
    }
}
impl Remote for FakeSpeaker {
    fn play(&mut self, item: &Item, at_ms: i64) -> anyhow::Result<()> {
        self.say(format!("play {} {at_ms}", item.song.key));
        (self.now, self.next, self.paused) = (Some((item.uid, at_ms, Instant::now())), None, false);
        self.events.push_back(RemoteEvent::Started(item.uid));
        Ok(())
    }
    fn set_next(&mut self, item: Option<&Item>) {
        self.next = item.map(|i| i.uid);
    }
    fn set_playing(&mut self, on: bool) {
        self.say(if on { "resume" } else { "pause" });
        self.paused = !on;
    }
    fn seek(&mut self, ms: i64) {
        self.say(format!("seek {ms}"));
    }
    fn set_volume(&mut self, v: f32) {
        self.say(format!("volume {v}"));
    }
    fn state(&mut self) -> RemoteState {
        let status = if self.now.is_none() { RemoteStatus::Idle } else if self.paused { RemoteStatus::Paused } else { RemoteStatus::Playing };
        RemoteState { status, position_ms: self.now.map_or(0, |n| n.1 + n.2.elapsed().as_millis() as i64), volume: Some(0.3) }
    }
    fn event(&mut self) -> Option<RemoteEvent> {
        if self.lose.swap(false, SeqCst) {
            return Some(RemoteEvent::Lost("gone".into()));
        }
        if let Some((uid, _, t)) = self.now && !self.paused && t.elapsed() > Duration::from_millis(1300) {
            self.events.push_back(RemoteEvent::Finished(uid));
            self.now = self.next.take().map(|n| (n, 0, Instant::now()));
            self.events.extend(self.now.map(|n| RemoteEvent::Started(n.0)));
        }
        self.events.pop_front()
    }
}

#[test]
fn a_speaker_takes_over_and_gives_back() {
    let r = rig(None);
    let (log, lose) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicBool::new(false)));
    let speaker = || Box::new(FakeSpeaker { log: log.clone(), events: Default::default(), now: None, next: None, paused: false, lose: lose.clone() });
    r.player.play(vec![song("a.flac"), song("b.flac"), song("a.mp3")], 0, 200);
    r.player.set_playing(false);
    wait(&r.player, "pause", |s| !s.playing && !s.loading && s.current.is_some());
    let before = r.heard.lock().unwrap().len();
    r.player.set_remote(Some(speaker()));
    wait(&r.player, "speaker", |s| s.remote && s.volume == 0.3);
    assert!(log.lock().unwrap().is_empty(), "nothing plays while paused");
    r.player.set_volume(0.5);
    r.player.set_playing(true);
    wait(&r.player, "next song", |s| s.index == 1 && s.playing);
    r.player.jump(r.player.queue()[2].uid);
    wait(&r.player, "jump", |s| s.index == 2 && s.position_ms > 100 && !s.loading);
    assert_eq!(r.heard.lock().unwrap().len(), before, "this device stays silent");
    // Losing the speaker pauses here, at the same place.
    lose.store(true, SeqCst);
    let s = wait(&r.player, "back here", |s| !s.remote && !s.loading && s.current.is_some());
    assert!(!s.playing && s.index == 2 && s.position_ms > 100 && s.error.as_deref() == Some("gone"), "{s:?}");
    r.player.set_playing(true);
    wait(&r.player, "sound", |s| s.playing);
    wait(&r.player, "end", |s| !s.playing);
    assert!(r.heard.lock().unwrap().len() > before);
    let log = log.lock().unwrap().clone();
    assert!(log[0] == "volume 0.5" && log[1].starts_with("play a.flac") && log[2] == "play a.mp3 0", "{log:?}");
    assert!(r.listened.lock().unwrap().iter().any(|l| l.0 == "a.flac" && l.1 > 1000));
}

#[test]
fn an_earlier_queue_comes_back_silently() {
    let r = rig(None);
    let songs = vec![(song("b.flac"), 1), (song("a.flac"), 0), (song("a.mp3"), 2)];
    r.player.restore(songs, 1, 400, true, Repeat::Off);
    let s = wait(&r.player, "the song", |s| s.current.is_some());
    assert!(!s.playing && s.index == 1 && s.position_ms == 400 && s.shuffle && s.queue_len == 3, "{s:?}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(r.opened.lock().unwrap().is_empty() && r.heard.lock().unwrap().is_empty());
    r.player.set_shuffle(false);
    assert_eq!(r.player.queue().iter().map(|i| i.song.key.clone()).collect::<Vec<_>>(), ["a.flac", "b.flac", "a.mp3"]);
    r.player.set_playing(true);
    let s = wait(&r.player, "playing", |s| s.playing && !s.loading);
    assert!(s.position_ms >= 400 && s.current.unwrap().song.key == "a.flac");
    wait(&r.player, "next song", |s| s.index == 1);
}

#[test]
fn songs_that_are_gone_leave_the_queue() {
    let r = rig(None);
    let named = |n: &str| changed("a.flac", |s| s.track.title = n.into());
    let titles = || r.player.queue().iter().map(|i| i.song.track().title.clone()).collect::<Vec<_>>();
    r.player.play(["one", "two", "three", "four"].map(named).to_vec(), 1, 0);
    wait(&r.player, "two", |s| s.playing && !s.loading && s.current.is_some());
    r.player.retain(|s| s.track().title != "one");
    let s = wait(&r.player, "the same song", |s| s.queue_len == 3);
    assert_eq!((s.index, s.current.unwrap().song.track().title.as_str()), (0, "two"));
    r.player.retain(|s| s.track().title == "four");
    wait(&r.player, "the song that is left", |s| s.current.as_ref().is_some_and(|i| i.song.track().title == "four"));
    assert_eq!(titles(), ["four"]);
    r.player.retain(|_| false);
    let s = wait(&r.player, "nothing", |s| s.current.is_none());
    assert!(!s.playing && titles().is_empty());
}

/// A long song in which every sample tells its own place: the left one is the number of the frame.
struct Numbered(PathBuf);

impl Numbered {
    fn new(seconds: u32) -> Self {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("sonora-numbered-{}-{}.wav", std::process::id(), COUNT.fetch_add(1, SeqCst)));
        let frames = seconds * 44100;
        let mut b = [b"RIFF", &(36 + frames * 6).to_le_bytes()[..], b"WAVEfmt ", &16u32.to_le_bytes(), &[1, 0, 2, 0]].concat();
        b.extend([&44100u32.to_le_bytes()[..], &(44100u32 * 6).to_le_bytes(), &[6, 0, 24, 0], b"data", &(frames * 6).to_le_bytes()].concat());
        (0..frames).for_each(|i| b.extend([&i.to_le_bytes()[..3], &[0; 3]].concat()));
        std::fs::write(&path, b).unwrap();
        Self(path)
    }
    fn song(&self, seconds: i64) -> Arc<Song> {
        changed(self.0.to_str().unwrap(), |s| s.track.duration_ms = seconds * 1000)
    }
    fn prepare(&self, p: &Player, places: &[i64]) {
        let mut d = Decoder::open(Box::new(std::fs::File::open(&self.0).unwrap()), "wav").unwrap();
        let key = self.0.to_str().unwrap();
        p.set_clips(Clips { song: key.into(), at: Default::default() });
        places.iter().for_each(|ms| p.add_clip(key, *ms, clip(&mut d, *ms, 1.5).unwrap()));
    }
}

impl Drop for Numbered {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The stretches of the song that were heard, as first and last frame.
fn stretches(heard: &[f32]) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = vec![];
    for f in heard.iter().step_by(2).map(|s| (s * 8_388_608.0) as i64) {
        match out.last_mut() {
            Some(l) if l.1 + 1 == f => l.1 = f,
            _ => out.push((f, f)),
        }
    }
    out
}

/// Leaves out the few frames in which a jump blends.
fn long(s: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    s.into_iter().filter(|x| x.1 - x.0 > 130).collect()
}

fn at(ms: i64) -> i64 {
    ms * 44100 / 1000
}

#[test]
fn a_prepared_jump_has_no_gap_and_goes_on_exactly() {
    let (r, file) = (rig(None), Numbered::new(30));
    file.prepare(&r.player, &[20_000, 10_000]);
    r.player.play(vec![file.song(30)], 0, 0);
    wait(&r.player, "sound", |s| s.position_ms > 1000);
    let mut slowest = Duration::ZERO;
    for ms in [20_000, 10_000, 20_000] {
        let t = Instant::now();
        r.player.seek(ms);
        let there = at(ms)..at(ms + 5000);
        while !r.heard.lock().unwrap().iter().rev().nth(1).is_some_and(|s| there.contains(&((s * 8_388_608.0) as i64))) {
            assert!(t.elapsed() < Duration::from_secs(5));
        }
        slowest = slowest.max(t.elapsed());
        // Past the end of what was prepared.
        wait(&r.player, "the place", |s| s.position_ms > ms + 4000 && s.position_ms < ms + 8000);
    }
    println!("a jump took {slowest:?} at most, with a device that asks every millisecond");
    r.player.set_playing(false);
    let heard = r.heard.lock().unwrap().clone();
    let parts = long(stretches(&heard));
    assert_eq!(parts.len(), 4, "{parts:?}");
    assert_eq!(parts[0].0, 0);
    for (p, ms) in parts[1..].iter().zip([20_000, 10_000, 20_000]) {
        assert!((at(ms)..at(ms) + 128 + 1).contains(&p.0) && p.1 > at(ms + 4000), "{parts:?}");
    }
    r.player.play(vec![song("a.flac")], 0, 0);
    wait(&r.player, "the statistics", |_| !r.listened.lock().unwrap().is_empty());
    let (ms, want) = (r.listened.lock().unwrap()[0].1, heard.len() as i64 / 2 * 1000 / 44100);
    assert!((ms - want).abs() < 60, "{ms} ms counted, {want} ms heard");
}

#[test]
fn loops_repeat_exactly_until_they_are_left() {
    for (prepared, (start, end)) in [(true, (10_000, 10_345)), (false, (10_000, 10_345)), (true, (5_000, 9_000)), (true, (12_000, 12_020))] {
        let (r, file) = (rig(None), Numbered::new(30));
        if prepared {
            file.prepare(&r.player, &[start]);
        }
        r.player.play(vec![file.song(30), song("a.flac")], 0, 0);
        wait(&r.player, "sound", |s| s.position_ms > 500);
        r.player.set_loop(Some((start, end)));
        wait(&r.player, "the loop", |s| s.looping == Some((start, end)) && s.position_ms >= start);
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(1000) {
            let ms = r.player.state().borrow().position_ms;
            assert!((start..=end + 150).contains(&ms), "{ms}");
            std::thread::sleep(Duration::from_millis(3));
        }
        let before = r.heard.lock().unwrap().len();
        r.player.set_loop(None);
        wait(&r.player, "what follows", |s| s.looping.is_none() && s.position_ms > end + 5000);
        r.player.set_playing(false);
        let heard = r.heard.lock().unwrap().clone();
        let (first, last) = (at(start), (end * 441 + 5) / 10);
        let parts = long(stretches(&heard));
        let (n, parts) = (parts.len() - 1, &parts[1..]);
        assert!(n >= 3, "{parts:?}");
        // On a busy computer the cut can come too late for the end of the pass, and then it blends.
        let late = parts[n - 1].0 > last;
        assert!(parts[1..n - late as usize].iter().all(|p| p.0 == first), "{parts:?}");
        assert!(parts[..n - 1 - late as usize].iter().all(|p| p.1 == last - 1), "{parts:?}");
        assert!(!late || parts[n - 1].0 <= last + 128, "{parts:?}");
        // The last pass runs on into the rest of the song, not three seconds of buffer later.
        assert!(parts[n - 1].1 > at(end + 5000));
        let left = heard[..before].len() as i64 / 2;
        let gone_on = heard.iter().step_by(2).position(|s| (last..last + 200).contains(&((s * 8_388_608.0) as i64))).unwrap() as i64;
        assert!(gone_on - left <= last - first + at(700), "left the loop {} frames late", gone_on - left);
    }
}

#[test]
fn loops_work_at_the_end_of_a_song_and_on_other_devices() {
    let (r, file) = (rig(None), Numbered::new(4));
    r.player.play(vec![file.song(4), song("a.flac")], 0, 0);
    r.player.set_loop(Some((3_500, 4_200)));
    wait(&r.player, "three passes", |_| stretches(&r.heard.lock().unwrap()).iter().filter(|s| **s == (at(3_500), at(4_000) - 1)).count() >= 3);
    assert_eq!(r.player.state().borrow().index, 0);
    r.player.set_loop(None);
    wait(&r.player, "the next song", |s| s.index == 1);

    // Behind the end there is nothing to repeat.
    r.player.play(vec![file.song(4), song("a.flac")], 0, 0);
    r.player.set_loop(Some((5_000, 6_000)));
    wait(&r.player, "the next song", |s| s.index == 1 && s.looping.is_none());

    // With another rate, and across a change of the device.
    let r = rig(Some(48000));
    r.player.play(vec![Numbered::new(30).song(30)], 0, 0);
    let file = Numbered::new(30);
    file.prepare(&r.player, &[10_000]);
    r.player.play(vec![file.song(30)], 0, 0);
    wait(&r.player, "sound", |s| s.position_ms > 300);
    r.player.set_loop(Some((10_000, 10_500)));
    for step in 0..2 {
        wait(&r.player, "the loop", |s| (10_000..10_500).contains(&s.position_ms));
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(500) {
            let ms = r.player.state().borrow().position_ms;
            assert!((9_999..=10_650).contains(&ms), "{ms}"); // the pretend device runs on while the player looks
            std::thread::sleep(Duration::from_millis(3));
        }
        if step == 0 {
            r.player.output_changed();
        }
    }
    r.player.set_loop(None);
    wait(&r.player, "what follows", |s| s.position_ms > 12_000 && s.looping.is_none());
    // A choice of another place ends a loop.
    r.player.set_loop(Some((10_000, 10_500)));
    wait(&r.player, "the loop", |s| s.looping.is_some());
    r.player.seek(20_000);
    wait(&r.player, "the place", |s| s.position_ms > 20_500 && s.looping.is_none());
}

/// Each new place in the file takes a while, as from a server far away, unless the player gives up.
struct Slow {
    file: std::fs::File,
    cancel: Arc<AtomicUsize>,
    moved: bool,
}

impl std::io::Read for Slow {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        for _ in 0..if self.moved { 60 } else { 0 } {
            std::thread::sleep(Duration::from_millis(1));
            if self.cancel.load(SeqCst) > 0 {
                return Err(std::io::Error::other("cancelled"));
            }
        }
        self.moved = false;
        self.file.read(b)
    }
}

impl std::io::Seek for Slow {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.moved = true;
        self.file.seek(to)
    }
}

impl MediaSource for Slow {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.file.metadata().ok().map(|m| m.len())
    }
}

#[test]
fn quick_jumps_do_not_wait_for_a_slow_server() {
    let (r, file) = (rig_with(None, |file, cancel| Box::new(Slow { file, cancel, moved: true })), Numbered::new(60));
    file.prepare(&r.player, &[20_000, 40_000]);
    // Longer, because the pretend device plays ten times too fast.
    let mut d = Decoder::open(Box::new(std::fs::File::open(&file.0).unwrap()), "wav").unwrap();
    [20_000, 40_000].iter().for_each(|ms| r.player.add_clip(file.0.to_str().unwrap(), *ms, clip(&mut d, *ms, 8.0).unwrap()));
    r.player.play(vec![file.song(60)], 0, 0);
    wait(&r.player, "sound", |s| s.position_ms > 100);
    let mut times = vec![];
    for i in 0..12 {
        let ms = [20_000, 40_000][i % 2];
        let t = Instant::now();
        r.player.seek(ms);
        while !r.heard.lock().unwrap().iter().rev().nth(1).is_some_and(|s| (at(ms)..at(ms + 9000)).contains(&((s * 8_388_608.0) as i64))) {
            assert!(t.elapsed() < Duration::from_secs(5));
        }
        times.push(t.elapsed());
        std::thread::sleep(Duration::from_millis(15 + i as u64 * 9));
    }
    times.sort();
    assert!(times[6] < Duration::from_millis(30), "{times:?}");
    wait(&r.player, "what follows", |s| s.position_ms > 52_000);
    r.player.set_playing(false);
    let parts = long(stretches(&r.heard.lock().unwrap()));
    assert_eq!(parts.len(), 13, "{parts:?}");
    assert!(parts[1..].iter().all(|p| [20_000, 40_000].iter().any(|ms| (at(*ms)..=at(*ms) + 128).contains(&p.0))), "{parts:?}");
    assert!(parts[12].1 > at(50_000), "{parts:?}");
}
