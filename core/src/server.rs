//! One signed-in server: its address, its part of the library, and requests to it.

use crate::library::{LibraryInfo, Track};
use crate::{tunnel, write_atomic};
use anyhow::{Result, anyhow, bail};
use reqwest::{Client, Method, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::OnceCell;

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    /// The server's own id, so adding the same server twice is noticed.
    pub id: String,
    pub name: String,
    pub address: String,
    pub username: String,
    pub token: String,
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
}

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
    /// The server can keep songs from other servers in a playlist.
    #[serde(default, rename = "mixedPlaylists")]
    pub mixed_playlists: bool,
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
}

pub struct Server {
    pub config: Config,
    pub library: RwLock<Arc<Library>>,
    pub user: RwLock<UserData>,
    /// Why the server cannot be used now. Empty when it is online.
    pub problem: RwLock<String>,
    pub plays: Mutex<Vec<Play>>,
    http: Client,
    base: OnceCell<String>,
    dir: PathBuf,
}

/// Turns what a person types into a base address. Server codes go through a tunnel.
pub async fn resolve(address: &str) -> Result<String> {
    let a = address.trim().trim_end_matches('/');
    if a.starts_with("sonora:") || (a.len() == 64 && a.bytes().all(|b| b.is_ascii_hexdigit())) {
        return tunnel::open(a).await;
    }
    if a.starts_with("https://") || a.starts_with("http://") {
        return Ok(a.to_owned());
    }
    let has_port = a.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
    Ok(if has_port { format!("http://{a}") } else { format!("http://{a}:4747") })
}

pub async fn checked(r: Response) -> Result<Response> {
    if r.status().is_success() {
        return Ok(r);
    }
    let status = r.status();
    let msg = r.json::<Value>().await.ok().and_then(|v| v["error"].as_str().map(str::to_owned));
    bail!(msg.unwrap_or_else(|| format!("The server answered with an error ({status}).")))
}

fn unreachable(_: reqwest::Error) -> anyhow::Error {
    anyhow!("The server cannot be reached.")
}

pub async fn info(http: &Client, base: &str) -> Result<Info> {
    let r = checked(http.get(format!("{base}/api/v1/server")).send().await.map_err(unreachable)?).await?;
    r.json().await.map_err(|_| anyhow!("This address does not lead to a Sonora server."))
}

/// Signs in, or makes the first account when the server is new.
pub async fn sign_in(http: &Client, address: &str, username: &str, password: &str, device: &str) -> Result<(Config, String)> {
    let base = resolve(address).await?;
    let i = info(http, &base).await?;
    let path = if i.setup_required { "setup" } else { "login" };
    let r = http
        .post(format!("{base}/api/v1/{path}"))
        .json(&json!({"username": username, "password": password, "device": device}))
        .send()
        .await
        .map_err(unreachable)?;
    let token = checked(r).await?.json::<Value>().await?["token"].as_str().unwrap_or_default().to_owned();
    Ok((Config { id: i.id, name: i.name, address: address.trim().to_owned(), username: username.trim().to_owned(), token }, base))
}

fn load<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

impl Server {
    /// `dir` keeps this server's library on the device, so it opens at once and also offline.
    pub fn new(config: Config, http: Client, dir: &Path, base: Option<String>) -> Self {
        let dir = dir.join("servers").join(&config.id);
        let _ = std::fs::create_dir_all(&dir);
        Self {
            library: RwLock::new(Arc::new(load(&dir.join("library.json")))),
            user: RwLock::new(load(&dir.join("user.json"))),
            plays: Mutex::new(load(&dir.join("plays.json"))),
            problem: RwLock::new("Connecting".into()),
            base: OnceCell::new_with(base),
            config, http, dir,
        }
    }

    pub async fn base(&self) -> Result<&str> {
        Ok(self.base.get_or_try_init(|| resolve(&self.config.address)).await?)
    }

    pub async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Result<Response> {
        let mut r = self.http.request(method, format!("{}/api/v1{path}", self.base().await?)).bearer_auth(&self.config.token);
        if let Some(b) = body {
            r = r.json(&b);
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
            tracks.extend(c.tracks.into_iter().map(|t| (t.id.clone(), t)));
            let lib = Arc::new(Library { rev: c.rev, epoch: c.epoch, libraries: c.libraries, artists: c.artists, tracks });
            self.save("library.json", &*lib);
            *self.library.write().unwrap() = lib;
        }
        self.sync_user().await?;
        self.send_plays().await?;
        Ok(changed)
    }

    pub async fn sync_user(&self) -> Result<()> {
        let u: UserData = self.request(Method::GET, "/user-data", None).await?.json().await?;
        self.save("user.json", &u);
        *self.user.write().unwrap() = u;
        Ok(())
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

    pub fn forget(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
