//! Plays real files into a captured output and compares every sample.

use sonora_core::library::{Song, Source, Track};
use sonora_core::output::{Feed, Output, Shared, ring};
use sonora_core::player::{Item, Listened, Player, Remote, RemoteEvent, RemoteState, RemoteStatus, Repeat, Sleep, Sound, State};
use sonora_media::Decoder;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::*};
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
        bitrate: 0, lossless: true, gain: None, album_gain: None, art: String::new(), added: 0, size: 0, ext: String::new(), peak: None, chapters: vec![], bpm: None, musical_key: String::new(),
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
    let (heard, listened, opened) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (h, l, o) = (heard.clone(), listened.clone(), opened.clone());
    let player = Player::new(
        Box::new(|s, _| {
            let name = &s.key;
            Decoder::open(Box::new(std::fs::File::open(audio(name))?), name.rsplit('.').next().unwrap())
        }),
        Box::new(move |want, shared: Arc<Shared>| {
            let rate = only_rate.unwrap_or(want);
            o.lock().unwrap().push(rate);
            let (prod, mut feed): (_, Feed) = ring(rate, shared.clone());
            let (running, gone) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
            let (r, g, h) = (running.clone(), gone.clone(), h.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0f32; rate as usize / 100 * 2];
                while !g.load(SeqCst) {
                    if r.load(SeqCst) {
                        let before = shared.played.load(SeqCst);
                        feed.fill(&mut buf);
                        let n = (shared.played.load(SeqCst) - before) as usize * 2;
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

#[test]
fn shuffle_off_brings_back_the_order_that_was_made_by_hand() {
    let r = rig(None);
    let p = &r.player;
    let named = |n: &str| changed("a.flac", |s| s.track.title = n.into());
    let titles = || p.queue().iter().map(|i| i.song.track().title.clone()).collect::<Vec<_>>();
    let uid = |n: &str| p.queue().iter().find(|i| i.song.track().title == n).unwrap().uid;
    p.play(["one", "two", "three", "four"].map(named).to_vec(), 0, 0);
    p.set_playing(false);
    p.enqueue(vec![named("next")], true);
    p.move_to(uid("four"), 2);
    let order = ["one", "next", "four", "two", "three"];
    assert_eq!(titles(), order);
    p.set_shuffle(true);
    p.set_shuffle(false);
    assert_eq!(titles(), order);
    // What is added or removed while shuffled has a place in that order too.
    p.set_shuffle(true);
    p.enqueue(vec![named("a"), named("b")], true);
    p.enqueue(vec![named("last")], false);
    p.remove(uid("four"));
    assert_eq!(titles()[..3], ["one", "a", "b"]);
    let places = p.places();
    let mut all: Vec<_> = p.queue().iter().map(|i| (places[&i.uid], i.song.track().title.clone())).collect();
    all.sort();
    let order = ["one", "a", "b", "next", "two", "three", "last"];
    assert_eq!(all.into_iter().map(|x| x.1).collect::<Vec<_>>(), order);
    p.set_shuffle(false);
    assert_eq!(titles(), order);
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
