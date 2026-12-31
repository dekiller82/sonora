use crate::cache::{self, Cache};
use crate::library::{self, Filter, Song, Source};
use crate::output::open_device;
use crate::mixes::{self, Heard, Mix};
use crate::player::{Listened, Player, Repeat, Sleep, Sound, State};
use crate::podcasts;
use crate::server::{self, Config, Play, Server};
use crate::source::HttpSource;
use crate::speakers::Home;
use crate::{now_ms, random_id, write_atomic};
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sonora_media::{Decoder, small::Shape};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};

/// Something changed, so the interface should read it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Library,
    Servers,
    UserData,
    Downloads,
    Devices,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub this: bool,
    pub state: Value,
}

#[derive(Clone, Debug)]
pub struct PlaylistView {
    pub id: String,
    pub server: String,
    pub name: String,
    pub owner: String,
    pub mine: bool,
    pub sharing: u8,
    pub updated: i64,
    pub songs: Vec<Arc<Song>>,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    device_id: String,
    output: Option<String>,
    sound: Sound,
    autoplay: bool,
    /// Whether the app may look for new versions online. Unset until the person answers.
    check_updates: Option<bool>,
    /// Whether the app may find its servers over the public network when it is not at home. Unset until the person answers.
    away: Option<bool>,
    #[serde(flatten)]
    quality: Quality,
    /// Megabytes for songs that were streamed. Unset until the person chooses.
    song_cache: Option<u32>,
}

/// Kilobits per second to stream with, or 0 for the original files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quality {
    pub home: u32,
    pub mobile: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { device_id: String::new(), output: None, sound: Sound::default(), autoplay: true, check_updates: None, away: None, quality: Quality::default(), song_cache: None }
    }
}

/// What was playing, so that the app opens where it was closed.
#[derive(Serialize, Deserialize)]
struct SavedQueue {
    /// Each song's key, and its place before shuffling.
    songs: Vec<(String, u64)>,
    index: usize,
    position_ms: i64,
    shuffle: bool,
    repeat: Repeat,
    volume: f32,
}

#[derive(Default)]
struct Merged {
    songs: Vec<Song>,
    by_id: HashMap<(String, String), usize>,
    by_key: HashMap<String, usize>,
}

struct Link {
    server: Arc<Server>,
    task: JoinHandle<()>,
    outgoing: tokio::sync::mpsc::Sender<Value>,
    devices: Arc<Mutex<Vec<Device>>>,
}

/// Megabytes for streamed songs until the person chooses. Only phones pay for data as a rule.
fn default_cache(device_kind: &str) -> u32 {
    if device_kind == "phone" { 2000 } else { 0 }
}

/// The name of a streamed song in the cache. The size of the original tells versions of a file apart.
fn kept_name(c: &Source, kbps: u32) -> String {
    format!("{}+{}-{kbps}", c.track.id, c.track.size)
}

/// How long a server may be gone before its songs are hidden, so that a short drop does not change the lists.
const GRACE: Duration = Duration::from_secs(15);

/// The server does not know this device's sign-in any more: the account or the device was removed, or the password changed.
#[derive(Debug)]
struct SignedOut;

impl std::fmt::Display for SignedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(server::SIGN_IN)
    }
}

impl std::error::Error for SignedOut {}

pub struct Sonora {
    pub podcasts: podcasts::Store,
    pub(crate) dir: PathBuf,
    device_name: String,
    device_kind: String,
    settings: Arc<Mutex<Settings>>,
    links: RwLock<Vec<Link>>,
    merged: RwLock<Arc<Merged>>,
    heard: RwLock<HashMap<String, Heard>>,
    downloads: RwLock<HashSet<(String, String)>>,
    /// Servers that cannot be reached, whose songs are hidden. Kept on disk, so that the app does not open with songs that vanish.
    away: RwLock<HashSet<String>>,
    /// Counts up to make every connection that is down try again at once.
    retry: watch::Sender<u64>,
    wanted: Mutex<Vec<(Source, String)>>,
    download_ready: Notify,
    events: broadcast::Sender<Event>,
    player: std::sync::OnceLock<Player>,
    pub(crate) home: Home,
    pub(crate) rt: tokio::runtime::Handle,
    metered: std::sync::atomic::AtomicBool,
    joining: RwLock<Arc<RwLock<String>>>,
    songs: Cache,
    /// Songs that were opened as a small copy.
    small: Mutex<HashMap<String, u32>>,
}

impl Sonora {
    /// Opens the app's data in `dir`. Must run inside a Tokio runtime.
    pub fn open(dir: &Path, device_name: &str, device_kind: &str) -> Result<Arc<Self>> {
        #[allow(deprecated)] // the ring provider builds on every system we target
        let _ = rustls::crypto::ring::default_provider().install_default();
        for d in ["servers", "downloads", "cache"] {
            std::fs::create_dir_all(dir.join(d)).with_context(|| format!("create {}", dir.display()))?;
        }
        let read = |name: &str| std::fs::read(dir.join(name)).ok();
        let mut settings: Settings = read("settings.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if settings.device_id.is_empty() {
            settings.device_id = random_id();
            write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&settings)?)?;
        }
        let configs: Vec<Config> = match read("servers.json") {
            Some(b) => serde_json::from_slice(&b).context("the saved server list is damaged")?,
            None => vec![],
        };
        let mut downloads = HashSet::new();
        for s in std::fs::read_dir(dir.join("downloads"))?.flatten() {
            for f in std::fs::read_dir(s.path()).into_iter().flatten().flatten() {
                let p = f.path();
                if p.extension().is_some_and(|e| e != "part")
                    && let Some(id) = p.file_stem() {
                        downloads.insert((s.file_name().to_string_lossy().into(), id.to_string_lossy().into()));
                    }
            }
        }
        let limit = settings.song_cache.unwrap_or(default_cache(device_kind)) as u64 * 1_000_000;
        let ids: Vec<&str> = configs.iter().map(|c| c.id.as_str()).collect();
        let app = Arc::new(Self {
            songs: Cache::new(dir.join("songs"), limit, &ids),
            podcasts: podcasts::Store::open(dir, &configs),
            dir: dir.to_owned(),
            device_name: device_name.into(),
            device_kind: device_kind.into(),
            settings: Arc::new(Mutex::new(settings)),
            links: Default::default(),
            merged: Default::default(),
            heard: Default::default(),
            downloads: RwLock::new(downloads),
            away: RwLock::new(read("away.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()),
            retry: watch::channel(0).0,
            wanted: Default::default(),
            download_ready: Notify::new(),
            events: broadcast::channel(64).0,
            player: Default::default(),
            home: Default::default(),
            metered: Default::default(),
            joining: Default::default(),
            small: Default::default(),
            rt: tokio::runtime::Handle::current(),
        });
        let (opener, listener) = (Arc::downgrade(&app), Arc::downgrade(&app));
        let settings = app.settings.clone();
        let player = Player::new(
            Box::new(move |song, cancel| opener.upgrade().ok_or_else(|| anyhow!("closing"))?.open_song(song, cancel)),
            Box::new(move |rate, shared| {
                let name = settings.lock().unwrap().output.clone();
                open_device(name.as_deref(), rate, shared)
            }),
            Box::new(move |l| {
                if let Some(app) = listener.upgrade() {
                    app.listened(l);
                }
            }),
        );
        player.set_sound(app.settings.lock().unwrap().sound.clone());
        let _ = app.player.set(player);
        for c in configs {
            app.connect(Arc::new(Server::new(c, &app.dir, app.away() == Some(true))?));
        }
        app.rebuild();
        app.restore_queue();
        let me = Arc::downgrade(&app);
        tokio::spawn(crate::way::watch_network(move || {
            let Some(app) = me.upgrade() else { return };
            app.servers().iter().for_each(|s| s.network_changed());
            app.reconnect();
        }));
        tokio::spawn(download_loop(Arc::downgrade(&app)));
        tokio::spawn(report_state(Arc::downgrade(&app)));
        Ok(app)
    }

    fn restore_queue(&self) {
        let Some(s) = std::fs::read(self.dir.join("queue.json")).ok().and_then(|b| serde_json::from_slice::<SavedQueue>(&b).ok()) else { return };
        self.player().set_volume(s.volume);
        let songs: Vec<_> = s.songs.iter().enumerate().filter_map(|(i, (key, place))| Some((i, self.song(key)?, *place))).collect();
        // Without the song that played, the rest means little.
        if let Some(index) = songs.iter().position(|x| x.0 == s.index) {
            self.player().restore(songs.into_iter().map(|x| (x.1, x.2)).collect(), index, s.position_ms, s.shuffle, s.repeat);
        }
    }

    fn save_queue(&self, s: &State) {
        let songs = self.player().queue();
        let mut uids: Vec<_> = songs.iter().map(|i| i.uid).collect();
        uids.sort_unstable();
        let saved = SavedQueue {
            songs: songs.iter().map(|i| (i.song.key.clone(), uids.partition_point(|u| *u < i.uid) as u64)).collect(),
            index: s.index,
            position_ms: s.position_ms,
            shuffle: s.shuffle,
            repeat: s.repeat,
            volume: self.player().own_volume(),
        };
        if let Err(e) = serde_json::to_vec(&saved).map_err(anyhow::Error::from).and_then(|b| Ok(write_atomic(&self.dir.join("queue.json"), &b)?)) {
            tracing::warn!("cannot save the queue: {e:#}");
        }
    }

    pub fn player(&self) -> &Player {
        self.player.get().expect("set in open")
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub(crate) fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    // ---- Servers ----

    pub fn servers(&self) -> Vec<Arc<Server>> {
        self.links.read().unwrap().iter().map(|l| l.server.clone()).collect()
    }

    pub fn server(&self, id: &str) -> Result<Arc<Server>> {
        self.servers().into_iter().find(|s| s.config.id == id).ok_or_else(|| anyhow!("This server was removed."))
    }

    fn save_servers(&self) -> Result<()> {
        let c: Vec<_> = self.servers().iter().map(|s| s.config.clone()).collect();
        Ok(write_atomic(&self.dir.join("servers.json"), &serde_json::to_vec(&c)?)?)
    }

    pub async fn server_info(&self, address: &str) -> Result<server::Info> {
        server::look(address).await
    }

    /// `pin` is the key from [`Self::server_info`], once the person agreed that it is the right one.
    pub async fn add_server(self: &Arc<Self>, address: &str, pin: &str, username: &str, password: &str) -> Result<()> {
        let config = server::sign_in(address, pin, username, password, &self.device_name).await?;
        self.signed_in(config, false).await
    }

    /// Signs in with a QR code's link, without a password.
    pub async fn join(self: &Arc<Self>, link: &str) -> Result<()> {
        let config = server::join(link, &self.device_name, |p| *self.joining.write().unwrap() = p).await?;
        // The link and what the app says about it count as the answer.
        if self.away().is_none() && server::read_link(link).is_some_and(|l| l.door.is_some()) {
            self.set_away(true)?;
        }
        let away = server::read_link(link).is_some_and(|l| l.door.is_some());
        self.signed_in(config, away).await
    }

    /// What [`Self::join`] is doing now, for people. Empty when there is nothing to say.
    pub fn join_progress(&self) -> String {
        self.joining.read().unwrap().read().unwrap().clone()
    }

    /// Shows a code for a signed-in device to scan. Then [`Self::wait_for_approval`] signs this one in.
    pub async fn ask_approval(&self, address: &str) -> Result<server::Waiting> {
        server::Waiting::new(address, &self.device_name).await
    }

    /// Returns an error when nobody approved this device within five minutes.
    pub async fn wait_for_approval(self: &Arc<Self>, w: &server::Waiting) -> Result<()> {
        for _ in 0..150 {
            if let Some(config) = w.ask().await? {
                return self.signed_in(config, false).await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        bail!("Nobody approved this device in time. Try again.")
    }

    /// The server that a new device wants to join, when this app is signed in there and the device saw the real one.
    pub fn check_request(&self, link: &str) -> Result<(Arc<Server>, server::Request)> {
        let r = server::read_request(link).ok_or_else(|| anyhow!("This is not a code of a new Sonora device."))?;
        let s = self.server(&r.server).map_err(|_| anyhow!("The new device wants to join a server that you are not signed in to here."))?;
        if s.config.pin.as_ref() != Some(&r.pin) {
            bail!("Do not continue: the new device is connected to another server that pretends to be {}.", s.config.name);
        }
        Ok((s, r))
    }

    pub async fn approve(&self, link: &str) -> Result<()> {
        let (s, r) = self.check_request(link)?;
        s.request(Method::POST, "/me/approve", Some(json!({"request": r.request, "device": r.device}))).await?;
        Ok(())
    }

    /// `away` says that the server can be reached from elsewhere, before it could tell so itself.
    async fn signed_in(self: &Arc<Self>, config: Config, away: bool) -> Result<()> {
        // A server must not take the place of another one by using its id.
        if let Ok(old) = self.server(&config.id)
            && old.config.pin.is_some() && old.config.pin != config.pin
        {
            bail!("You already have this server, with another key. If you set it up again, remove it here first.");
        }
        self.unlink(&config.id); // signing in again replaces the old entry
        let _ = std::fs::remove_file(self.dir.join("servers").join(&config.id).join("address.json"));
        let s = Arc::new(Server::new(config, &self.dir, self.away() == Some(true))?);
        let old = s.library.read().unwrap().clone();
        if away {
            s.user.write().unwrap().away = true;
            s.allow_away(self.away() == Some(true));
            // The code is used up, so the sign-in must be kept. The library comes when the server has left word for
            // this new device, which takes a few seconds.
        } else {
            s.sync().await?;
        }
        s.allow_away(self.away() == Some(true));
        self.connect(s.clone());
        self.save_servers()?;
        self.changed(&s, &old);
        self.emit(Event::Servers);
        Ok(())
    }

    fn unlink(&self, id: &str) -> Option<Arc<Server>> {
        let mut links = self.links.write().unwrap();
        let i = links.iter().position(|l| l.server.config.id == id)?;
        let l = links.remove(i);
        l.task.abort();
        Some(l.server)
    }

    /// Signs out and deletes this server's data and downloads from the device.
    pub async fn remove_server(&self, id: &str) -> Result<()> {
        let Some(s) = self.unlink(id) else { return Ok(()) };
        self.save_servers()?;
        s.forget();
        self.wanted.lock().unwrap().retain(|(w, _)| w.server != id);
        self.downloads.write().unwrap().retain(|(server, _)| server != id);
        let _ = std::fs::remove_dir_all(self.dir.join("downloads").join(id));
        self.songs.forget(id, |_| true);
        self.change_away(|a| a.remove(id));
        self.rebuild();
        self.tidy_queue();
        self.emit(Event::Servers);
        let _ = tokio::time::timeout(Duration::from_secs(5), s.request(Method::POST, "/logout", None)).await;
        Ok(())
    }

    fn connect(self: &Arc<Self>, server: Arc<Server>) {
        let (outgoing, rx) = tokio::sync::mpsc::channel(32);
        let devices = Arc::new(Mutex::new(vec![]));
        let task = self.rt.spawn(link_loop(Arc::downgrade(self), server.clone(), devices.clone(), rx));
        self.links.write().unwrap().push(Link { server, task, outgoing, devices });
    }

    // ---- Which servers can be reached ----

    /// Tries the servers that are gone again now, for example when the app comes to the front.
    pub fn reconnect(&self) {
        self.retry.send_modify(|n| *n += 1);
    }

    /// Whether the songs of this server are hidden, because it cannot be reached.
    pub fn is_away(&self, server: &str) -> bool {
        self.away.read().unwrap().contains(server)
    }

    /// Whether a song can be played now, from a server or from a download.
    pub fn is_available(&self, song: &Song) -> bool {
        let (away, downloads) = (self.away.read().unwrap(), self.downloads.read().unwrap());
        song.sources.iter().any(|c| library::available(c, &away, &downloads))
    }

    fn change_away(&self, change: impl FnOnce(&mut HashSet<String>) -> bool) {
        {
            let mut away = self.away.write().unwrap();
            if !change(&mut away) {
                return;
            }
            if let Err(e) = serde_json::to_vec(&*away).map_err(anyhow::Error::from).and_then(|b| Ok(write_atomic(&self.dir.join("away.json"), &b)?)) {
                tracing::warn!("cannot save which servers are away: {e:#}");
            }
        }
        self.emit(Event::Servers);
        self.emit(Event::Library);
        self.podcasts.changed();
    }

    /// Hides the songs of a server, unless its connection comes up within a short time.
    fn hide_later(self: &Arc<Self>, s: &Arc<Server>) {
        let (app, s, ups) = (Arc::downgrade(self), s.clone(), s.ups.load(SeqCst));
        // A sign-in from before encryption never connects.
        let wait = if s.config.pin.is_some() { GRACE } else { Duration::ZERO };
        self.rt.spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(app) = app.upgrade() else { return };
            // The server may have been removed or signed in to again.
            if app.server(&s.config.id).is_ok_and(|now| Arc::ptr_eq(&now, &s)) {
                app.change_away(|a| s.ups.load(SeqCst) == ups && a.insert(s.config.id.clone()));
            }
        });
    }

    /// Shows a server's new library in place of `old`. Deletes the downloads from libraries that this person lost access to.
    fn changed(&self, s: &Server, old: &server::Library) {
        let open: HashSet<i64> = s.library.read().unwrap().libraries.iter().map(|l| l.id).collect();
        let lost: Vec<_> = old.tracks.values().filter(|t| !open.contains(&t.library)).collect();
        self.rebuild();
        if !lost.is_empty() {
            let id = &s.config.id;
            let ids: HashSet<&str> = lost.iter().map(|t| t.id.as_str()).collect();
            self.wanted.lock().unwrap().retain(|(c, _)| c.server != *id || !ids.contains(c.track.id.as_str()));
            self.downloads.write().unwrap().retain(|(server, track)| server != id || !ids.contains(track.as_str()));
            for t in lost {
                let _ = std::fs::remove_file(self.dir.join("downloads").join(id).join(format!("{}.{}", t.id, t.ext)));
            }
            self.songs.forget(id, |name| name.split_once('+').is_some_and(|(track, _)| ids.contains(track)));
            self.tidy_queue();
        }
    }

    /// Forgets what a server has, after it signed this device out. Downloads stay on the disk but are not
    /// listed, so a new password does not mean downloading everything again.
    fn signed_out(&self, s: &Server) {
        if !s.clear() {
            return;
        }
        self.wanted.lock().unwrap().retain(|(c, _)| c.server != s.config.id);
        self.podcasts.forget(&s.config.id);
        self.songs.forget(&s.config.id, |_| true);
        self.rebuild();
        self.tidy_queue();
        self.emit(Event::UserData);
    }

    /// Takes songs out of the queue that are on none of the servers any more.
    fn tidy_queue(&self) {
        self.player().retain(|s| s.sources.iter().any(|c| self.song_by_id(&c.server, &c.track.id).is_some()));
        if self.player().queue().is_empty() {
            let _ = std::fs::remove_file(self.dir.join("queue.json"));
        }
    }

    // ---- Library ----

    fn rebuild(&self) {
        let sources = self.servers().into_iter().flat_map(|s| {
            let lib = s.library.read().unwrap().clone();
            let books: HashSet<i64> = lib.libraries.iter().filter(|l| l.kind == "audiobook").map(|l| l.id).collect();
            lib.tracks
                .values()
                .map(|t| Source { server: s.config.id.clone(), audiobook: books.contains(&t.library), track: t.clone() })
                .collect::<Vec<_>>()
        });
        let songs = library::merge(sources);
        let by_key = songs.iter().enumerate().map(|(i, s)| (s.key.clone(), i)).collect();
        *self.merged.write().unwrap() = Arc::new(Merged { by_id: library::index(&songs), by_key, songs });
        self.emit(Event::Library);
    }

    fn all(&self) -> Arc<Merged> {
        self.merged.read().unwrap().clone()
    }

    pub fn song(&self, key: &str) -> Option<Arc<Song>> {
        if podcasts::is_episode(key) {
            return self.podcasts.song(key);
        }
        let m = self.all();
        m.by_key.get(key).map(|i| Arc::new(m.songs[*i].clone()))
    }

    pub fn song_by_id(&self, server: &str, id: &str) -> Option<Arc<Song>> {
        if podcasts::is_episode(id) {
            return self.podcasts.song(id);
        }
        let m = self.all();
        m.by_id.get(&(server.to_owned(), id.to_owned())).map(|i| Arc::new(m.songs[*i].clone()))
    }

    pub fn songs(&self, f: &Filter) -> Vec<Song> {
        let away = self.away.read().unwrap().clone();
        library::filter(&self.all().songs, f, &self.liked(), &self.downloads.read().unwrap(), &away)
    }

    /// The songs that can be played now.
    fn available<'a>(&self, all: &'a [Song]) -> Cow<'a, [Song]> {
        let away = self.away.read().unwrap();
        if away.is_empty() {
            return all.into();
        }
        let downloads = self.downloads.read().unwrap();
        all.iter().filter(|s| s.sources.iter().any(|c| library::available(c, &away, &downloads))).cloned().collect()
    }

    /// Keys of liked songs. A like on any server counts.
    pub fn liked(&self) -> HashSet<String> {
        self.liked_at().into_keys().collect()
    }

    pub fn liked_at(&self) -> HashMap<String, i64> {
        let m = self.all();
        let mut out = HashMap::new();
        for s in self.servers() {
            for l in &s.user.read().unwrap().likes {
                if podcasts::is_episode(&l.track) {
                    out.insert(l.track.clone(), l.at);
                }
                if let Some(i) = m.by_id.get(&(s.config.id.clone(), l.track.clone())) {
                    let at = out.entry(m.songs[*i].key.clone()).or_insert(l.at);
                    *at = l.at.max(*at);
                }
            }
        }
        out
    }

    /// Likes or unlikes a song on every server that has it.
    pub async fn set_liked(&self, key: &str, on: bool) -> Result<()> {
        let song = self.song(key).ok_or_else(|| anyhow!("This song is no longer in your library."))?;
        let method = if on { Method::PUT } else { Method::DELETE };
        let mut result = Err(anyhow!("No server with this song is online."));
        for c in &song.sources {
            let s = self.server(&c.server)?;
            let r = async {
                s.request(method.clone(), &format!("/tracks/{}/like", c.track.id), None).await?;
                s.sync_user().await
            };
            match r.await {
                Ok(()) => result = Ok(()),
                Err(e) if result.is_err() => result = Err(e),
                Err(_) => {}
            }
        }
        self.emit(Event::UserData);
        result
    }

    pub fn playlists(&self) -> Vec<PlaylistView> {
        let mut out = vec![];
        for s in self.servers() {
            for p in &s.user.read().unwrap().playlists {
                out.push(PlaylistView {
                    id: p.id.clone(), server: s.config.id.clone(), name: p.name.clone(), owner: p.owner.clone(), mine: p.mine, sharing: p.sharing, updated: p.updated,
                    songs: if p.items.is_empty() { &p.tracks } else { &p.items }
                        .iter()
                        .filter_map(|t| match t.strip_prefix(ELSEWHERE) {
                            Some(key) => self.song(key),
                            None => self.song_by_id(&s.config.id, t),
                        })
                        .collect(),
                });
            }
        }
        out.sort_by_key(|p| std::cmp::Reverse(p.updated));
        out
    }

    /// How a playlist on `server` names these songs. Songs from elsewhere go by their key.
    fn items_on(&self, server: &Server, keys: &[String]) -> Result<Vec<String>> {
        let mixed = server.user.read().unwrap().mixed_playlists;
        keys.iter()
            .map(|k| {
                let song = self.song(k).ok_or_else(|| anyhow!("This song is no longer in your library."))?;
                match song.sources.iter().find(|c| c.server == server.config.id) {
                    Some(c) => Ok(c.track.id.clone()),
                    None if mixed => Ok(format!("{ELSEWHERE}{k}")),
                    None => bail!("“{}” is on another server. Update the server “{}” to mix them in one playlist.", song.track().title, server.config.name),
                }
            })
            .collect()
    }

    /// Makes a playlist. It lives on the server that has most of its songs.
    pub async fn create_playlist(&self, name: &str, keys: &[String]) -> Result<()> {
        let servers = self.servers();
        let songs: Vec<_> = keys.iter().filter_map(|k| self.song(k)).collect();
        let has = |s: &Server| songs.iter().filter(|x| x.sources.iter().any(|c| c.server == s.config.id)).count();
        let s = servers
            .iter()
            .filter(|s| s.problem.read().unwrap().is_empty())
            .rev() // the first of equals wins
            .max_by_key(|s| has(s))
            .ok_or_else(|| anyhow!("No server is online."))?;
        let items = self.items_on(s, keys)?;
        s.request(Method::POST, "/playlists", Some(playlist_body(Some(name.into()), Some(items), None))).await?;
        s.sync_user().await?;
        self.emit(Event::UserData);
        Ok(())
    }

    /// Changes the name or the songs of a playlist.
    pub async fn save_playlist(&self, server: &str, id: &str, name: Option<String>, keys: Option<Vec<String>>, sharing: Option<u8>) -> Result<()> {
        let s = self.server(server)?;
        let mut items = keys.map(|k| self.items_on(&s, &k)).transpose()?;
        if let Some(items) = &mut items {
            // Songs from servers that this app does not know stay where they were.
            let before = s.user.read().unwrap().playlists.iter().find(|p| p.id == id).map(|p| p.items.clone()).unwrap_or_default();
            for (i, item) in before.iter().enumerate() {
                if item.strip_prefix(ELSEWHERE).is_some_and(|k| self.song(k).is_none()) {
                    let at = before[..i].last().and_then(|p| items.iter().position(|x| x == p)).map_or(if i == 0 { 0 } else { items.len() }, |p| p + 1);
                    items.insert(at, item.clone());
                }
            }
        }
        s.request(Method::PUT, &format!("/playlists/{id}"), Some(playlist_body(name, items, sharing))).await?;
        s.sync_user().await?;
        self.emit(Event::UserData);
        Ok(())
    }

    pub async fn delete_playlist(&self, server: &str, id: &str) -> Result<()> {
        let s = self.server(server)?;
        s.request(Method::DELETE, &format!("/playlists/{id}"), None).await?;
        s.sync_user().await?;
        self.emit(Event::UserData);
        Ok(())
    }

    /// Asks every online server what was played, and remembers it for when they are offline.
    async fn fetch_heard(&self) {
        #[derive(Serialize, Deserialize)]
        struct Row {
            track: String,
            plays: i64,
            recent: i64,
            last: i64,
        }
        let mut out: HashMap<String, Heard> = HashMap::new();
        for s in self.servers() {
            let file = format!("servers/{}/heard.json", s.config.id);
            let fresh = async { Ok::<Vec<Row>, anyhow::Error>(s.request(Method::GET, "/heard", None).await?.json().await?) }.await;
            let rows = match fresh {
                Ok(r) => {
                    let _ = serde_json::to_vec(&r).map(|b| write_atomic(&self.dir.join(&file), &b));
                    r
                }
                Err(_) => std::fs::read(self.dir.join(&file)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(),
            };
            for r in rows {
                if let Some(song) = self.song_by_id(&s.config.id, &r.track) {
                    let h = out.entry(song.key.clone()).or_default();
                    *h = Heard { plays: h.plays + r.plays, recent: h.recent + r.recent, last: h.last.max(r.last) };
                }
            }
        }
        *self.heard.write().unwrap() = out;
    }

    /// Playlists made from the listener's own history.
    pub async fn mixes(&self) -> Vec<Mix> {
        self.fetch_heard().await;
        mixes::mixes(&self.available(&self.all().songs), &self.heard.read().unwrap(), &self.liked(), now_ms())
    }

    /// Songs like the given ones, new each time.
    pub fn similar(&self, keys: &[String], n: usize) -> Vec<String> {
        let all = self.all();
        let seeds: Vec<&Song> = keys.iter().filter_map(|k| Some(&all.songs[*all.by_key.get(k)?])).collect();
        mixes::similar(&self.available(&all.songs), &seeds, &self.heard.read().unwrap(), n, &mut rand::make_rng())
    }

    pub fn autoplay(&self) -> bool {
        self.settings.lock().unwrap().autoplay
    }

    /// Keeps playing similar songs after the queue ends.
    pub fn quality(&self) -> Quality {
        self.settings.lock().unwrap().quality
    }

    /// Counts from the next song that is opened.
    pub fn set_quality(&self, q: Quality) -> Result<()> {
        let mut s = self.settings.lock().unwrap();
        s.quality = q;
        Ok(write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?)
    }

    /// Megabytes that streamed songs may take on this device, or 0 when they are not kept.
    pub fn song_cache(&self) -> u32 {
        self.settings.lock().unwrap().song_cache.unwrap_or(default_cache(&self.device_kind))
    }

    /// Less room deletes what does not fit any more.
    pub fn set_song_cache(&self, mb: u32) -> Result<()> {
        {
            let mut s = self.settings.lock().unwrap();
            s.song_cache = Some(mb);
            write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?;
        }
        self.songs.set_limit(mb as u64 * 1_000_000);
        Ok(())
    }

    /// Bytes that streamed songs take now.
    pub fn song_cache_used(&self) -> u64 {
        self.songs.used()
    }

    /// Tells whether the connection counts data, as mobile networks do.
    pub fn set_metered(&self, on: bool) {
        self.metered.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Kilobits per second of the copy that plays, or 0 for the original file.
    pub fn plays_small(&self, key: &str) -> u32 {
        self.small.lock().unwrap().get(key).copied().unwrap_or(0)
    }

    pub fn set_autoplay(&self, on: bool) -> Result<()> {
        let mut s = self.settings.lock().unwrap();
        s.autoplay = on;
        Ok(write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?)
    }

    pub fn away(&self) -> Option<bool> {
        self.settings.lock().unwrap().away
    }

    pub fn set_away(&self, on: bool) -> Result<()> {
        self.servers().iter().for_each(|s| s.allow_away(on));
        let mut s = self.settings.lock().unwrap();
        s.away = Some(on);
        Ok(write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?)
    }

    pub fn check_updates(&self) -> Option<bool> {
        self.settings.lock().unwrap().check_updates
    }

    pub fn set_check_updates(&self, on: bool) -> Result<()> {
        let mut s = self.settings.lock().unwrap();
        s.check_updates = Some(on);
        Ok(write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?)
    }

    /// Adds similar songs when the last song of the queue starts.
    fn extend_queue(&self, s: &State) {
        let last = s.queue_len > 0 && s.index + 1 == s.queue_len && s.playing && !s.loading && s.repeat == Repeat::Off;
        if !last || !self.autoplay() || s.current.as_ref().is_none_or(|i| i.song.sources[0].audiobook) {
            return;
        }
        let queue: Vec<String> = self.player().queue().iter().map(|i| i.song.key.clone()).collect();
        let recent = &queue[queue.len().saturating_sub(100)..];
        let more: Vec<_> = self.similar(recent, 10).iter().filter_map(|k| self.song(k)).collect();
        if !more.is_empty() {
            self.player().enqueue(more, false);
        }
    }

    /// Listening totals of every online server.
    pub async fn stats(&self, from: i64, offset_minutes: i64) -> Vec<(String, Value)> {
        let mut out = vec![];
        for s in self.servers() {
            if let Ok(r) = s.request(Method::GET, &format!("/stats?from={from}&offset={offset_minutes}"), None).await
                && let Ok(v) = r.json().await {
                    out.push((s.config.id.clone(), v));
                }
        }
        out
    }

    // ---- Files ----

    pub(crate) async fn cached(&self, name: &str, server: &str, path: &str) -> Result<Vec<u8>> {
        ensure!(server::is_file_name(name), "The server sent a name that cannot be used.");
        let file = self.dir.join("cache").join(name);
        if let Ok(b) = tokio::fs::read(&file).await {
            return Ok(b);
        }
        let b = self.server(server)?.request(Method::GET, path, None).await?.bytes().await?.to_vec();
        if let Err(e) = write_atomic(&file, &b) {
            tracing::warn!("cannot cache {name}: {e}");
        }
        Ok(b)
    }

    pub async fn artwork(&self, server: &str, art: &str, size: u32) -> Result<Vec<u8>> {
        if art.is_empty() || !art.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("no artwork");
        }
        self.cached(&format!("{art}-{size}"), server, &format!("/art/{art}?size={size}")).await
    }

    /// Older servers send waveforms of an earlier version. Those are used only until better ones come.
    pub(crate) async fn wave(&self, name: &str, c: &Source) -> Result<Vec<u8>> {
        let cache = self.dir.join("cache");
        let file = cache.join(format!("{name}.wave{WAVE_VERSION}"));
        let old = OLD_WAVES.map(|e| cache.join(format!("{name}.{e}")));
        if let Ok(b) = tokio::fs::read(&file).await {
            return Ok(b);
        }
        let fetch = async {
            let r = self.server(&c.server)?.request(Method::GET, &format!("/tracks/{}/waveform", c.track.id), None).await?;
            let new = r.headers().get("x-waveform").and_then(|v| v.to_str().ok()?.parse().ok()).is_some_and(|v: u32| v >= WAVE_VERSION);
            Ok::<_, anyhow::Error>((r.bytes().await?.to_vec(), new))
        };
        match fetch.await {
            Ok((b, new)) => {
                if let Err(e) = write_atomic(if new { &file } else { &old[0] }, &b) {
                    tracing::warn!("cannot cache {name}: {e}");
                } else if new {
                    old.iter().for_each(|f| drop(std::fs::remove_file(f)));
                }
                Ok(b)
            }
            Err(e) => old.iter().rev().find_map(|f| std::fs::read(f).ok()).ok_or(e),
        }
    }

    /// 1000 loudness values from 0 to 255 for the seek bar.
    pub async fn waveform(&self, key: &str) -> Result<Vec<u8>> {
        let song = self.song(key).ok_or_else(|| anyhow!("unknown song"))?;
        let mut last = anyhow!("no server");
        for c in &song.sources {
            if podcasts::is_episode(key) {
                return self.episode_waveform(c).await;
            }
            match self.wave(&format!("{}-{}", c.track.id, c.track.size), c).await {
                Ok(b) => return Ok(b),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Lyrics as text, empty when there are none. Lines may start with a time, such as `[01:23.45]`.
    pub async fn lyrics(&self, key: &str) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Lyrics {
            text: String,
        }
        let song = self.song(key).ok_or_else(|| anyhow!("unknown song"))?;
        let mut last = None;
        for c in &song.sources {
            let file = self.dir.join("cache").join(format!("{}-{}.lyrics", c.track.id, c.track.size));
            if let Ok(t) = std::fs::read_to_string(&file) {
                return Ok(t);
            }
            let r = async { Ok::<Lyrics, anyhow::Error>(self.server(&c.server)?.request(Method::GET, &format!("/tracks/{}/lyrics", c.track.id), None).await?.json().await?) };
            match r.await {
                // Empty answers are not kept, because lyrics may be added later.
                Ok(l) if !l.text.is_empty() => {
                    let _ = write_atomic(&file, l.text.as_bytes());
                    return Ok(l.text);
                }
                Ok(_) => {}
                Err(e) => last = Some(e),
            }
        }
        last.map_or(Ok(String::new()), Err)
    }

    /// Artist key, server and picture.
    pub fn artist_pictures(&self) -> HashMap<String, (String, String)> {
        let mut out = HashMap::new();
        let mut servers = self.servers();
        servers.sort_by_key(|s| self.is_away(&s.config.id));
        for s in servers {
            for a in &s.library.read().unwrap().artists {
                out.entry(library::artist_key(&a.name)).or_insert_with(|| (s.config.id.clone(), a.art.clone()));
            }
        }
        out
    }

    pub(crate) fn download_path(&self, c: &Source) -> PathBuf {
        self.dir.join("downloads").join(&c.server).join(format!("{}.{}", c.track.id, c.track.ext))
    }

    /// Opens a song from a download, from the cache, or from a server.
    pub fn open_song(&self, song: &Song, cancel: Arc<std::sync::atomic::AtomicUsize>) -> Result<Decoder> {
        for c in &song.sources {
            if let Ok(f) = std::fs::File::open(self.download_path(c)) {
                self.small.lock().unwrap().remove(&song.key);
                return Decoder::open(Box::new(f), &c.track.ext);
            }
        }
        let q = self.quality();
        let kbps = if self.metered.load(std::sync::atomic::Ordering::Relaxed) { q.mobile } else { q.home };
        if let Some(d) = self.open_kept(song, kbps) {
            return Ok(d);
        }
        // Prefer servers that are online, and fall back to the next copy when one fails.
        let mut copies: Vec<_> = song.sources.iter().filter_map(|c| Some((c, self.server(&c.server).ok()?))).collect();
        copies.sort_by_key(|(_, s)| !s.problem.read().unwrap().is_empty());
        let mut last = anyhow!("This song is not on any of your servers.");
        for (c, s) in copies {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                break;
            }
            if kbps > 0 && !podcasts::is_episode(&c.track.id) && c.track.size * 8 > c.track.duration_ms * kbps as i64 * 5 / 4 {
                match self.open_small(c, &s, kbps, cancel.clone()) {
                    Ok(Some(d)) => {
                        self.small.lock().unwrap().insert(song.key.clone(), kbps);
                        return Ok(d);
                    }
                    // An older server cannot make small copies, and then the original plays.
                    Ok(None) => {}
                    // After any other problem the original would use far more data than was chosen.
                    Err(e) => {
                        last = e;
                        continue;
                    }
                }
            }
            self.small.lock().unwrap().remove(&song.key);
            let r = self.rt.block_on(async { anyhow::Ok((s.base(), self.file_size(c).await?)) }).and_then(|(base, size)| {
                let url = format!("{base}/api/v1/tracks/{}/stream", c.track.id);
                let src = HttpSource::new(s.http.clone(), self.rt.clone(), url, s.config.token.clone(), size as u64, cancel.clone());
                let keep = || self.songs.keep(&c.server, &kept_name(c, 0), cache::Shape::file(size as u64));
                match (!podcasts::is_episode(&c.track.id)).then(keep).flatten() {
                    Some(k) => Decoder::open(Box::new(cache::Reader::new(k, Some(src), 0)), &c.track.ext),
                    None => Decoder::open(Box::new(src), &c.track.ext),
                }
            });
            match r {
                Ok(d) => return Ok(d),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Opens a song that was streamed before in this quality or a better one. This needs no connection.
    fn open_kept(&self, song: &Song, kbps: u32) -> Option<Decoder> {
        let good = [0, 256, 160, 96].into_iter().filter(|k| *k == 0 || kbps > 0 && *k >= kbps);
        for (k, c) in good.flat_map(|k| song.sources.iter().map(move |c| (k, c))) {
            let Some(kept) = self.songs.complete(&c.server, &kept_name(c, k)) else { continue };
            let d = if k == 0 {
                Decoder::open(Box::new(cache::Reader::new(kept, None, 0)), &c.track.ext)
            } else {
                let shape = kept.shape().as_small();
                sonora_media::small::play(shape, move |from| cache::Reader::new(kept.clone(), None, from))
            };
            match d {
                Ok(d) => {
                    let mut small = self.small.lock().unwrap();
                    if k > 0 { small.insert(song.key.clone(), k) } else { small.remove(&song.key) };
                    return Some(d);
                }
                Err(e) => {
                    tracing::warn!("cannot play a kept song: {e:#}");
                    let name = kept_name(c, k);
                    self.songs.forget(&c.server, |n| n == name);
                }
            }
        }
        None
    }

    /// Returns nothing when the server cannot make small copies.
    fn open_small(&self, c: &Source, s: &Server, kbps: u32, cancel: Arc<std::sync::atomic::AtomicUsize>) -> Result<Option<Decoder>> {
        let answer: Option<Value> = self.rt.block_on(async {
            let r = s.send(Method::GET, &format!("/tracks/{}/small?kbps={kbps}", c.track.id), None).await?;
            if r.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            anyhow::Ok(Some(server::checked(r).await?.json().await?))
        })?;
        let Some(v) = answer else { return Ok(None) };
        let (Some(size), Some(page), Some(head)) = (v["size"].as_u64(), v["page"].as_u64(), v["head"].as_str()) else { return Ok(None) };
        let shape = Shape { size, page, head: hex::decode(head)? };
        let first = shape.head.len() as u64;
        let url = format!("{}/api/v1/tracks/{}/stream?kbps={kbps}", s.base(), c.track.id);
        let (http, rt, token) = (s.http.clone(), self.rt.clone(), s.config.token.clone());
        let kept = self.songs.keep(&c.server, &kept_name(c, kbps), cache::Shape::small(&shape));
        let read = move |from| {
            let net = HttpSource::new(http.clone(), rt.clone(), url.clone(), token.clone(), size, cancel.clone()).pages(first, page);
            cache::Song::new(net, kept.clone(), from)
        };
        sonora_media::small::play(shape, read).map(Some)
    }

    pub fn is_downloaded(&self, song: &Song) -> bool {
        let d = self.downloads.read().unwrap();
        song.sources.iter().any(|c| d.contains(&(c.server.clone(), c.track.id.clone())))
    }

    pub(crate) fn downloaded_episodes(&self) -> HashSet<String> {
        self.downloads.read().unwrap().iter().filter(|(_, id)| podcasts::is_episode(id)).map(|(_, id)| id.clone()).collect()
    }

    /// Songs still waiting to be downloaded.
    pub fn downloading(&self) -> Vec<String> {
        self.wanted.lock().unwrap().iter().map(|(_, k)| k.clone()).collect()
    }

    pub fn download(&self, keys: &[String]) {
        {
            let mut w = self.wanted.lock().unwrap();
            for song in keys.iter().filter_map(|k| self.song(k)) {
                if !self.is_downloaded(&song) && !w.iter().any(|(_, k)| *k == song.key) {
                    // The best copy that can be fetched now, or else the best one.
                    let c = song.sources.iter().find(|c| !self.is_away(&c.server)).unwrap_or(&song.sources[0]);
                    w.push((c.clone(), song.key.clone()));
                }
            }
        }
        self.download_ready.notify_one();
        self.emit(Event::Downloads);
    }

    pub fn remove_downloads(&self, keys: &[String]) {
        self.wanted.lock().unwrap().retain(|(_, k)| !keys.contains(k));
        for c in keys.iter().filter_map(|k| self.song(k)).flat_map(|s| s.sources.clone()) {
            let _ = std::fs::remove_file(self.download_path(&c));
            self.downloads.write().unwrap().remove(&(c.server, c.track.id));
        }
        self.emit(Event::Downloads);
    }

    async fn fetch(&self, c: &Source) -> Result<()> {
        let path = self.download_path(c);
        let part = path.with_extension("part");
        let expected = self.file_size(c).await?;
        tokio::fs::create_dir_all(path.parent().expect("has a parent")).await?;
        let r = self.server(&c.server)?.request(Method::GET, &format!("/tracks/{}/stream", c.track.id), None).await?;
        let mut file = tokio::fs::File::create(&part).await?;
        let (mut body, mut size) = (r.bytes_stream(), 0);
        while let Some(b) = body.next().await {
            let b = b?;
            size += b.len() as i64;
            tokio::io::AsyncWriteExt::write_all(&mut file, &b).await?;
        }
        file.sync_all().await?;
        drop(file);
        if size != expected {
            bail!("the file changed on the server");
        }
        tokio::fs::rename(&part, &path).await?;
        Ok(())
    }

    // ---- Listening ----

    fn listened(&self, l: Listened) {
        // One server keeps each play, so combined statistics count it once.
        let c = &l.song.sources[0];
        let Ok(s) = self.server(&c.server) else { return };
        s.add_play(Play { id: random_id(), track: c.track.id.clone(), at: l.at, ms: l.ms, device: self.device_name.clone() });
        self.rt.spawn(async move { s.send_plays().await });
    }

    /// Where to continue an audiobook chapter or file.
    pub fn saved_position(&self, song: &Song) -> i64 {
        let mut best = (0, 0);
        for c in song.sources.iter().filter(|c| c.audiobook) {
            if let Ok(s) = self.server(&c.server) {
                for p in s.user.read().unwrap().progress.iter().filter(|p| p.track == c.track.id) {
                    best = best.max((p.at, p.position_ms));
                }
            }
        }
        // Starting over is better than opening the last seconds.
        if best.1 > song.track().duration_ms - 10_000 { 0 } else { best.1 }
    }

    /// Position in milliseconds, and when it was saved, for every started audiobook file.
    pub fn progress(&self) -> HashMap<String, (i64, i64)> {
        let mut out: HashMap<String, (i64, i64)> = HashMap::new();
        for s in self.servers() {
            for p in &s.user.read().unwrap().progress {
                if let Some(song) = self.song_by_id(&s.config.id, &p.track) {
                    let e = out.entry(song.key.clone()).or_default();
                    if p.at > e.1 {
                        *e = (p.position_ms, p.at);
                    }
                }
            }
        }
        out
    }

    /// Stops at the end of the chapter, or of the song when it has no chapters.
    pub fn sleep_at_end(&self) {
        let s = self.player().state().borrow().clone();
        let next = s.current.as_ref().and_then(|i| i.song.track().chapters.iter().map(|c| c.start_ms).find(|c| *c > s.position_ms + 500));
        self.player().set_sleep(Some(next.map_or(Sleep::EndOfTrack, Sleep::Position)));
    }

    pub(crate) async fn save_position(&self, song: &Song, ms: i64) {
        let (ms, played) = podcasts::ended(song, ms);
        for c in song.sources.iter().filter(|c| c.audiobook) {
            let Ok(s) = self.server(&c.server) else { continue };
            let p = server::Progress { track: c.track.id.clone(), position_ms: ms, at: now_ms(), played };
            {
                let mut u = s.user.write().unwrap();
                u.progress.retain(|x| x.track != p.track);
                u.progress.push(p.clone());
            }
            let _ = s.request(Method::PUT, "/progress", Some(json!(p))).await;
        }
        if podcasts::is_episode(&song.key) {
            self.podcasts.changed();
        }
    }

    /// Plays songs by key, without those that cannot be played now. Audiobooks continue where they stopped when `at_ms` is not given.
    pub fn play(&self, keys: &[String], index: usize, at_ms: Option<i64>) {
        let songs: Vec<_> = keys.iter().enumerate().filter_map(|(i, k)| Some((i, self.song(k).filter(|s| self.is_available(s))?))).collect();
        // The next song starts when the chosen one cannot.
        let first = songs.iter().position(|(i, _)| *i >= index).unwrap_or(0);
        if let Some((i, s)) = songs.get(first) {
            let at = at_ms.filter(|_| *i == index).unwrap_or_else(|| self.saved_position(s));
            self.player().play(songs.into_iter().map(|(_, s)| s).collect(), first, at);
        }
    }

    pub fn output_name(&self) -> Option<String> {
        self.settings.lock().unwrap().output.clone()
    }

    pub fn set_output(&self, name: Option<String>) -> Result<()> {
        {
            let mut s = self.settings.lock().unwrap();
            s.output = name;
            write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?;
        }
        self.player().output_changed();
        Ok(())
    }

    pub fn set_sound(&self, sound: Sound) -> Result<()> {
        {
            let mut s = self.settings.lock().unwrap();
            s.sound = sound.clone();
            write_atomic(&self.dir.join("settings.json"), &serde_json::to_vec(&*s)?)?;
        }
        self.player().set_sound(sound);
        Ok(())
    }

    // ---- Other devices ----

    pub fn devices(&self) -> Vec<Device> {
        let mut out: Vec<Device> = vec![];
        for l in self.links.read().unwrap().iter() {
            for d in l.devices.lock().unwrap().iter() {
                if !out.iter().any(|o| o.id == d.id) {
                    out.push(d.clone());
                }
            }
        }
        out
    }

    /// Sends a command to another device through a server that both use.
    pub fn send_command(&self, device: &str, command: Value) -> Result<()> {
        for l in self.links.read().unwrap().iter() {
            if l.devices.lock().unwrap().iter().any(|d| d.id == device) {
                l.outgoing.try_send(json!({"type": "command", "to": device, "command": command}))?;
                return Ok(());
            }
        }
        bail!("This device is no longer online.")
    }

    /// Moves what plays here to another device.
    pub fn transfer(&self, device: &str) -> Result<()> {
        let s = self.player().state().borrow().clone();
        // Long queues are cut to the part around the current song, to keep the message small.
        let from = s.index.saturating_sub(20);
        let keys: Vec<_> = self.player().queue().into_iter().skip(from).take(500).map(|i| i.song.key.clone()).collect();
        self.send_command(device, json!({"action": "play", "keys": keys, "index": s.index - from, "positionMs": s.position_ms}))?;
        self.player().set_playing(false);
        Ok(())
    }

    fn obey(&self, c: &Value) {
        let p = self.player();
        match c["action"].as_str().unwrap_or_default() {
            "play" => {
                let keys: Vec<String> = serde_json::from_value(c["keys"].clone()).unwrap_or_default();
                self.play(&keys, c["index"].as_u64().unwrap_or(0) as usize, c["positionMs"].as_i64());
            }
            "pause" => p.set_playing(false),
            "resume" => p.set_playing(true),
            "next" => p.next(),
            "previous" => p.previous(),
            "seek" => p.seek(c["positionMs"].as_i64().unwrap_or(0)),
            "volume" => p.set_volume(c["volume"].as_f64().unwrap_or(1.0) as f32),
            other => tracing::warn!("unknown command {other}"),
        }
    }
}

/// Keeps a live connection to one server: fetches changes and passes messages between devices.
async fn link_loop(app: Weak<Sonora>, s: Arc<Server>, devices: Arc<Mutex<Vec<Device>>>, mut rx: tokio::sync::mpsc::Receiver<Value>) {
    let mut wait = Duration::from_secs(1);
    let Some(mut retry) = app.upgrade().map(|a| {
        a.hide_later(&s);
        a.retry.subscribe()
    }) else { return };
    let mut ups = 0;
    loop {
        retry.borrow_and_update();
        let r = link(&app, &s, &devices, &mut rx, &mut wait).await;
        let Some(app) = app.upgrade() else { return };
        let signed_out = r.as_ref().is_err_and(|e| e.is::<SignedOut>());
        *s.problem.write().unwrap() = r.err().map_or_else(|| "The connection was lost.".into(), |e| s.explain(e).to_string());
        devices.lock().unwrap().clear();
        if signed_out {
            app.signed_out(&s);
        }
        let now = s.ups.load(SeqCst);
        if now != ups {
            ups = now;
            app.hide_later(&s);
        }
        app.emit(Event::Servers);
        app.emit(Event::Devices);
        drop(app);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            r = retry.changed() => {
                if r.is_err() { return }
                wait = Duration::from_secs(1);
                continue;
            }
        }
        wait = (wait * 2).min(Duration::from_secs(60));
    }
}

async fn sync(app: &Weak<Sonora>, s: &Server) -> Result<()> {
    let before = s.user.read().unwrap().away;
    if let Some(app) = app.upgrade() {
        let old = s.library.read().unwrap().clone();
        let changed = s.sync().await?;
        if s.user.read().unwrap().away != before {
            s.allow_away(app.away() == Some(true));
        }
        if changed {
            app.changed(s, &old);
        }
        app.sync_podcasts(s).await;
        app.emit(Event::UserData);
    }
    Ok(())
}

async fn link(
    app: &Weak<Sonora>,
    s: &Arc<Server>,
    devices: &Mutex<Vec<Device>>,
    rx: &mut tokio::sync::mpsc::Receiver<Value>,
    wait: &mut Duration,
) -> Result<()> {
    if s.config.pin.is_none() {
        bail!(server::SIGN_IN);
    }
    let url = format!("{}/api/v1/connect", s.base()).replacen("https", "wss", 1);
    let mut req = url.into_client_request()?;
    req.headers_mut().insert("authorization", format!("Bearer {}", s.config.token).parse()?);
    let connecting = tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(tokio_tungstenite::Connector::Rustls(s.tls.clone())));
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(15), connecting).await.map_err(|_| anyhow!("The server cannot be reached."))?.map_err(|e| match e {
        // Only the real server can say this, because its key was checked.
        tungstenite::Error::Http(r) if r.status() == 401 => SignedOut.into(),
        e => server::unreachable(e),
    })?;
    let me = {
        let app = app.upgrade().ok_or_else(|| anyhow!("closing"))?;
        let id = app.settings.lock().unwrap().device_id.clone();
        let hello = json!({"type": "hello", "device": {"id": id, "name": app.device_name, "kind": app.device_kind}});
        ws.send(Message::text(hello.to_string())).await?;
        ws.send(Message::text(json!({"type": "state", "state": state_json(&app)}).to_string())).await?;
        id
    };
    // After the link is up, so that no change can slip in between.
    sync(app, s).await?;
    s.problem.write().unwrap().clear();
    s.ups.fetch_add(1, SeqCst);
    if let Some(app) = app.upgrade() {
        app.change_away(|a| a.remove(&s.config.id));
        app.emit(Event::Servers);
    }
    tokio::spawn(renew_waves(app.clone(), s.config.id.clone()));
    *wait = Duration::from_secs(1);
    loop {
        tokio::select! {
            // The server pings every 25 seconds, so a longer silence means the connection is dead.
            m = tokio::time::timeout(Duration::from_secs(40), ws.next()) => {
                let Some(m) = m.context("The connection was lost.")? else { return Ok(()) };
                let Message::Text(t) = m? else { continue };
                let v: Value = serde_json::from_str(&t)?;
                match v["type"].as_str().unwrap_or_default() {
                    "library" => sync(app, s).await?,
                    "devices" => {
                        let list = v["devices"].as_array().into_iter().flatten().map(|d| {
                            let text = |k: &str| d[k].as_str().unwrap_or_default().to_owned();
                            Device { id: text("id"), name: text("name"), kind: text("kind"), this: d["id"] == me.as_str(), state: d["state"].clone() }
                        }).collect();
                        *devices.lock().unwrap() = list;
                        if let Some(app) = app.upgrade() { app.emit(Event::Devices) }
                    }
                    "command" => if let Some(app) = app.upgrade() { app.obey(&v["command"]) },
                    _ => {}
                }
            }
            m = rx.recv() => {
                let Some(m) = m else { return Ok(()) };
                ws.send(Message::text(m.to_string())).await?;
            }
        }
    }
}

fn state_json(app: &Sonora) -> Value {
    let s = app.player().state().borrow().clone();
    match &s.current {
        Some(i) => json!({"playing": s.playing, "key": i.song.key, "title": i.song.track().title, "artist": i.song.track().artist,
            "positionMs": s.position_ms, "durationMs": s.duration_ms, "at": now_ms(), "volume": s.volume}),
        None => json!({"playing": false, "volume": s.volume}),
    }
}

/// Tells other devices what plays here, and saves audiobook positions.
/// Marks a song in a playlist that the playlist's own server does not have.
const ELSEWHERE: &str = "key:";

/// Older servers read `tracks`, and newer ones `items`.
fn playlist_body(name: Option<String>, items: Option<Vec<String>>, sharing: Option<u8>) -> Value {
    let tracks = items.as_ref().map(|i| i.iter().filter(|t| !t.starts_with(ELSEWHERE)).collect::<Vec<_>>());
    json!({"name": name, "sharing": sharing, "tracks": tracks, "items": items})
}

async fn report_state(app: Weak<Sonora>) {
    let Some(mut rx) = app.upgrade().map(|a| a.player().state()) else { return };
    let (mut last, mut expected, mut saved_at) = (None, 0i64, 0i64);
    let (mut kept, mut kept_at) = (None, 0i64);
    while rx.changed().await.is_ok() {
        let s = rx.borrow_and_update().clone();
        let Some(app) = app.upgrade() else { return };
        app.extend_queue(&s);
        let queue = (s.playing, s.queue_rev, s.index, s.shuffle, s.repeat);
        if s.current.is_some() && !s.loading && (kept != Some(queue) || (s.playing && now_ms() - kept_at > 5_000)) {
            (kept, kept_at) = (Some(queue), now_ms());
            app.save_queue(&s);
        }
        let what = (s.playing, s.current.as_ref().map(|i| i.uid), s.volume.to_bits());
        let now = now_ms();
        // While a song simply plays on, other devices can work out the position themselves.
        let jumped = (s.position_ms - expected - if s.playing { now } else { 0 }).abs() > 1500;
        let changed = last != Some(what);
        if (changed || jumped) && !s.loading {
            expected = s.position_ms - if s.playing { now } else { 0 };
            last = Some(what);
            let msg = json!({"type": "state", "state": state_json(&app)});
            for l in app.links.read().unwrap().iter() {
                let _ = l.outgoing.try_send(msg.clone());
            }
        }
        if let Some(i) = s.current.filter(|i| i.song.sources[0].audiobook)
            && !s.loading && (now - saved_at > 15_000 || (changed && !s.playing)) {
                saved_at = now;
                app.save_position(&i.song, s.position_ms).await;
                app.emit(Event::UserData);
            }
    }
}

/// The waveforms this app wants, as in the server's scan.rs, and the endings of earlier ones in the cache.
const WAVE_VERSION: u32 = 3;
const OLD_WAVES: [&str; 2] = ["wave", "wave2"];

/// Replaces old waveforms of downloaded songs, because they may be played without a server next time.
async fn renew_waves(app: Weak<Sonora>, server: String) {
    let ids: Vec<String> = match app.upgrade() {
        Some(a) => a.downloads.read().unwrap().iter().filter(|(s, id)| *s == server && !podcasts::is_episode(id)).map(|(_, id)| id.clone()).collect(),
        None => return,
    };
    for id in ids {
        let Some(a) = app.upgrade() else { return };
        let Some(song) = a.song_by_id(&server, &id) else { continue };
        let Some(c) = song.sources.iter().find(|c| c.server == server && c.track.id == id) else { continue };
        let name = format!("{}-{}", c.track.id, c.track.size);
        let old = || OLD_WAVES.iter().any(|e| a.dir.join("cache").join(format!("{name}.{e}")).exists());
        // Still there afterwards: this server is older or went away.
        if old() && (a.wave(&name, c).await.is_err() || old()) {
            return;
        }
    }
}

async fn download_loop(app: Weak<Sonora>) {
    let mut failures = 0;
    loop {
        let Some(a) = app.upgrade() else { return };
        let job = a.wanted.lock().unwrap().first().cloned();
        let Some((c, key)) = job else {
            a.download_ready.notified().await;
            continue;
        };
        let result = a.fetch(&c).await;
        let still_wanted = a.wanted.lock().unwrap().iter().any(|(_, k)| *k == key);
        match result {
            Ok(()) if still_wanted => {
                a.downloads.write().unwrap().insert((c.server.clone(), c.track.id.clone()));
                a.wanted.lock().unwrap().retain(|(_, k)| *k != key);
                failures = 0;
                // What belongs to the song is kept too, so that nothing is missing without a server.
                let _ = tokio::join!(a.waveform(&key), a.lyrics(&key), a.artwork(&c.server, &c.track.art, 128), a.artwork(&c.server, &c.track.art, 640), a.artwork(&c.server, &c.track.art, 1200));
            }
            Ok(()) => drop(std::fs::remove_file(a.download_path(&c))),
            Err(e) => {
                tracing::warn!("download: {e:#}");
                failures += 1;
                // Try the other songs first, and slow down while the server is away.
                {
                    let mut w = a.wanted.lock().unwrap();
                    if let Some(i) = w.iter().position(|(_, k)| *k == key) {
                        let j = w.remove(i);
                        w.push(j);
                    }
                }
                drop(a);
                tokio::time::sleep(Duration::from_secs((failures * 5).min(120))).await;
                continue;
            }
        }
        a.emit(Event::Downloads);
    }
}

