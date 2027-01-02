//! What the Flutter interface can ask of the core.

use crate::frb_generated::StreamSink;
use anyhow::{Result, anyhow};
use flutter_rust_bridge::frb;
use serde_json::json;
use sonora_core::library::{Filter, TempoFilter, Song, album_key, artist_key};
use sonora_core::dsp::BANDS;
use sonora_core::player::{Repeat, Sleep, Sound};
use sonora_core::speakers::{Kind, Need};
use sonora_core::{Event, Sonora};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::runtime::Runtime;

static APP: OnceLock<Arc<Sonora>> = OnceLock::new();

pub(crate) fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("start the runtime"))
}

pub(crate) fn app() -> &'static Arc<Sonora> {
    APP.get().expect("open_app runs first")
}

pub(crate) async fn run<T: Send + 'static>(f: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    runtime().spawn(f).await.map_err(|_| anyhow!("Something went wrong in the app."))?
}

#[frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

/// Opens the app's data. Later calls do nothing, for example after a hot restart.
pub fn open_app(dir: String, device_name: String, device_kind: String) -> Result<()> {
    if APP.get().is_none() {
        let _guard = runtime().enter();
        let _ = APP.set(Sonora::open(Path::new(&dir), &device_name, &device_kind)?);
    }
    Ok(())
}

pub enum AppEvent {
    Library,
    Servers,
    UserData,
    Downloads,
    Devices,
    /// Another device started music on this one.
    Sent,
    /// A session of several people, an invitation to one, or a note about them.
    Together,
}

pub fn events(sink: StreamSink<AppEvent>) {
    let mut rx = app().events();
    runtime().spawn(async move {
        loop {
            let e = match rx.recv().await {
                Ok(Event::Library) => AppEvent::Library,
                Ok(Event::Servers) => AppEvent::Servers,
                Ok(Event::UserData) => AppEvent::UserData,
                Ok(Event::Downloads) => AppEvent::Downloads,
                Ok(Event::Devices) => AppEvent::Devices,
                Ok(Event::Sent) => AppEvent::Sent,
                Ok(Event::Together) => AppEvent::Together,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => AppEvent::Library,
                Err(_) => return,
            };
            if sink.add(e).is_err() {
                return;
            }
        }
    });
}

// ---- Servers ----

pub struct ServerView {
    pub id: String,
    pub name: String,
    pub address: String,
    pub username: String,
    /// Empty when online.
    pub problem: String,
    /// Connected straight from elsewhere, not over the home network.
    pub elsewhere: bool,
    /// The server lets its people connect from elsewhere.
    pub away_offered: bool,
    /// It has been gone for a while, so its songs are hidden.
    pub away: bool,
    pub tracks: u32,
}

#[frb(sync)]
pub fn servers() -> Vec<ServerView> {
    app()
        .servers()
        .iter()
        .map(|s| ServerView {
            id: s.config.id.clone(),
            name: s.config.name.clone(),
            address: s.address(),
            username: s.config.username.clone(),
            problem: match s.problem.read().unwrap().clone() {
                p if p == "Connecting" => s.explain_connecting().unwrap_or(p),
                p => p,
            },
            elsewhere: s.is_away(),
            away_offered: s.user.read().unwrap().away,
            away: app().is_away(&s.config.id),
            tracks: s.library.read().unwrap().tracks.len() as u32,
        })
        .collect()
}

/// Tries the servers that are gone again now.
#[frb(sync)]
pub fn reconnect() {
    app().reconnect();
}

pub struct ServerInfo {
    /// The key that the server showed. Pass it on to `add_server`.
    pub pin: String,
    /// The person has to compare this with the code on the server, unless it is empty.
    pub code: String,
    pub name: String,
    pub setup_required: bool,
}

pub async fn server_info(address: String) -> Result<ServerInfo> {
    let i = run(async move { app().server_info(&address).await }).await?;
    Ok(ServerInfo { pin: i.pin, code: i.code, name: i.name, setup_required: i.setup_required })
}

pub async fn add_server(address: String, pin: String, username: String, password: String) -> Result<()> {
    run(async move { app().add_server(&address, &pin, &username, &password).await }).await
}

/// Signs in with the link of a QR code.
pub async fn join_server(link: String) -> Result<()> {
    run(async move { app().join(&link).await }).await
}

/// What `join_server` is doing now. Empty when there is nothing to say.
#[frb(sync)]
pub fn join_progress() -> String {
    app().join_progress()
}

/// The address in a sign-in link, or nothing when it is something else.
#[frb(sync)]
pub fn link_address(link: String) -> Option<String> {
    sonora_core::server::read_link(&link).map(|l| l.address)
}

/// Whether a sign-in link also lets this device connect from elsewhere.
#[frb(sync)]
pub fn link_away(link: String) -> bool {
    sonora_core::server::read_link(&link).is_some_and(|l| l.door.is_some())
}

/// A new device that wants to join, from the code it shows.
pub struct DeviceRequest {
    pub server: String,
    pub device: String,
}

#[frb(sync)]
pub fn read_request(link: String) -> Result<DeviceRequest> {
    let (s, r) = app().check_request(&link)?;
    Ok(DeviceRequest { server: s.config.name.clone(), device: r.device })
}

pub async fn approve_device(link: String) -> Result<()> {
    run(async move { app().approve(&link).await }).await
}

/// The code that this device shows to be let in by another one.
#[frb(opaque)]
pub struct Approval(Arc<sonora_core::server::Waiting>);

pub async fn ask_approval(address: String) -> Result<Approval> {
    Ok(Approval(Arc::new(run(async move { app().ask_approval(&address).await }).await?)))
}

impl Approval {
    #[frb(sync)]
    pub fn qr(&self) -> Result<Vec<String>> {
        sonora_core::server::qr(&self.0.link)
    }

    /// Ends when somebody approved this device, and it is signed in.
    pub async fn wait(&self) -> Result<()> {
        let w = self.0.clone();
        run(async move { app().wait_for_approval(&w).await }).await
    }
}

pub struct FoundServer {
    pub id: String,
    pub name: String,
    pub address: String,
}

/// Looks for servers on the home network for two seconds.
pub async fn find_servers() -> Result<Vec<FoundServer>> {
    let found = run(sonora_core::discover::servers()).await?;
    Ok(found.into_iter().map(|f| FoundServer { id: f.id, name: f.name, address: f.address }).collect())
}

pub struct Invitation {
    pub link: String,
    /// The QR code, a text of 0 and 1 for each row.
    pub rows: Vec<String>,
    pub seconds: i64,
}

/// Makes a code that signs in another device as the same person.
/// The signed-in devices on a server, as JSON.
pub async fn signed_in_devices(id: String) -> Result<String> {
    run(async move { Ok(app().server(&id)?.request("GET".parse()?, "/me/devices", None).await?.text().await?) }).await
}

pub async fn remove_device(id: String, device: String) -> Result<()> {
    run(async move {
        app().server(&id)?.request("DELETE".parse()?, &format!("/me/devices/{device}"), None).await?;
        Ok(())
    })
    .await
}

pub async fn invite(id: String) -> Result<Invitation> {
    invitation(id, "/me/invite").await
}

async fn invitation(id: String, path: &'static str) -> Result<Invitation> {
    run(async move {
        let s = app().servers().into_iter().find(|s| s.config.id == id).ok_or_else(|| anyhow!("This server was removed."))?;
        let m: serde_json::Value = s.request("POST".parse()?, path, None).await?.json().await?;
        let rows = serde_json::from_value(m["rows"].clone())?;
        Ok(Invitation { link: m["link"].as_str().unwrap_or_default().into(), rows, seconds: m["seconds"].as_i64().unwrap_or(0) })
    })
    .await
}

/// Makes a code that signs in as the same person later, and ends the last one.
pub async fn recovery_code(id: String) -> Result<Invitation> {
    invitation(id, "/me/recovery").await
}

/// Whether this device may look for its servers from elsewhere. Nothing when the person was not asked yet.
#[frb(sync)]
pub fn away() -> Option<bool> {
    app().away()
}

pub fn set_away(on: bool) -> Result<()> {
    app().set_away(on)
}

pub async fn remove_server(id: String) -> Result<()> {
    run(async move { app().remove_server(&id).await }).await
}

// ---- Library ----

pub struct SongView {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_key: String,
    pub album_artist: String,
    pub artist_key: String,
    pub track_no: i32,
    pub disc_no: i32,
    pub year: i32,
    pub genre: String,
    pub duration_ms: i32,
    pub codec: String,
    pub sample_rate: i32,
    pub bit_depth: i32,
    pub bitrate: i32,
    pub lossless: bool,
    pub art: String,
    /// Servers that have this song, best quality first. The first one also has the artwork.
    pub servers: Vec<String>,
    /// Seconds since 1970.
    pub added: i32,
    pub downloaded: bool,
    /// Can be played now, because it is downloaded or one of its servers can be reached.
    pub available: bool,
    /// Audiobooks and podcasts, which have speed, chapters and a saved position.
    pub spoken: bool,
    pub chapters: Vec<ChapterView>,
    /// Beats per minute. Drum and bass that is tagged at half its tempo has the real one here.
    pub bpm: Option<f64>,
    /// In the Camelot notation, such as `8A`.
    pub musical_key: Option<String>,
}

pub struct ChapterView {
    pub start_ms: i32,
    pub title: String,
}

pub(crate) fn view(s: &Song) -> SongView {
    let t = s.track();
    // Pages of episodes are found by the id of their show.
    let show = app().podcasts.show_of(&s.key);
    // Any copy may have the picture.
    let with_art = s.sources.iter().find(|c| !c.track.art.is_empty()).unwrap_or(&s.sources[0]);
    let mut servers: Vec<String> = vec![with_art.server.clone()];
    servers.extend(s.sources.iter().map(|c| c.server.clone()).filter(|c| *c != with_art.server));
    SongView {
        key: s.key.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        album_key: show.clone().unwrap_or_else(|| album_key(t)),
        album_artist: t.album_artist.clone(),
        artist_key: show.unwrap_or_else(|| artist_key(&t.album_artist)),
        track_no: t.track_no,
        disc_no: t.disc_no,
        year: t.year,
        genre: t.genre.clone(),
        duration_ms: t.duration_ms as i32,
        codec: t.codec.clone(),
        sample_rate: t.sample_rate,
        bit_depth: t.bit_depth,
        bitrate: t.bitrate,
        lossless: t.lossless,
        art: with_art.track.art.clone(),
        servers,
        added: (t.added / 1000) as i32,
        downloaded: app().is_downloaded(s),
        available: app().is_available(s),
        spoken: s.sources[0].audiobook,
        chapters: s.chapters().iter().map(|c| ChapterView { start_ms: c.start_ms as i32, title: c.title.clone() }).collect(),
        bpm: s.bpm(),
        musical_key: Some(s.musical_key().to_owned()).filter(|k| !k.is_empty()),
    }
}

pub struct LibraryFilter {
    pub text: String,
    pub servers: Vec<String>,
    pub lossless_only: bool,
    pub downloaded_only: bool,
    pub genre: Option<String>,
    pub audiobooks: bool,
    /// Also gives songs that cannot be played now.
    pub unavailable: bool,
    pub tempo: Option<TempoRange>,
}

/// Every part that is set must fit.
pub struct TempoRange {
    /// Lowest and highest beats per minute.
    pub from: Option<i32>,
    pub to: Option<i32>,
    /// Songs at half or double that tempo fit too.
    pub half_double: bool,
    /// Only songs without a tempo.
    pub no_bpm: bool,
    /// Camelot keys. Empty means all.
    pub keys: Vec<String>,
    /// Keys that mix well with those fit too.
    pub near_keys: bool,
    /// Only songs without a key.
    pub no_key: bool,
}

pub fn songs(filter: LibraryFilter) -> Vec<SongView> {
    let f = Filter {
        text: filter.text,
        servers: filter.servers,
        lossless_only: filter.lossless_only,
        downloaded_only: filter.downloaded_only,
        liked_only: false,
        genre: filter.genre,
        audiobooks: filter.audiobooks,
        unavailable: filter.unavailable,
        tempo: filter.tempo.map(|t| TempoFilter {
            bpm: (t.from.is_some() || t.to.is_some()).then(|| (t.from.map_or(0.0, f64::from), t.to.map_or(f64::MAX, f64::from))),
            half_double: t.half_double,
            no_bpm: t.no_bpm,
            keys: t.keys,
            near_keys: t.near_keys,
            no_key: t.no_key,
        }),
    };
    app().songs(&f).iter().map(view).collect()
}

/// Liked songs and when each was liked, in milliseconds since 1970.
pub fn liked() -> HashMap<String, i64> {
    app().liked_at()
}

pub async fn set_liked(key: String, on: bool) -> Result<()> {
    run(async move { app().set_liked(&key, on).await }).await
}

pub struct PlaylistInfo {
    pub id: String,
    pub server: String,
    pub name: String,
    pub owner: String,
    pub mine: bool,
    /// 0 is private, 1 is visible to everyone on the server, and 2 lets them change it too.
    pub sharing: u8,
    pub songs: Vec<String>,
}

pub fn playlists() -> Vec<PlaylistInfo> {
    app()
        .playlists()
        .into_iter()
        .map(|p| PlaylistInfo {
            id: p.id, server: p.server, name: p.name, owner: p.owner, mine: p.mine, sharing: p.sharing,
            songs: p.songs.iter().map(|s| s.key.clone()).collect(),
        })
        .collect()
}

pub async fn create_playlist(name: String, keys: Vec<String>) -> Result<()> {
    run(async move { app().create_playlist(&name, &keys).await }).await
}

pub async fn save_playlist(server: String, id: String, name: Option<String>, keys: Option<Vec<String>>, sharing: Option<u8>) -> Result<()> {
    run(async move { app().save_playlist(&server, &id, name, keys, sharing).await }).await
}

pub async fn delete_playlist(server: String, id: String) -> Result<()> {
    run(async move { app().delete_playlist(&server, &id).await }).await
}

pub async fn artwork(server: String, art: String, size: u32) -> Result<Vec<u8>> {
    run(async move { app().artwork(&server, &art, size).await }).await
}

pub async fn waveform(key: String) -> Result<Vec<u8>> {
    run(async move { app().waveform(&key).await }).await
}

/// Lyrics as text, empty when there are none. Lines may start with a time, such as `[01:23.45]`.
pub async fn lyrics(key: String) -> Result<String> {
    run(async move { app().lyrics(&key).await }).await
}

pub struct Picture {
    pub server: String,
    pub art: String,
}

/// Pictures of artists by artist key.
pub fn artist_pictures() -> HashMap<String, Picture> {
    app().artist_pictures().into_iter().map(|(k, (server, art))| (k, Picture { server, art })).collect()
}

pub struct MixView {
    pub id: String,
    pub title: String,
    pub about: String,
    pub songs: Vec<String>,
}

/// Playlists made from the listener's own history.
pub async fn mixes() -> Result<Vec<MixView>> {
    run(async move { Ok(app().mixes().await.into_iter().map(|m| MixView { id: m.id, title: m.title, about: m.about, songs: m.songs }).collect()) }).await
}

/// Keys of songs like the given ones, new each time.
pub fn similar(keys: Vec<String>, count: u32) -> Vec<String> {
    app().similar(&keys, count as usize)
}

/// Keys of songs at the tempo of this one and in keys that fit, starting with itself. New each time.
pub fn tempo_mix(key: String, count: u32) -> Vec<String> {
    app().tempo_mix(&key, count as usize)
}

#[frb(sync)]
pub fn quality() -> StreamQuality {
    let q = app().quality();
    StreamQuality { home: q.home as i32, mobile: q.mobile as i32 }
}

#[frb(sync)]
pub fn set_quality(q: StreamQuality) -> Result<()> {
    app().set_quality(sonora_core::Quality { home: q.home.max(0) as u32, mobile: q.mobile.max(0) as u32 })
}

/// Tells whether the connection counts data.
#[frb(sync)]
pub fn set_metered(on: bool) {
    app().set_metered(on);
}

/// Kilobits per second, or 0 for the original files.
pub struct StreamQuality {
    pub home: i32,
    pub mobile: i32,
}

#[frb(sync)]
pub fn autoplay() -> bool {
    app().autoplay()
}

/// Keeps playing similar songs after the queue ends.
pub fn set_autoplay(on: bool) -> Result<()> {
    app().set_autoplay(on)
}

/// One JSON text per online server.
pub async fn stats(from: i64, offset_minutes: i64) -> Result<Vec<String>> {
    run(async move { Ok(app().stats(from, offset_minutes).await.into_iter().map(|(_, v)| v.to_string()).collect()) }).await
}

/// Finds the song keys behind a server's track ids, for the statistics.
#[frb(sync)]
pub fn song_key(track_id: String) -> Option<String> {
    app().servers().iter().find_map(|s| app().song_by_id(&s.config.id, &track_id)).map(|s| s.key.clone())
}

// ---- Downloads ----

pub fn download(keys: Vec<String>) {
    app().download(&keys);
}

/// Returns how many of these songs stay, because a playlist needs them that stays downloaded.
pub fn remove_downloads(keys: Vec<String>) -> u32 {
    app().remove_downloads(&keys) as u32
}

#[frb(sync)]
pub fn downloading() -> Vec<String> {
    app().downloading()
}

// ---- Player ----

#[derive(Clone, Copy)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

pub struct PlayerView {
    pub playing: bool,
    pub loading: bool,
    pub song: Option<SongView>,
    pub uid: i64,
    pub index: i32,
    pub queue_len: i32,
    pub queue_rev: i64,
    pub position_ms: i32,
    pub duration_ms: i32,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub volume: f64,
    pub file_rate: i32,
    pub output_rate: i32,
    pub speed: f64,
    /// The volume was changed to match other songs.
    pub levelled: bool,
    /// Time until the sleep timer stops the music, or -1 when it waits for the end of the song or chapter.
    pub sleep_ms: Option<i32>,
    /// A speaker in the home makes the sound, and `volume` is the speaker's.
    pub remote: bool,
    /// Kilobits per second of a small copy, or 0 when the original file plays.
    pub small: i32,
    /// Name of the other device whose player this is, or empty for this device.
    pub device: String,
    pub error: Option<String>,
}

/// Sends the player state after each change, and four times a second while playing.
pub fn player_states(sink: StreamSink<PlayerView>) {
    let mut rx = app().view();
    runtime().spawn(async move {
        loop {
            let sonora_core::View { state: s, device } = rx.borrow_and_update().clone();
            let v = PlayerView {
                playing: s.playing,
                loading: s.loading,
                uid: s.current.as_ref().map_or(-1, |i| i.uid as i64),
                song: s.current.as_ref().map(|i| view(&i.song)),
                index: s.index as i32,
                queue_len: s.queue_len as i32,
                queue_rev: s.queue_rev as i64,
                position_ms: s.position_ms as i32,
                duration_ms: s.duration_ms as i32,
                shuffle: s.shuffle,
                repeat: match s.repeat {
                    Repeat::Off => RepeatMode::Off,
                    Repeat::All => RepeatMode::All,
                    Repeat::One => RepeatMode::One,
                },
                volume: s.volume as f64,
                file_rate: s.file_rate as i32,
                output_rate: s.output_rate as i32,
                speed: s.speed,
                levelled: s.levelled,
                sleep_ms: s.sleep.map(|t| match t {
                    Sleep::At(t) => t.saturating_duration_since(Instant::now()).as_millis() as i32,
                    _ => -1,
                }),
                remote: s.remote,
                small: s.current.as_ref().filter(|_| device.is_empty()).map_or(0, |i| app().plays_small(&i.song.key) as i32),
                device,
                error: s.error,
            };
            if sink.add(v).is_err() || rx.changed().await.is_err() {
                return;
            }
        }
    });
}

pub struct QueueItem {
    pub uid: i64,
    pub song: SongView,
}

pub fn queue() -> Vec<QueueItem> {
    app().shown_queue().iter().map(|i| QueueItem { uid: i.uid as i64, song: view(&i.song) }).collect()
}

/// Audiobooks continue where they stopped when `at_ms` is not given.
#[frb(sync)]
pub fn play(keys: Vec<String>, index: u32, at_ms: Option<i32>) {
    app().start(&keys, index as usize, at_ms.map(i64::from));
}

#[frb(sync)]
pub fn enqueue(keys: Vec<String>, next: bool) {
    app().enqueue(&keys, next);
}

#[frb(sync)]
pub fn queue_remove(uid: i64) {
    app().press(json!({"action": "remove", "uid": uid}));
}

#[frb(sync)]
pub fn queue_move(uid: i64, to: u32) {
    app().press(json!({"action": "move", "uid": uid, "to": to}));
}

#[frb(sync)]
pub fn queue_jump(uid: i64) {
    app().press(json!({"action": "jump", "uid": uid}));
}

#[frb(sync)]
pub fn set_playing(on: bool) {
    app().press(json!({"action": if on { "resume" } else { "pause" }}));
}

/// Pauses or resumes this device's own player, also while another device is controlled.
#[frb(sync)]
pub fn set_playing_here(on: bool) {
    if !app().hold(!on) {
        app().player().set_playing(on);
    }
}

#[frb(sync)]
pub fn next_song() {
    app().press(json!({"action": "next"}));
}

#[frb(sync)]
pub fn previous_song() {
    app().press(json!({"action": "previous"}));
}

#[frb(sync)]
pub fn seek(ms: i32) {
    app().press(json!({"action": "seek", "positionMs": ms.max(0)}));
}

#[frb(sync)]
pub fn set_volume(volume: f64) {
    app().press(json!({"action": "volume", "volume": volume}));
}

#[frb(sync)]
pub fn set_shuffle(on: bool) {
    app().press(json!({"action": "shuffle", "on": on}));
}

#[frb(sync)]
pub fn set_repeat(mode: RepeatMode) {
    let mode = match mode {
        RepeatMode::Off => Repeat::Off,
        RepeatMode::All => Repeat::All,
        RepeatMode::One => Repeat::One,
    };
    app().press(json!({"action": "repeat", "mode": mode}));
}

/// How the sound is shaped.
pub struct SoundView {
    /// Seconds that two songs overlap.
    pub crossfade: f64,
    /// Loudness in LUFS that every song is brought to.
    pub level: Option<f64>,
    /// Equaliser gains in dB, for the bands from [`equalizer_bands`].
    pub bands: Vec<f64>,
    /// Speed of audiobooks and podcasts.
    pub speed: f64,
}

#[frb(sync)]
pub fn sound() -> SoundView {
    let s = app().player().sound();
    SoundView { crossfade: s.crossfade, level: s.level, bands: s.bands.iter().map(|b| *b as f64).collect(), speed: s.speed }
}

pub fn set_sound(sound: SoundView) -> Result<()> {
    let bands = std::array::from_fn(|i| sound.bands.get(i).copied().unwrap_or(0.0).clamp(-12.0, 12.0) as f32);
    app().set_sound(Sound { crossfade: sound.crossfade.clamp(0.0, 12.0), level: sound.level, bands, speed: sound.speed.clamp(0.5, 3.5) })
}

/// Speed of audiobooks and podcasts, on the device that is controlled or else here.
#[frb(sync)]
pub fn set_speed(speed: f64) {
    app().press(json!({"action": "speed", "speed": speed}));
}

/// Middle of each equaliser band in Hz.
#[frb(sync)]
pub fn equalizer_bands() -> Vec<i32> {
    BANDS.iter().map(|b| *b as i32).collect()
}

/// Stops the music after some minutes. Without minutes, the timer is turned off.
#[frb(sync)]
pub fn set_sleep(minutes: Option<u32>) {
    app().press(json!({"action": "sleep", "minutes": minutes}));
}

/// Stops the music at the end of the chapter, or of the song when it has no chapters.
#[frb(sync)]
pub fn sleep_at_end() {
    app().press(json!({"action": "sleep_at_end"}));
}

pub struct Progress {
    pub position_ms: i32,
    /// Seconds since 1970.
    pub at: i32,
}

/// Where each started audiobook file stopped, by song key.
pub fn progress() -> HashMap<String, Progress> {
    app().progress().into_iter().map(|(k, (ms, at))| (k, Progress { position_ms: ms as i32, at: (at / 1000) as i32 })).collect()
}

pub struct SpeakerView {
    pub id: String,
    pub name: String,
    pub model: String,
    /// `cast`, `group`, `sonos`, `dlna` or `airplay`.
    pub kind: String,
    pub needs_password: bool,
    /// The speaker only accepts paired senders until its owner changes that.
    pub closed: bool,
    /// The music plays there now.
    pub active: bool,
}

/// Speakers in the home that were found so far.
#[frb(sync)]
pub fn speakers() -> Vec<SpeakerView> {
    let kind = |k| match k {
        Kind::Cast => "cast",
        Kind::CastGroup => "group",
        Kind::Sonos => "sonos",
        Kind::Dlna => "dlna",
        Kind::AirPlay => "airplay",
    };
    app()
        .speakers()
        .into_iter()
        .map(|s| SpeakerView {
            id: s.id, name: s.name, model: s.model, kind: kind(s.kind).into(), active: s.active,
            needs_password: s.need == Some(Need::Password), closed: s.need == Some(Need::OpenAccess),
        })
        .collect()
}

/// Looks for speakers. New ones are announced with [`AppEvent::Devices`].
pub async fn find_speakers() -> Result<()> {
    run(async move { app().find_speakers().await }).await
}

/// Adds a speaker that searching cannot find, by its address.
pub async fn add_speaker(address: String) -> Result<()> {
    run(async move { app().add_speaker(&address).await }).await
}

/// Moves the music to a speaker.
pub async fn use_speaker(id: String, password: Option<String>) -> Result<()> {
    app().control(None)?;
    run(async move { app().use_speaker(&id, password.as_deref()).await }).await
}

/// Plays on this device again.
#[frb(sync)]
pub fn leave_speaker() {
    app().leave_speaker();
}

pub fn sound_devices() -> Vec<String> {
    sonora_core::output::devices()
}

#[frb(sync)]
pub fn sound_device() -> Option<String> {
    app().output_name()
}

pub fn set_sound_device(name: Option<String>) -> Result<()> {
    app().set_output(name)
}

// ---- Other devices ----

pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub this_device: bool,
    /// This app is its remote control now.
    pub controlled: bool,
    /// It lets other devices control it, and knows how.
    pub controllable: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
}

#[frb(sync)]
pub fn devices() -> Vec<DeviceView> {
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    app()
        .devices()
        .into_iter()
        .map(|d| DeviceView {
            playing: d.state["playing"].as_bool().unwrap_or(false),
            title: text(&d.state["title"]),
            artist: text(&d.state["artist"]),
            id: d.id,
            name: d.name,
            kind: d.kind,
            this_device: d.this,
            controlled: d.controlled,
            controllable: d.controllable,
        })
        .collect()
}

/// Makes this app the remote control of another device, or without one shows its own player again.
pub fn control(device: Option<String>) -> Result<()> {
    app().control(device.as_deref())
}

/// Moves the music that is shown to another device, and controls it there.
pub fn transfer(device: String) -> Result<()> {
    app().transfer(&device)
}

/// Moves the music of another device to this one.
pub fn take_playback(device: String) -> Result<()> {
    app().take(&device)
}

/// Whether the person's other devices may control this one.
#[frb(sync)]
pub fn controllable() -> bool {
    app().controllable()
}

pub fn set_controllable(on: bool) -> Result<()> {
    app().set_controllable(on)
}

/// `action` is pause, resume, next or previous.
pub fn control_device(device: String, action: String) -> Result<()> {
    app().send_command(&device, json!({ "action": action }))
}

// ---- Updates ----

pub struct UpdateView {
    pub version: String,
    pub notes: String,
    pub date: String,
    pub size: i64,
}

#[frb(sync)]
pub fn app_version() -> String {
    sonora_core::update::VERSION.into()
}

/// False for builds that have no place to get updates from.
#[frb(sync)]
pub fn updates_configured() -> bool {
    sonora_core::update::configured()
}

/// Nothing until the person said whether the app may look for new versions online.
#[frb(sync)]
pub fn update_checks() -> Option<bool> {
    app().check_updates()
}

pub fn set_update_checks(on: bool) -> Result<()> {
    app().set_check_updates(on)
}

pub async fn check_update() -> Result<Option<UpdateView>> {
    use sonora_core::update as up;
    let found = run(up::check()).await?;
    Ok(found.map(|r| UpdateView { size: r.files[&up::file_name()].size as i64, version: r.version.to_string(), notes: r.notes, date: r.date }))
}

/// Returns the package to install on Android, and nothing elsewhere.
pub async fn install_update(cache: String) -> Result<Option<String>> {
    let p = run(async move { sonora_core::update::install(Path::new(&cache)).await }).await?;
    Ok(p.map(|p| p.to_string_lossy().into_owned()))
}

/// Bytes of the running download so far.
#[frb(sync)]
pub fn update_received() -> i64 {
    sonora_core::update::received() as i64
}

/// Closes this version of the app and opens the installed one.
pub fn restart_app() -> Result<()> {
    sonora_core::update::restart()
}

/// Removes what the last update left behind. Returns why it failed, if it did.
pub fn clean_up_update() -> Option<String> {
    sonora_core::update::clean_up()
}

/// The update page of a server's administration, as JSON. Fails for people who are not administrators.
/// `action` is empty to read it, `check` to look for a new version, or `install`.
pub async fn server_update(id: String, action: String) -> Result<String> {
    run(async move {
        let s = app().servers().into_iter().find(|s| s.config.id == id).ok_or_else(|| anyhow!("This server was removed."))?;
        let (method, path) = match action.as_str() {
            "check" => ("POST", "/admin/update/check"),
            "install" => ("POST", "/admin/update"),
            _ => ("GET", "/admin/update"),
        };
        Ok(s.request(method.parse()?, path, None).await?.text().await?)
    })
    .await
}
