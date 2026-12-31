//! Podcasts in the app: the shows of every server, and episodes as songs that the player understands.

use crate::library::{Chapter, Song, Source, Track};
use crate::server::{Config, Progress, Server};
use crate::{Sonora, now_ms, write_atomic};
use anyhow::{Result, anyhow, bail};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::watch;

/// A show as one server describes it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Show {
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub link: String,
    pub art: String,
    pub categories: Vec<String>,
    pub explicit: bool,
    pub rev: i64,
    pub error: String,
    /// When it was followed, or 0.
    pub followed: i64,
    #[serde(default)]
    pub episodes: Vec<Episode>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub id: String,
    pub title: String,
    /// The start of the notes.
    pub summary: String,
    pub published: i64,
    pub duration_ms: i64,
    pub ext: String,
    pub season: i64,
    pub number: i64,
    pub kind: String,
    pub explicit: bool,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
}

/// A show in the directory, not opened yet.
#[derive(Clone, Debug, Deserialize)]
pub struct Found {
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: String,
    pub image: String,
    pub category: String,
}

/// A show together with the server it is read from.
#[derive(Clone, Debug)]
pub struct ShowOn {
    pub server: String,
    pub show: Show,
}

#[derive(Default)]
struct Data {
    shows: Vec<ShowOn>,
    /// Places of an episode in `shows`.
    episodes: HashMap<String, Vec<(usize, usize)>>,
}

impl Data {
    fn new(shows: Vec<ShowOn>) -> Self {
        let mut episodes: HashMap<String, Vec<_>> = HashMap::new();
        for (i, s) in shows.iter().enumerate() {
            for (j, e) in s.show.episodes.iter().enumerate() {
                episodes.entry(e.id.clone()).or_default().push((i, j));
            }
        }
        Self { shows, episodes }
    }
}

/// What this device does on its own.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Local {
    /// Shows whose new episodes are downloaded, and since when.
    auto: HashMap<String, i64>,
    /// Episodes that were downloaded that way. They are removed once played.
    fetched: HashSet<String>,
}

pub struct Store {
    dir: PathBuf,
    data: RwLock<Arc<Data>>,
    /// Shows that were opened without following them.
    opened: Mutex<HashSet<String>>,
    local: Mutex<Local>,
    changes: watch::Sender<u64>,
}

/// Episode ids are the same on every server, so the id is also the song key.
pub fn is_episode(key: &str) -> bool {
    key.starts_with("ep-")
}

/// Near its end an episode counts as played, and the next time it starts from the beginning.
pub fn ended(song: &Song, ms: i64) -> (i64, bool) {
    let total = song.track().duration_ms;
    let rest = (total * 3 / 100).max((total / 10).min(30_000));
    if is_episode(&song.key) && total > 0 && ms >= total - rest { (0, true) } else { (ms, false) }
}

fn read<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write<T: Serialize>(path: &Path, value: &T) {
    if let Err(e) = serde_json::to_vec(value).map_err(anyhow::Error::from).and_then(|b| Ok(write_atomic(path, &b)?)) {
        tracing::warn!("cannot save {}: {e}", path.display());
    }
}

impl Store {
    pub fn open(dir: &Path, servers: &[Config]) -> Self {
        let mut shows = vec![];
        for s in servers {
            let list: Vec<Show> = read(&dir.join("servers").join(&s.id).join("podcasts.json"));
            shows.extend(list.into_iter().map(|show| ShowOn { server: s.id.clone(), show }));
        }
        Self {
            dir: dir.to_owned(),
            data: RwLock::new(Arc::new(Data::new(shows))),
            opened: Default::default(),
            local: Mutex::new(read(&dir.join("podcasts.json"))),
            changes: watch::channel(0).0,
        }
    }

    pub fn changed(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// Counts up whenever shows, episodes or positions change.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn data(&self) -> Arc<Data> {
        self.data.read().unwrap().clone()
    }

    /// Replaces the shows of one server.
    fn put(&self, server: &str, list: Vec<Show>) {
        {
            let mut data = self.data.write().unwrap();
            let others = data.shows.iter().filter(|s| s.server != server).cloned();
            *data = Arc::new(Data::new(others.chain(list.iter().map(|show| ShowOn { server: server.into(), show: show.clone() })).collect()));
        }
        let folder = self.dir.join("servers").join(server);
        if folder.is_dir() {
            let opened = self.opened.lock().unwrap().clone();
            write(&folder.join("podcasts.json"), &list.iter().filter(|s| s.followed > 0 || !opened.contains(&s.id)).collect::<Vec<_>>());
        }
        self.changed();
    }

    /// Drops the shows of a server that signed this device out.
    pub(crate) fn forget(&self, server: &str) {
        {
            let mut data = self.data.write().unwrap();
            *data = Arc::new(Data::new(data.shows.iter().filter(|s| s.server != server).cloned().collect()));
        }
        self.changed();
    }

    fn on(&self, server: &str) -> Vec<Show> {
        self.data().shows.iter().filter(|s| s.server == server).map(|s| s.show.clone()).collect()
    }

    pub fn song(&self, id: &str) -> Option<Arc<Song>> {
        let d = self.data();
        let sources = d.episodes.get(id)?.iter().map(|(i, j)| source(&d.shows[*i], &d.shows[*i].show.episodes[*j])).collect();
        Some(Arc::new(Song { key: id.into(), sources }))
    }

    /// The show an episode belongs to.
    pub fn show_of(&self, id: &str) -> Option<String> {
        if !is_episode(id) {
            return None;
        }
        let d = self.data();
        d.episodes.get(id).map(|p| d.shows[p[0].0].show.id.clone())
    }

    fn save_local(&self, change: impl FnOnce(&mut Local)) {
        let mut l = self.local.lock().unwrap();
        change(&mut l);
        write(&self.dir.join("podcasts.json"), &*l);
    }
}

fn source(on: &ShowOn, e: &Episode) -> Source {
    let s = &on.show;
    Source {
        server: on.server.clone(),
        audiobook: true, // positions are kept, as for audiobooks
        track: Track {
            id: e.id.clone(), library: 0, title: e.title.clone(), artist: s.title.clone(), album: s.title.clone(), album_artist: s.title.clone(),
            track_no: e.number as i32, disc_no: e.season as i32, year: 0, genre: "Podcast".into(), duration_ms: e.duration_ms,
            codec: e.ext.clone(), sample_rate: 0, bit_depth: 0, channels: 2, bitrate: 0, lossless: matches!(e.ext.as_str(), "flac" | "wav"),
            gain: None, album_gain: None, art: s.art.clone(), added: e.published, size: 0, ext: e.ext.clone(), peak: None, chapters: e.chapters.clone(),
        },
    }
}

impl Sonora {
    fn online(&self) -> Vec<Arc<Server>> {
        self.servers().into_iter().filter(|s| s.problem.read().unwrap().is_empty()).collect()
    }

    /// Shows of all servers. One that several servers follow appears once.
    /// While a server cannot be reached, only the downloaded episodes of its shows are there.
    pub fn shows(&self) -> Vec<ShowOn> {
        let d = self.podcasts.data();
        let online: HashSet<String> = self.online().iter().map(|s| s.config.id.clone()).collect();
        let known: HashSet<String> = self.servers().iter().map(|s| s.config.id.clone()).collect();
        let mut out: Vec<ShowOn> = vec![];
        let mut downloaded = None;
        for s in d.shows.iter().filter(|s| known.contains(&s.server)) {
            let s = &if self.is_away(&s.server) {
                let have = downloaded.get_or_insert_with(|| self.downloaded_episodes());
                let mut s = s.clone();
                s.show.episodes.retain(|e| have.contains(&e.id));
                if s.show.episodes.is_empty() {
                    continue;
                }
                Cow::Owned(s)
            } else {
                Cow::Borrowed(s)
            };
            match out.iter_mut().find(|o| o.show.id == s.show.id) {
                Some(o) => {
                    let followed = o.show.followed.max(s.show.followed);
                    // The copy that knows most episodes, from a server that answers when there is a choice.
                    let rank = |x: &ShowOn| (online.contains(&x.server), x.show.episodes.len());
                    if rank(s) > rank(o) {
                        *o = s.clone().into_owned();
                    }
                    o.show.followed = followed;
                }
                None => out.push(s.clone().into_owned()),
            }
        }
        out.sort_by_key(|s| s.show.title.to_lowercase());
        out
    }

    /// Position and whether it was played, from the server that heard last.
    pub fn episode_progress(&self) -> HashMap<String, Progress> {
        let mut out: HashMap<String, Progress> = HashMap::new();
        for s in self.servers() {
            for p in s.user.read().unwrap().progress.iter().filter(|p| is_episode(&p.track)) {
                if out.get(&p.track).is_none_or(|o| o.at < p.at) {
                    out.insert(p.track.clone(), p.clone());
                }
            }
        }
        out
    }

    /// Asks the online servers in turn, and gives the first answer.
    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Result<(Arc<Server>, Value)> {
        let mut last = anyhow!("No server is online.");
        for s in self.online() {
            let r = async { anyhow::Ok(s.request(method.clone(), path, body.clone()).await?.json().await?) };
            match r.await {
                Ok(v) => return Ok((s, v)),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    pub async fn search_podcasts(&self, text: &str, country: &str) -> Result<Vec<Found>> {
        let mut q = reqwest::Url::parse("http://x/podcasts/search")?;
        q.query_pairs_mut().append_pair("q", text).append_pair("country", country);
        let path = format!("{}?{}", q.path(), q.query().unwrap_or_default());
        Ok(serde_json::from_value(self.ask(Method::GET, &path, None).await?.1)?)
    }

    /// Opens a show by the address of its feed, and returns its id.
    pub async fn open_show(&self, url: &str) -> Result<String> {
        if let Some(s) = self.podcasts.data().shows.iter().find(|s| s.show.url == url) {
            return Ok(s.show.id.clone());
        }
        let (server, v) = self.ask(Method::POST, "/podcasts/open", Some(json!({"url": url}))).await?;
        let id = v["id"].as_str().unwrap_or_default().to_owned();
        self.podcasts.opened.lock().unwrap().insert(id.clone());
        self.fetch_show(&server, &id).await?;
        Ok(id)
    }

    async fn fetch_show(&self, s: &Server, id: &str) -> Result<()> {
        let show: Show = s.request(Method::GET, &format!("/podcasts/{id}"), None).await?.json().await?;
        let mut list = self.podcasts.on(&s.config.id);
        list.retain(|x| x.id != id);
        list.push(show);
        self.podcasts.put(&s.config.id, list);
        Ok(())
    }

    /// Fetches the shows that changed on one server.
    pub(crate) async fn sync_podcasts(&self, s: &Server) {
        if let Err(e) = self.try_sync_podcasts(s).await {
            tracing::warn!("podcasts of {}: {e:#}", s.config.name);
        }
        self.podcasts.changed(); // likes and positions may be new
        self.auto_download();
    }

    async fn try_sync_podcasts(&self, s: &Server) -> Result<()> {
        let heads: Vec<Show> = s.request(Method::GET, "/podcasts", None).await?.json().await?;
        let mut old: HashMap<String, Show> = self.podcasts.on(&s.config.id).into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut list = vec![];
        for h in heads {
            match old.remove(&h.id) {
                Some(o) if o.rev == h.rev => list.push(Show { episodes: o.episodes, ..h }),
                _ => list.push(s.request(Method::GET, &format!("/podcasts/{}", h.id), None).await?.json().await?),
            }
        }
        let opened = self.podcasts.opened.lock().unwrap().clone();
        // An open page of an unfollowed show stays usable.
        list.extend(old.into_values().filter(|o| opened.contains(&o.id)).map(|o| Show { followed: 0, ..o }));
        // Shows opened while this ran would be lost, so take them over.
        for x in self.podcasts.on(&s.config.id) {
            if opened.contains(&x.id) && !list.iter().any(|l| l.id == x.id) {
                list.push(x);
            }
        }
        let key = |l: &[Show]| {
            let mut k: Vec<_> = l.iter().map(|s| (s.id.clone(), s.rev, s.followed, s.error.clone())).collect();
            k.sort();
            k
        };
        if key(&list) != key(&self.podcasts.on(&s.config.id)) {
            self.podcasts.put(&s.config.id, list);
        }
        Ok(())
    }

    fn servers_with(&self, show: &str) -> Vec<Arc<Server>> {
        let d = self.podcasts.data();
        self.servers().into_iter().filter(|s| d.shows.iter().any(|x| x.server == s.config.id && x.show.id == show)).collect()
    }

    pub async fn follow_show(&self, id: &str, on: bool) -> Result<()> {
        let mut servers = self.servers_with(id);
        if servers.is_empty() {
            bail!("Open this podcast again first.");
        }
        if on {
            servers.truncate(1);
        }
        self.podcasts.opened.lock().unwrap().insert(id.into());
        for s in &servers {
            s.request(if on { Method::PUT } else { Method::DELETE }, &format!("/podcasts/{id}/follow"), None).await?;
            let mut list = self.podcasts.on(&s.config.id);
            list.iter_mut().filter(|x| x.id == id).for_each(|x| x.followed = if on { now_ms() } else { 0 });
            self.podcasts.put(&s.config.id, list);
        }
        if !on {
            self.set_auto_download(id, false);
            let liked = self.liked();
            let episodes = self.shows().into_iter().filter(|s| s.show.id == id).flat_map(|s| s.show.episodes);
            let unwanted: Vec<_> = episodes.map(|e| e.id).filter(|e| !liked.contains(e)).collect();
            self.remove_downloads(&unwanted);
        }
        Ok(())
    }

    /// Reads the feed again now.
    pub async fn refresh_show(&self, id: &str) -> Result<()> {
        for s in self.servers_with(id) {
            s.request(Method::POST, &format!("/podcasts/{id}/refresh"), None).await?;
            self.fetch_show(&s, id).await?;
        }
        Ok(())
    }

    /// The whole notes of an episode. The last known text is used offline.
    pub async fn episode_notes(&self, id: &str) -> Result<String> {
        let song = self.podcasts.song(id).ok_or_else(|| anyhow!("This episode is no longer available."))?;
        let file = self.dir.join("cache").join(format!("{id}.notes"));
        let mut last = anyhow!("no server");
        for c in &song.sources {
            let r = async {
                let v: Value = self.server(&c.server)?.request(Method::GET, &format!("/episodes/{id}"), None).await?.json().await?;
                anyhow::Ok(v["description"].as_str().unwrap_or_default().to_owned())
            };
            match r.await {
                Ok(t) => {
                    let _ = write_atomic(&file, t.as_bytes());
                    return Ok(t);
                }
                Err(e) => last = e,
            }
        }
        std::fs::read_to_string(file).map_err(|_| last)
    }

    /// Marks episodes as played or not played.
    pub async fn set_played(&self, ids: &[String], played: bool) -> Result<()> {
        for song in ids.iter().filter_map(|id| self.podcasts.song(id)) {
            for c in &song.sources {
                let s = self.server(&c.server)?;
                let p = Progress { track: song.key.clone(), position_ms: 0, at: now_ms(), played };
                s.request(Method::PUT, "/progress", Some(json!(p))).await?;
                let mut u = s.user.write().unwrap();
                u.progress.retain(|x| x.track != p.track);
                u.progress.push(p);
            }
        }
        self.podcasts.changed();
        Ok(())
    }

    // ---- Downloads ----

    pub fn auto_downloads(&self, show: &str) -> bool {
        self.podcasts.local.lock().unwrap().auto.contains_key(show)
    }

    pub fn set_auto_download(&self, show: &str, on: bool) {
        self.podcasts.save_local(|l| {
            if on { l.auto.entry(show.into()).or_insert(now_ms()); } else { l.auto.remove(show); }
        });
        self.podcasts.changed();
    }

    /// Downloads new episodes of the chosen shows, and removes those that were played.
    fn auto_download(&self) {
        let local = self.podcasts.local.lock().unwrap().clone();
        if local.auto.is_empty() && local.fetched.is_empty() {
            return;
        }
        let progress = self.episode_progress();
        let played = |id: &str| progress.get(id).is_some_and(|p| p.played);
        let shows = self.shows();
        let new: Vec<String> = shows
            .iter()
            .filter_map(|s| Some((s, *local.auto.get(&s.show.id)?)))
            .flat_map(|(s, since)| s.show.episodes.iter().filter(move |e| e.published > since))
            .filter(|e| !played(&e.id) && !local.fetched.contains(&e.id))
            .map(|e| e.id.clone())
            .collect();
        let current = self.player().state().borrow().current.as_ref().map(|i| i.song.key.clone());
        let done: Vec<String> = local.fetched.iter().filter(|id| played(id) && current.as_ref() != Some(id)).cloned().collect();
        let done: Vec<String> = done.into_iter().filter(|id| self.podcasts.song(id).is_some_and(|s| self.is_downloaded(&s))).collect();
        if !done.is_empty() {
            self.remove_downloads(&done);
        }
        if !new.is_empty() {
            self.download(&new);
            self.podcasts.save_local(|l| l.fetched.extend(new));
        }
    }

    // ---- For the player ----

    /// The real size of a file. Feeds often give a wrong one, so the server is asked for episodes.
    pub(crate) async fn file_size(&self, c: &Source) -> Result<i64> {
        if !is_episode(&c.track.id) {
            return Ok(c.track.size);
        }
        let v: Value = self.server(&c.server)?.request(Method::GET, &format!("/episodes/{}/size", c.track.id), None).await?.json().await?;
        v["size"].as_i64().ok_or_else(|| anyhow!("This episode could not be read."))
    }

    /// A long episode takes a while to arrive on the server, and only then has a waveform.
    pub(crate) async fn episode_waveform(&self, c: &Source) -> Result<Vec<u8>> {
        let mut tries = 0;
        loop {
            match self.cached(&format!("{}.wave", c.track.id), &c.server, &format!("/tracks/{}/waveform", c.track.id)).await {
                Err(e) if tries < 20 && e.to_string().contains("still arriving") => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                r => return r,
            }
        }
    }
}
