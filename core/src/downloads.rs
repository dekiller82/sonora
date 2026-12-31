//! Fetches songs to keep on this device. What is left to do is saved, so it goes on after a restart,
//! and a file that was interrupted goes on from where it stopped.
//! Playlists can stay downloaded: their new songs come by themselves, and songs that leave them go away.

use crate::library::{Song, Source, Track};
use crate::podcasts::is_episode;
use crate::server::Server;
use crate::sonora::{Event, Sonora};
use crate::write_atomic;
use anyhow::{Result, bail, ensure};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode, header};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// After each such part the file is written through to the disk. Only whole parts are trusted later, because the last
/// bytes of a file can be missing after a power cut even though its length is right.
const SAFE: u64 = 4 << 20;

/// Stands for the liked songs among the playlists that stay downloaded. They are on every server, so it has none.
pub const LIKED: &str = "liked";

/// A playlist that stays downloaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub server: String,
    pub id: String,
}

/// A song to download, by the id on its server, because its tags may change while it waits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Job {
    server: String,
    id: String,
    /// The version of the file on the server that the `.part` file is from.
    #[serde(default)]
    tag: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// The person allowed downloads over connections that count data.
    mobile: bool,
    jobs: Vec<Job>,
    kept: Vec<Kept>,
    /// Songs that are here, or will be, only because of the playlists in `kept`. The person did not
    /// choose these one by one, so they may go again.
    auto: HashSet<String>,
}

/// Names a song in [`Saved::auto`]. Neither part can have a slash.
fn name(server: &str, id: &str) -> String {
    format!("{server}/{id}")
}

pub(crate) struct Queue {
    file: PathBuf,
    saved: Mutex<Saved>,
    /// Whether the connection counts data. Phones do not download before this is known.
    metered: Mutex<Option<bool>>,
    /// Wakes the download loop, and makes it look again whether to go on.
    poke: watch::Sender<()>,
    /// A playlist or the library may have changed since the last look at what to keep.
    stale: AtomicBool,
    /// One look at a time.
    looking: Mutex<()>,
}

impl Queue {
    pub fn open(dir: &Path, phone: bool) -> Self {
        let file = dir.join("downloads.json");
        let saved: Saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Parts that nothing will finish.
        for s in std::fs::read_dir(dir.join("downloads")).into_iter().flatten().flatten() {
            for f in std::fs::read_dir(s.path()).into_iter().flatten().flatten() {
                let p = f.path();
                let wanted = |j: &Job| s.file_name() == *j.server && p.file_stem().is_some_and(|n| n == &*j.id);
                if p.extension().is_some_and(|e| e == "part") && !saved.jobs.iter().any(wanted) {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        Self { file, saved: Mutex::new(saved), metered: Mutex::new((!phone).then_some(false)), poke: watch::channel(()).0, stale: AtomicBool::new(true), looking: Mutex::new(()) }
    }

    pub fn poke(&self) {
        self.poke.send_replace(());
    }

    /// Something changed that can matter for playlists that stay downloaded.
    pub fn look_again(&self) {
        self.stale.store(true, SeqCst);
        self.poke();
    }

    /// Returns true when that is news.
    pub fn set_metered(&self, on: bool) -> bool {
        let news = self.metered.lock().unwrap().replace(on) != Some(on);
        self.poke();
        news
    }

    /// Whether the connection may be used. Without an answer from the person, mobile data is not.
    pub fn allowed(&self) -> bool {
        *self.metered.lock().unwrap() == Some(false) || self.saved.lock().unwrap().mobile
    }

    fn change<T>(&self, f: impl FnOnce(&mut Saved) -> T) -> T {
        let mut s = self.saved.lock().unwrap();
        let out = f(&mut s);
        if let Err(e) = serde_json::to_vec(&*s).map_err(anyhow::Error::from).and_then(|b| Ok(write_atomic(&self.file, &b)?)) {
            tracing::warn!("cannot save the downloads: {e:#}");
        }
        out
    }

    /// Takes out the jobs that `f` does not want to keep.
    pub fn retain(&self, f: impl Fn(&str, &str) -> bool) {
        if self.saved.lock().unwrap().jobs.iter().any(|j| !f(&j.server, &j.id)) {
            self.change(|s| s.jobs.retain(|j| f(&j.server, &j.id)));
            self.poke();
        }
    }

    /// Forgets what was kept from a server that was removed.
    pub fn forget(&self, server: &str) {
        self.change(|s| {
            s.jobs.retain(|j| j.server != server);
            s.kept.retain(|k| k.server != server);
            s.auto.retain(|n| n.split('/').next() != Some(server));
        });
        self.look_again();
    }

    fn job(&self, c: &Source) -> Option<Job> {
        self.saved.lock().unwrap().jobs.iter().find(|j| j.server == c.server && j.id == c.track.id).cloned()
    }

    fn set_tag(&self, c: &Source, tag: &str) {
        self.change(|s| s.jobs.iter_mut().filter(|j| j.server == c.server && j.id == c.track.id).for_each(|j| j.tag = tag.to_owned()));
    }
}

fn online(s: &Server) -> bool {
    s.problem.read().unwrap().is_empty()
}

impl Sonora {
    /// Whether songs may also be downloaded over connections that count data.
    pub fn mobile_downloads(&self) -> bool {
        self.queue.saved.lock().unwrap().mobile
    }

    pub fn set_mobile_downloads(&self, on: bool) {
        self.queue.change(|s| s.mobile = on);
        self.queue.poke();
        self.emit(Event::Downloads);
    }

    /// Whether downloads are left that wait for a connection that does not count data.
    pub fn downloads_wait(&self) -> bool {
        !self.queue.allowed() && !self.downloading().is_empty()
    }

    /// Songs still waiting to be downloaded.
    pub fn downloading(&self) -> Vec<String> {
        let jobs = self.queue.saved.lock().unwrap().jobs.clone();
        jobs.iter().filter_map(|j| self.song_by_id(&j.server, &j.id)).map(|s| s.key.clone()).collect()
    }

    pub fn download(&self, keys: &[String]) {
        let mut have: HashSet<String> = self.downloading().into_iter().collect();
        let songs: Vec<_> = keys.iter().filter_map(|k| self.song(k)).collect();
        let new: Vec<_> = songs.iter().filter(|s| !self.is_downloaded(s) && have.insert(s.key.clone())).map(|s| self.copy_now(s)).collect();
        let ids: HashSet<String> = songs.iter().flat_map(|x| &x.sources).map(|c| name(&c.server, &c.track.id)).collect();
        self.queue.change(|s| {
            s.jobs.extend(new.iter().map(|c| Job { server: c.server.clone(), id: c.track.id.clone(), tag: String::new() }));
            // From now on they stay, also when they leave their playlist.
            s.auto.retain(|n| !ids.contains(n));
        });
        self.queue.poke();
        self.emit(Event::Downloads);
    }

    /// The best copy that can be fetched now, or else the best one.
    fn copy_now<'a>(&self, song: &'a Song) -> &'a Source {
        song.sources.iter().find(|c| !self.is_away(&c.server)).unwrap_or(&song.sources[0])
    }

    /// Returns how many of these songs stay, because a playlist needs them that stays downloaded.
    pub fn remove_downloads(&self, keys: &[String]) -> usize {
        let _one = self.queue.looking.lock().unwrap();
        let needed: HashMap<_, _> = self.needed().0.into_iter().map(|s| (s.key.clone(), s)).collect();
        let songs: HashMap<String, Arc<Song>> = keys.iter().filter_map(|k| self.song(k)).map(|s| (s.key.clone(), s)).collect();
        let (stay, go): (Vec<_>, Vec<_>) = songs.values().partition(|s| needed.contains_key(&s.key));
        self.queue.change(|s| {
            for c in stay.iter().flat_map(|s| &s.sources) {
                let here = self.downloads.read().unwrap().contains(&(c.server.clone(), c.track.id.clone()));
                if here || s.jobs.iter().any(|j| j.server == c.server && j.id == c.track.id) {
                    s.auto.insert(name(&c.server, &c.track.id));
                }
            }
        });
        self.drop_songs(&go);
        let stay = stay.iter().filter(|s| self.is_downloaded(s) || s.sources.iter().any(|c| self.queue.job(c).is_some())).count();
        self.queue.look_again();
        self.emit(Event::Downloads);
        stay
    }

    fn drop_songs(&self, songs: &[&Arc<Song>]) {
        let ids: HashSet<String> = songs.iter().flat_map(|s| &s.sources).map(|c| name(&c.server, &c.track.id)).collect();
        if ids.is_empty() {
            return;
        }
        self.queue.change(|s| {
            s.jobs.retain(|j| !ids.contains(&name(&j.server, &j.id)));
            s.auto.retain(|n| !ids.contains(n));
        });
        self.queue.poke();
        for c in songs.iter().flat_map(|s| &s.sources) {
            self.delete_download(&c.server, &c.track);
        }
    }

    pub(crate) fn delete_download(&self, server: &str, t: &Track) {
        let path = self.track_path(server, t);
        let _ = std::fs::remove_file(path.with_extension("part"));
        let _ = std::fs::remove_file(path);
        self.downloads.write().unwrap().remove(&(server.to_owned(), t.id.clone()));
    }

    pub(crate) fn track_path(&self, server: &str, t: &Track) -> PathBuf {
        self.dir.join("downloads").join(server).join(format!("{}.{}", t.id, t.ext))
    }

    // ---- Playlists that stay downloaded ----

    pub fn kept(&self) -> Vec<Kept> {
        self.queue.saved.lock().unwrap().kept.clone()
    }

    /// Keeps a playlist downloaded. [`LIKED`] stands for the liked songs.
    pub fn keep(&self, k: Kept) {
        self.queue.change(|s| {
            if !s.kept.contains(&k) {
                s.kept.push(k);
            }
        });
        self.update_kept();
        self.emit(Event::Downloads);
    }

    /// Removes the songs again that nothing else needs.
    pub fn stop_keeping(&self, server: &str, id: &str) {
        self.queue.change(|s| s.kept.retain(|k| k.server != server || k.id != id));
        self.update_kept();
        self.emit(Event::Downloads);
    }

    /// The songs of all playlists that stay downloaded. The second value is false when a playlist cannot be read now, so
    /// that more songs may be needed.
    fn needed(&self) -> (Vec<Arc<Song>>, bool) {
        let kept = self.kept();
        let (mut out, mut seen, mut sure): (Vec<Arc<Song>>, HashSet<String>, bool) = (vec![], HashSet::new(), true);
        if kept.is_empty() {
            return (out, sure);
        }
        let (servers, playlists) = (self.servers(), self.playlists());
        for k in kept {
            let songs: Vec<Arc<Song>> = if k.id == LIKED {
                // Without likes, a server that cannot be asked may have been signed out.
                sure &= servers.iter().all(|s| online(s) || !s.user.read().unwrap().likes.is_empty());
                let mut l: Vec<_> = self.liked_at().into_iter().filter(|(key, _)| !is_episode(key)).collect();
                l.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
                l.iter().filter_map(|(key, _)| self.song(key)).collect()
            } else if let Some(p) = playlists.iter().find(|p| p.server == k.server && p.id == k.id) {
                p.songs.clone()
            } else {
                if servers.iter().any(|s| s.config.id == k.server && online(s)) {
                    // Deleted, or not shared any more.
                    self.queue.change(|s| s.kept.retain(|x| *x != k));
                } else {
                    sure = false;
                }
                continue;
            };
            out.extend(songs.into_iter().filter(|s| seen.insert(s.key.clone())));
        }
        (out, sure)
    }

    /// Queues the new songs of playlists that stay downloaded, and deletes those that left.
    fn update_kept(&self) {
        let _one = self.queue.looking.lock().unwrap();
        self.queue.stale.store(false, SeqCst);
        {
            let s = self.queue.saved.lock().unwrap();
            if s.kept.is_empty() && s.auto.is_empty() {
                return;
            }
        }
        let (needed, sure) = self.needed();
        let wanted: HashSet<String> = needed.iter().flat_map(|s| &s.sources).map(|c| name(&c.server, &c.track.id)).collect();
        let (jobs, auto) = {
            let s = self.queue.saved.lock().unwrap();
            (s.jobs.clone(), s.auto.clone())
        };
        let queued: HashSet<String> = jobs.iter().map(|j| name(&j.server, &j.id)).collect();
        // A song that is not in the library now may come back, for example after signing in again.
        let left: Vec<Arc<Song>> = auto
            .iter()
            .filter(|n| sure && !wanted.contains(*n))
            .filter_map(|n| n.split_once('/').and_then(|(server, id)| self.song_by_id(server, id)))
            .collect();
        let new: Vec<&Source> = needed
            .iter()
            .filter(|s| !self.is_downloaded(s) && !s.sources.iter().any(|c| queued.contains(&name(&c.server, &c.track.id))))
            .map(|s| self.copy_now(s))
            .collect();
        if left.is_empty() && new.is_empty() {
            return;
        }
        self.queue.change(|s| {
            for c in new {
                s.auto.insert(name(&c.server, &c.track.id));
                s.jobs.push(Job { server: c.server.clone(), id: c.track.id.clone(), tag: String::new() });
            }
        });
        self.drop_songs(&left.iter().collect::<Vec<_>>());
        self.queue.poke();
        self.emit(Event::Downloads);
    }

    /// The next song that can be fetched now.
    fn next_job(&self) -> Option<(Arc<Song>, Source)> {
        if !self.queue.allowed() {
            return None;
        }
        let jobs = self.queue.saved.lock().unwrap().jobs.clone();
        let servers = self.servers();
        let up = |id: &str| servers.iter().any(|s| s.config.id == id && online(s));
        let mut gone = vec![];
        let mut found = None;
        for j in jobs {
            let Some(song) = self.song_by_id(&j.server, &j.id) else {
                // A server that cannot be asked may still have it.
                if up(&j.server) {
                    gone.push(j);
                }
                continue;
            };
            let own = song.sources.iter().find(|c| c.server == j.server && c.track.id == j.id);
            // Another copy only takes over when the server is away for longer, so that a short drop costs nothing.
            let c = if self.is_away(&j.server) { self.copy_now(&song) } else { own.unwrap_or(&song.sources[0]) }.clone();
            if !up(&c.server) {
                continue;
            }
            if c.server != j.server || c.track.id != j.id {
                if let Some(old) = own {
                    let _ = std::fs::remove_file(self.track_path(&old.server, &old.track).with_extension("part"));
                }
                self.queue.change(|s| {
                    if let Some(x) = s.jobs.iter_mut().find(|x| **x == j) {
                        *x = Job { server: c.server.clone(), id: c.track.id.clone(), tag: String::new() };
                    }
                    if s.auto.remove(&name(&j.server, &j.id)) {
                        s.auto.insert(name(&c.server, &c.track.id));
                    }
                });
            }
            found = Some((song, c));
            break;
        }
        if !gone.is_empty() {
            for j in &gone {
                let _ = std::fs::remove_file(self.dir.join("downloads").join(&j.server).join(format!("{}.part", j.id)));
            }
            self.queue.change(|s| {
                s.jobs.retain(|j| !gone.contains(j));
                s.auto.retain(|n| !gone.iter().any(|j| *n == name(&j.server, &j.id)));
            });
        }
        found
    }

    /// Fetches what is missing of the file, and keeps it only when it is complete.
    async fn fetch(&self, c: &Source) -> Result<()> {
        let path = self.track_path(&c.server, &c.track);
        let part = path.with_extension("part");
        let expected = self.file_size(c).await? as u64;
        ensure!(expected > 0, "the server did not tell the size");
        tokio::fs::create_dir_all(path.parent().expect("has a parent")).await?;
        let tag = self.queue.job(c).map(|j| j.tag).unwrap_or_default();
        let server = self.server(&c.server)?;
        pull(&server, &format!("/tracks/{}/stream", c.track.id), &part, expected, &tag, |tag| self.queue.set_tag(c, tag), |_| {}).await?;
        tokio::fs::rename(&part, &path).await?;
        Ok(())
    }
}

/// Fetches what is missing of the file `part`, and fails when it is not complete afterwards. `tag` names the version that
/// the part is from. Calls `started` with the version when it starts over, and `arrived` with the bytes so far.
pub(crate) async fn pull(server: &Server, url: &str, part: &Path, expected: u64, tag: &str, started: impl Fn(&str), arrived: impl Fn(u64)) -> Result<()> {
    let here = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
    // At least one byte is always asked for, because the answer also tells which version the server has.
    let mut from = if tag.is_empty() || here > expected { 0 } else { here.min(expected - 1) / SAFE * SAFE };
    let mut r = server.request_from(url, from).await?;
    // Older versions of a file have another tag.
    if from > 0 && (r.status() != StatusCode::PARTIAL_CONTENT || tag_of(&r) != tag) {
        from = 0;
        if r.status() == StatusCode::PARTIAL_CONTENT {
            r = server.request(Method::GET, url, None).await?;
        }
    }
    if let Some(rest) = r.content_length() {
        ensure!(from + rest == expected, "the file changed on the server");
    }
    let mut file = tokio::fs::File::options().create(true).append(true).open(part).await?;
    file.set_len(from).await?;
    if from == 0 {
        // Only now, with an empty file, so that a tag never belongs to other bytes.
        started(&tag_of(&r));
    }
    let (mut body, mut size) = (r.bytes_stream(), from);
    while let Some(b) = body.next().await {
        let b = match b {
            Ok(b) => b,
            Err(e) => {
                file.flush().await?;
                return Err(e.into());
            }
        };
        file.write_all(&b).await?;
        let before = size;
        size += b.len() as u64;
        arrived(size);
        if size / SAFE > before / SAFE {
            file.sync_data().await?;
        }
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    let kept = tokio::fs::metadata(part).await?.len();
    if size != expected || kept != expected {
        if kept != size || size > expected {
            let _ = tokio::fs::remove_file(part).await;
        }
        bail!("the file should have {expected} bytes and has {kept}");
    }
    Ok(())
}

/// Names one version of a file. Empty when the server does not say.
fn tag_of(r: &reqwest::Response) -> String {
    let h = r.headers();
    h.get(header::ETAG).or_else(|| h.get(header::LAST_MODIFIED)).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned()
}

pub(crate) async fn run(app: Weak<Sonora>) {
    let Some(mut poked) = app.upgrade().map(|a| a.queue.poke.subscribe()) else { return };
    let mut failures = 0;
    loop {
        poked.borrow_and_update();
        let Some(a) = app.upgrade() else { return };
        if a.queue.stale.load(SeqCst) {
            a.update_kept();
        }
        let Some((song, c)) = a.next_job() else {
            drop(a);
            if poked.changed().await.is_err() {
                return;
            }
            continue;
        };
        let wanted = || a.queue.job(&c).is_some();
        // Ends when this download must not go on: it was cancelled, or the phone left the Wi-Fi.
        let stopped = async {
            while wanted() && a.queue.allowed() {
                let _ = poked.changed().await;
                if a.queue.stale.load(SeqCst) {
                    a.update_kept();
                }
            }
        };
        let result = tokio::select! {
            r = a.fetch(&c) => r,
            _ = stopped => {
                if !wanted() {
                    a.delete_download(&c.server, &c.track);
                }
                a.emit(Event::Downloads);
                continue;
            }
        };
        match result {
            Ok(()) if wanted() => {
                a.downloads.write().unwrap().insert((c.server.clone(), c.track.id.clone()));
                a.queue.retain(|server, id| server != c.server || id != c.track.id);
                failures = 0;
                // What belongs to the song is kept too, so that nothing is missing without a server.
                let art = |size| a.artwork(&c.server, &c.track.art, size);
                let _ = tokio::join!(a.waveform(&song.key), a.lyrics(&song.key), art(128), art(640), art(1200));
            }
            Ok(()) => a.delete_download(&c.server, &c.track),
            Err(e) => {
                tracing::warn!("download: {e:#}");
                failures += 1;
                // Try the other songs first, and slow down.
                a.queue.change(|s| {
                    if let Some(i) = s.jobs.iter().position(|j| j.server == c.server && j.id == c.track.id) {
                        let j = s.jobs.remove(i);
                        s.jobs.push(j);
                    }
                });
                drop(a);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs((failures * 5).min(120))) => {}
                    r = poked.changed() => if r.is_err() { return },
                }
                continue;
            }
        }
        a.emit(Event::Downloads);
    }
}
