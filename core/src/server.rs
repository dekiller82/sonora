//! One signed-in server: its address, its part of the library, and requests to it.

use crate::library::{LibraryInfo, Track};
use crate::way::Way;
use crate::write_atomic;
use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sonora_away::{Door, Spot};
use sonora_trust::{Pin, Seen};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    /// The server's own id, so adding the same server twice is noticed.
    pub id: String,
    pub name: String,
    pub address: String,
    pub username: String,
    pub token: String,
    /// The server's key, or nothing when it has a public certificate. Sign-ins from before encryption have none.
    #[serde(default)]
    pub pin: Option<String>,
    /// The secret with which this device finds the server from elsewhere.
    #[serde(default)]
    pub door: String,
}

/// An artist with a picture.
#[derive(Clone, Serialize, Deserialize)]
pub struct Artist {
    pub name: String,
    pub art: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Library {
    pub rev: i64,
    pub epoch: i64,
    pub libraries: Vec<LibraryInfo>,
    #[serde(default)]
    pub artists: Vec<Artist>,
    pub tracks: HashMap<String, Track>,
    /// The [`KNOWS`] of the app that fetched this.
    #[serde(default)]
    pub knows: u32,
}

/// Goes up when songs get a new field. An older app dropped it from what it fetched, so everything is fetched again.
const KNOWS: u32 = 1;

#[derive(Deserialize)]
struct Changes {
    full: bool,
    rev: i64,
    epoch: i64,
    libraries: Vec<LibraryInfo>,
    #[serde(default)]
    artists: Vec<Artist>,
    tracks: Vec<Track>,
    removed: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct UserData {
    pub likes: Vec<Like>,
    pub playlists: Vec<Playlist>,
    /// Playlists that fill themselves. Older servers cannot keep them.
    #[serde(default, rename = "smartPlaylists")]
    pub smart_playlists: Option<Vec<SmartPlaylist>>,
    /// The server can keep songs from other servers in a playlist.
    #[serde(default, rename = "mixedPlaylists")]
    pub mixed_playlists: bool,
    /// The server can be reached from elsewhere.
    #[serde(default)]
    pub away: bool,
    /// This person may save songs as files outside the app.
    #[serde(default, rename = "saveFiles")]
    pub save_files: bool,
    /// Another address of the server, on its owner's Tailscale network.
    #[serde(default)]
    pub other: Option<String>,
    /// Where the server is as seen from elsewhere. Kept in a file of its own.
    #[serde(default, skip_serializing)]
    pub spot: Option<Spot>,
    pub progress: Vec<Progress>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Like {
    pub track: String,
    pub at: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    /// 0 is private, 1 is visible to everyone on the server, and 2 lets them change it too.
    #[serde(default)]
    pub sharing: u8,
    pub updated: i64,
    pub mine: bool,
    pub owner: String,
    pub tracks: Vec<String>,
    /// The tracks, with songs that only other servers have in between: `key:` and the key of the song.
    #[serde(default)]
    pub items: Vec<String>,
}

/// Rules that the app fills with songs. They stay as they came, because a newer app may have made them.
#[derive(Clone, Serialize, Deserialize)]
pub struct SmartPlaylist {
    pub id: String,
    pub name: String,
    pub rules: Value,
    pub updated: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub track: String,
    pub position_ms: i64,
    pub at: i64,
    /// Only for episodes: heard to the end, or marked so.
    #[serde(default)]
    pub played: bool,
}

impl UserData {
    /// Takes over the positions that are newer than its own.
    fn add_positions(&mut self, all: &[Progress]) {
        for p in all {
            if !self.progress.iter().any(|x| x.track == p.track && x.at > p.at) {
                self.progress.retain(|x| x.track != p.track);
                self.progress.push(p.clone());
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Play {
    pub id: String,
    pub track: String,
    pub at: i64,
    pub ms: i64,
    pub device: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub id: String,
    pub name: String,
    pub version: String,
    pub setup_required: bool,
    /// The key that the server showed, which nobody has checked yet. Empty when a public authority vouches for it.
    #[serde(skip)]
    pub pin: String,
    /// The code of that key, for a person to compare. Empty when that is not needed.
    #[serde(skip)]
    pub code: String,
}

/// For people whose sign-in is not valid any more.
pub const SIGN_IN: &str = "Please sign in to this server again.";

pub struct Server {
    pub config: Config,
    pub library: RwLock<Arc<Library>>,
    pub user: RwLock<UserData>,
    /// Why the server cannot be used now. Empty when it is online.
    pub problem: RwLock<String>,
    /// Counts how often the connection came up.
    pub(crate) ups: AtomicU64,
    pub plays: Mutex<Vec<Play>>,
    /// Listening positions that the server does not have yet, at most one for each track.
    positions: Mutex<Vec<Progress>>,
    pub http: Client,
    pub tls: Arc<rustls::ClientConfig>,
    /// Leads to the server from anywhere. Servers with a public certificate need none.
    way: Option<Way>,
    dir: PathBuf,
}

/// Turns what a person types into a base address.
pub fn resolve(address: &str) -> String {
    let a = address.trim().trim_end_matches('/');
    if a.starts_with("https://") {
        return a.to_owned();
    }
    let a = a.strip_prefix("http://").unwrap_or(a);
    let has_port = a.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
    if has_port { format!("https://{a}") } else { format!("https://{a}:4747") }
}

pub async fn checked(r: Response) -> Result<Response> {
    if r.status().is_success() {
        return Ok(r);
    }
    let status = r.status();
    let msg = r.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(str::to_owned));
    bail!(msg.unwrap_or_else(|| format!("The server answered with an error ({status}).")))
}

pub const UNREACHABLE: &str = "The server cannot be reached.";

/// Says why a connection failed, for people.
pub fn unreachable(e: impl std::error::Error) -> anyhow::Error {
    let mut cause: Option<&dyn std::error::Error> = Some(&e);
    while let Some(c) = cause {
        if c.to_string().contains(sonora_trust::OTHER) {
            return anyhow!("This is not the server that you signed in to: its key is different. If you set the server up again, remove it here and add it again.");
        }
        cause = c.source();
    }
    tracing::debug!("a connection failed: {e:?}");
    anyhow!(UNREACHABLE)
}

pub fn client(tls: rustls::ClientConfig) -> Result<Client> {
    client_within(tls, 8)
}

/// For connections through a [`Way`], which first has to find the server. From elsewhere that can take a while, and
/// giving up early would only start it over.
fn patient_client(tls: rustls::ClientConfig) -> Result<Client> {
    client_within(tls, 150)
}

fn client_within(tls: rustls::ClientConfig, seconds: u64) -> Result<Client> {
    Ok(Client::builder().tls_backend_preconfigured(tls).https_only(true).connect_timeout(Duration::from_secs(seconds)).read_timeout(Duration::from_secs(30)).build()?)
}

/// The settings for a server whose key is known. An empty `pin` stands for a public certificate.
fn trust(pin: &str) -> Result<rustls::ClientConfig> {
    if pin.is_empty() {
        return sonora_trust::public();
    }
    sonora_trust::only(Pin::parse(pin).ok_or_else(|| anyhow!("This server's key is damaged."))?)
}

/// Asks a server who it is, and which key it has. This sends nothing secret.
pub async fn look(address: &str) -> Result<Info> {
    let base = resolve(address);
    let (tls, seen) = sonora_trust::look()?;
    let mut i = info(&client(tls)?, &base).await?;
    if let Some(Seen::Key(p)) = *seen.lock().unwrap() {
        i.pin = p.to_string();
        let here = reqwest::Url::parse(&base).is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")));
        i.code = if here { String::new() } else { p.code() };
    }
    Ok(i)
}

pub(crate) async fn info(http: &Client, base: &str) -> Result<Info> {
    let r = checked(http.get(format!("{base}/api/v1/server")).send().await.map_err(unreachable)?).await?;
    let i: Info = r.json().await.map_err(|_| anyhow!("This address does not lead to a Sonora server."))?;
    // The id becomes the name of a folder.
    ensure!(is_id(&i.id), "This address does not lead to a Sonora server.");
    Ok(i)
}

/// Names from a server become files on this device, so they must not lead to another folder.
pub fn is_file_name(name: &str) -> bool {
    (1..=120).contains(&name.len()) && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn safe(t: &Track) -> bool {
    let ok = is_file_name(&t.id) && (t.ext.is_empty() || is_file_name(&t.ext)) && (t.art.is_empty() || is_file_name(&t.art));
    if !ok {
        tracing::warn!("left out a track with an unusable name");
    }
    ok
}

fn is_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Signs in, or makes the first account when the server is new.
pub async fn sign_in(address: &str, pin: &str, username: &str, password: &str, device: &str) -> Result<Config> {
    let (base, http) = (resolve(address), client(trust(pin)?)?);
    let i = info(&http, &base).await?;
    let path = if i.setup_required { "setup" } else { "login" };
    let r = http
        .post(format!("{base}/api/v1/{path}"))
        .json(&json!({"username": username, "password": password, "device": device, "app": true}))
        .send()
        .await
        .map_err(unreachable)?;
    let v = checked(r).await?.json::<Value>().await?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    Ok(Config { id: i.id, name: i.name, address: address.trim().to_owned(), username: username.trim().to_owned(), token: text("token"), door: text("door"), pin: Some(pin.to_owned()) })
}

/// Shown by a new device, for a signed-in one to scan.
pub struct Request {
    pub server: String,
    pub pin: String,
    pub request: String,
    pub device: String,
}

pub fn read_request(link: &str) -> Option<Request> {
    let u = reqwest::Url::parse(link.trim()).ok().filter(|u| u.scheme() == "sonora" && u.host_str() == Some("approve"))?;
    let get = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let device = get("device")?.chars().filter(|c| !c.is_control()).take(80).collect();
    Some(Request { server: get("server")?, pin: Pin::parse(&get("key")?)?.to_string(), request: get("request")?, device })
}

/// A new device that waits to be let in by one that is signed in already.
pub struct Waiting {
    info: Info,
    address: String,
    secret: String,
    http: Client,
    pub link: String,
}

impl Waiting {
    pub async fn new(address: &str, device: &str) -> Result<Self> {
        let info = look(address).await?;
        let secret = hex::encode(rand::random::<[u8; 32]>());
        let request = hex::encode(Sha256::digest(&secret));
        // The other device compares this key with the one it knows, so a false server is found out.
        let link = reqwest::Url::parse_with_params("sonora://approve", [("server", &*info.id), ("key", &info.pin), ("request", &request), ("device", device)])?;
        let known = !info.pin.is_empty();
        ensure!(known, "Sign in with your password on this server.");
        Ok(Self { http: client(trust(&info.pin)?)?, address: address.trim().to_owned(), secret, link: link.into(), info })
    }

    /// Returns nothing while nobody has approved this device yet.
    pub async fn ask(&self) -> Result<Option<Config>> {
        let r = self.http.post(format!("{}/api/v1/claim", resolve(&self.address))).json(&json!({"secret": self.secret})).send().await.map_err(unreachable)?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v = checked(r).await?.json::<Value>().await?;
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Ok(Some(Config { id: self.info.id.clone(), name: self.info.name.clone(), address: self.address.clone(), username: text("username"), token: text("token"), door: text("door"), pin: Some(self.info.pin.clone()) }))
    }
}

/// The black and white squares of a QR code, a text of 0 and 1 for each row.
pub fn qr(text: &str) -> Result<Vec<String>> {
    let q = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).map_err(|e| anyhow!("{e}"))?;
    Ok((0..q.size()).map(|y| (0..q.size()).map(|x| if q.get_module(x, y) { '1' } else { '0' }).collect()).collect())
}

pub struct Link {
    pub address: String,
    pub code: String,
    pub pin: String,
    /// Set when the server can be reached from elsewhere.
    pub door: Option<String>,
    pub other: Option<String>,
}

/// Reads a sign-in link, from a QR code or pasted.
pub fn read_link(link: &str) -> Option<Link> {
    let u = reqwest::Url::parse(link.trim()).ok().filter(|u| u.scheme() == "sonora" && u.host_str() == Some("join"))?;
    let get = |k: &str| u.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let l = Link { address: get("address")?, code: get("code")?, pin: Pin::parse(&get("key")?)?.to_string(), door: get("door"), other: get("other") };
    // Only a host and a port, so that what the person sees is where the app goes.
    (is_address(&l.address) && l.other.as_deref().is_none_or(is_address) && l.code.len() == 32 && l.code.bytes().all(|b| b.is_ascii_hexdigit())).then_some(l)
}

fn is_address(a: &str) -> bool {
    !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b))
}

/// Signs in with a link that another device showed.
pub async fn join(link: &str, device: &str, progress: impl FnOnce(Arc<RwLock<String>>)) -> Result<Config> {
    let Link { address, code, pin, door, other } = read_link(link).ok_or_else(|| anyhow!("This is not a sign-in code of a Sonora server."))?;
    let http = patient_client(trust(&pin)?)?;
    let from_afar = door.is_some() || other.is_some();
    let way = Way::new(address.clone(), None, http.clone(), Pin::parse(&pin).expect("read before"), door.as_deref().and_then(Door::parse), true)?;
    way.set_other(other);
    let base = way.base();
    progress(way.progress());
    way.reach().await.map_err(|e| if from_afar || e.to_string() != UNREACHABLE { e } else { anyhow!("The server is not on this network, and this code only works there. For a code that works anywhere, listening away from home has to be on when it is made.") })?;
    let i = info(&http, &base).await?;
    let r = http.post(format!("{base}/api/v1/join")).json(&json!({"code": code, "device": device})).send().await.map_err(unreachable)?;
    let v = checked(r).await?.json::<Value>().await?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    Ok(Config { id: i.id, name: i.name, address, username: text("username"), token: text("token"), door: text("door"), pin: Some(pin) })
}

fn load<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

impl Server {
    /// `dir` keeps this server's library on the device, so it opens at once and also offline.
    pub fn new(config: Config, dir: &Path, away: bool) -> Result<Self> {
        let dir = dir.join("servers").join(&config.id);
        let _ = std::fs::create_dir_all(&dir);
        // Without a key there is nothing to trust, so a sign-in from before encryption reaches no server.
        let tls = match &config.pin {
            Some(p) => trust(p)?,
            None => sonora_trust::only(Pin([0; 32]))?,
        };
        let mut library: Library = load(&dir.join("library.json"));
        library.tracks.retain(|_, t| safe(t));
        if library.knows != KNOWS {
            (library.rev, library.epoch) = (0, -1);
        }
        let mut user: UserData = load(&dir.join("user.json"));
        let (whose, mut positions): (String, Vec<Progress>) = load(&dir.join("positions.json"));
        if whose != config.username {
            positions.clear(); // someone else was signed in here before
        }
        user.add_positions(&positions);
        let http = patient_client(tls.clone())?;
        let way = match config.pin.as_deref().and_then(Pin::parse) {
            Some(pin) => {
                let address = load::<Option<String>>(&dir.join("address.json")).unwrap_or_else(|| config.address.clone());
                let w = Way::new(address, Some(config.id.clone()), http.clone(), pin, Door::parse(&config.door), away && user.away)?;
                w.set_other(user.other.clone().filter(|a| is_address(a)));
                w.set_spot(load(&dir.join("spot.json")));
                Some(w)
            }
            None => None,
        };
        Ok(Self {
            library: RwLock::new(Arc::new(library)),
            user: RwLock::new(user),
            way,
            plays: Mutex::new(load(&dir.join("plays.json"))),
            positions: Mutex::new(positions),
            problem: RwLock::new("Connecting".into()),
            http,
            ups: AtomicU64::new(0),
            tls: Arc::new(tls),
            config,
            dir,
        })
    }

    /// Where the server is on its home network, which can differ from the address it was added with.
    pub fn address(&self) -> String {
        self.way.as_ref().map_or_else(|| self.config.address.clone(), Way::address)
    }

    pub fn base(&self) -> String {
        self.way.as_ref().map_or_else(|| resolve(&self.config.address), Way::base)
    }

    /// Whether this device may look for the server over the public network, as its owner chose.
    pub fn allow_away(&self, on: bool) {
        if let Some(w) = &self.way {
            w.allow(on && self.user.read().unwrap().away);
        }
    }

    pub fn is_away(&self) -> bool {
        self.way.as_ref().is_some_and(Way::is_away)
    }

    pub fn network_changed(&self) {
        if let Some(w) = &self.way {
            w.network_changed();
        }
    }

    /// What it is doing while it connects.
    pub fn explain_connecting(&self) -> Option<String> {
        self.way.as_ref().and_then(Way::problem)
    }

    /// Adds why the connection from elsewhere failed.
    pub fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        match self.way.as_ref().and_then(Way::problem) {
            Some(p) if e.to_string() == UNREACHABLE => anyhow!(p),
            _ => e,
        }
    }

    /// An address without encryption, for speakers that fetch a song with a signed link. Only at home.
    pub fn plain(&self) -> Option<String> {
        let w = self.way.as_ref().filter(|w| !w.is_away())?;
        Some(resolve(&w.address()).replacen("https:", "http:", 1))
    }

    pub async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Response> {
        checked(self.send(method, path, body).await?).await
    }

    /// Like [`Self::request`], but an answer that says no is not an error.
    pub(crate) async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Result<Response> {
        ensure!(self.config.pin.is_some(), SIGN_IN);
        let mut r = self.http.request(method, format!("{}/api/v1{path}", self.base())).bearer_auth(&self.config.token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.send().await.map_err(unreachable)
    }

    /// Asks for a file, or for the rest of it after `from` bytes.
    pub async fn request_from(&self, path: &str, from: u64) -> Result<Response> {
        ensure!(self.config.pin.is_some(), SIGN_IN);
        let mut r = self.http.get(format!("{}/api/v1{path}", self.base())).bearer_auth(&self.config.token);
        if from > 0 {
            r = r.header("range", format!("bytes={from}-"));
        }
        checked(r.send().await.map_err(unreachable)?).await
    }

    fn save<T: Serialize>(&self, name: &str, value: &T) {
        if let Err(e) = serde_json::to_vec(value).map_err(anyhow::Error::from).and_then(|b| Ok(write_atomic(&self.dir.join(name), &b)?)) {
            tracing::warn!("cannot save {name}: {e}");
        }
    }

    /// Fetches what changed. Returns true when there was something new.
    pub async fn sync(&self) -> Result<bool> {
        let old = self.library.read().unwrap().clone();
        let r = self.request(Method::GET, &format!("/library?since={}&epoch={}", old.rev, old.epoch), None).await?;
        let c: Changes = r.json().await?;
        let changed = c.rev != old.rev || c.epoch != old.epoch;
        if changed {
            let mut tracks = if c.full { HashMap::new() } else { old.tracks.clone() };
            c.removed.iter().for_each(|id| drop(tracks.remove(id)));
            tracks.extend(c.tracks.into_iter().filter(safe).map(|t| (t.id.clone(), t)));
            let lib = Arc::new(Library { rev: c.rev, epoch: c.epoch, libraries: c.libraries, artists: c.artists, tracks, knows: KNOWS });
            self.save("library.json", &*lib);
            *self.library.write().unwrap() = lib;
        }
        self.sync_user().await?;
        self.send_plays().await?;
        let now = self.address();
        if now != load::<Option<String>>(&self.dir.join("address.json")).unwrap_or_else(|| self.config.address.clone()) {
            self.save("address.json", &Some(now));
        }
        Ok(changed)
    }

    pub async fn sync_user(&self) -> Result<()> {
        if let Err(e) = self.send_positions().await {
            tracing::debug!("positions wait: {e:#}");
        }
        let u: UserData = self.request(Method::GET, "/user-data", None).await?.json().await?;
        self.save("user.json", &u);
        if let Some(w) = &self.way {
            w.set_other(u.other.clone().filter(|a| is_address(a)));
            if let Some(spot) = &u.spot {
                self.keep_spot(w, spot).await;
            }
        }
        let mut user = self.user.write().unwrap();
        *user = u;
        user.add_positions(&self.positions.lock().unwrap());
        Ok(())
    }

    /// Shows a position at once, and keeps it on the device until the server has it.
    pub fn add_position(&self, p: Progress) {
        let now = p.clone();
        let mut all = self.positions.lock().unwrap();
        all.retain(|x| x.track != p.track);
        all.push(p);
        self.save("positions.json", &(&self.config.username, &*all));
        drop(all);
        self.user.write().unwrap().add_positions(&[now]); // last, so that a sync at this moment cannot lose it
    }

    /// The server keeps the newest position of each track, so a late one does no harm.
    pub async fn send_positions(&self) -> Result<()> {
        let waiting = self.positions.lock().unwrap().clone();
        for p in waiting {
            let r = self.send(Method::PUT, "/progress", Some(json!(p))).await?;
            // A track that is gone from the server would be refused forever.
            if r.status() != StatusCode::NOT_FOUND {
                checked(r).await?;
            }
            let mut all = self.positions.lock().unwrap();
            all.retain(|x| x.track != p.track || x.at != p.at);
            self.save("positions.json", &(&self.config.username, &*all));
        }
        Ok(())
    }

    /// Remembers where the server is and says so, and then the server needs no note for this device.
    async fn keep_spot(&self, w: &Way, spot: &Spot) {
        let file = self.dir.join("spot.json");
        if load::<Option<Spot>>(&file).as_ref() != Some(spot) {
            // The server relies on this, so it must survive a power cut.
            let kept = serde_json::to_vec(spot).map_err(anyhow::Error::from).and_then(|b| {
                write_atomic(&file, &b)?;
                Ok(std::fs::OpenOptions::new().write(true).open(&file)?.sync_all()?)
            });
            if let Err(e) = kept {
                return tracing::warn!("cannot save where the server is: {e:#}");
            }
        }
        w.set_spot(Some(spot.clone()));
        // Without this, the server simply goes on leaving notes.
        if let Err(e) = self.request(Method::POST, "/me/spot", Some(json!({"id": spot.id()}))).await {
            tracing::debug!("cannot tell the server what is kept: {e:#}");
        }
    }

    /// Plays are kept on the device until the server has them.
    pub fn add_play(&self, p: Play) {
        let mut plays = self.plays.lock().unwrap();
        plays.push(p);
        self.save("plays.json", &*plays);
    }

    pub async fn send_plays(&self) -> Result<()> {
        let batch = self.plays.lock().unwrap().clone();
        if batch.is_empty() {
            return Ok(());
        }
        self.request(Method::POST, "/plays", Some(json!(batch))).await?;
        let mut plays = self.plays.lock().unwrap();
        plays.retain(|p| !batch.iter().any(|b| b.id == p.id));
        self.save("plays.json", &*plays);
        Ok(())
    }

    /// Deletes the saved lists after the server signed this device out. Returns false when there were none.
    /// Plays and positions that the server does not have yet stay, for when the person signs in again.
    pub fn clear(&self) -> bool {
        let mut any = false;
        for f in ["library.json", "user.json", "heard.json", "podcasts.json", "spot.json"] {
            any |= std::fs::remove_file(self.dir.join(f)).is_ok();
        }
        any |= !self.library.read().unwrap().tracks.is_empty();
        *self.library.write().unwrap() = Default::default();
        *self.user.write().unwrap() = Default::default();
        any
    }

    pub fn forget(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_server_stay_in_their_folder() {
        for bad in ["", "..", "../x", "a/b", "a\\b", ".profile", "C:x", "a\0b"] {
            assert!(!is_file_name(bad), "{bad}");
        }
        assert!(is_file_name("ep-0a1b.flac"));
    }

    #[test]
    fn links_say_where_they_lead() {
        let (code, key) = ("a".repeat(32), "b".repeat(64));
        let read = |address: &str| read_link(&format!("sonora://join?address={address}&code={code}&key={key}")).map(|l| l.address);
        assert_eq!(read("192.168.1.10:4747").as_deref(), Some("192.168.1.10:4747"));
        for bad in ["", "home@evil.example", "a/b", "a%20b", "a%23b"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert!(read_link(&format!("sonora://join?address=a&code={code}")).is_none(), "a link without a key");
        assert!(read_request(&format!("sonora://join?server=a&key={key}&request=b&device=c")).is_none());
        assert_eq!((resolve("10.0.0.2"), resolve("http://10.0.0.2:80"), resolve("https://a.example/")), ("https://10.0.0.2:4747".into(), "https://10.0.0.2:80".into(), "https://a.example".into()));
    }
}
