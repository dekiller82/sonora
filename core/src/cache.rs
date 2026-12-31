//! Keeps songs that were streamed, so that playing them again uses no data. These copies are not downloads: they are
//! not listed anywhere, the least used ones go first, and they go when the person loses access to the songs.

use crate::source::HttpSource;
use crate::write_atomic;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sonora_media::source::MediaSource;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

/// Files of the server are kept in parts of this size.
const UNIT: u64 = 32 * 1024;
/// After so many new bytes the list of what is there is saved, because phones end apps without warning.
const SAVE_EVERY: u64 = 4 << 20;

/// How a file is divided into parts. A part is kept only when it is complete.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub size: u64,
    /// The start of a small copy, which the decoder gets separately. Empty for files of the server.
    #[serde(with = "hex")]
    pub head: Vec<u8>,
    unit: u64,
}

impl Shape {
    pub fn file(size: u64) -> Self {
        Self { size, head: vec![], unit: UNIT }
    }

    /// Small copies are kept by the second, because the server makes each second anew.
    pub fn small(s: &sonora_media::small::Shape) -> Self {
        Self { size: s.size, head: s.head.clone(), unit: s.page }
    }

    pub fn as_small(&self) -> sonora_media::small::Shape {
        sonora_media::small::Shape { size: self.size, head: self.head.clone(), page: self.unit }
    }

    fn first(&self) -> u64 {
        self.head.len() as u64
    }

    fn units(&self) -> u64 {
        (self.size - self.first()).div_ceil(self.unit)
    }

    /// Where a part is in the file.
    fn range(&self, unit: u64) -> (u64, u64) {
        let at = self.first() + unit * self.unit;
        (at, (at + self.unit).min(self.size))
    }

    fn fits(&self) -> bool {
        self.unit > 0 && self.unit <= 1 << 20 && self.size > self.first()
    }
}

/// What is there of a file, saved next to it.
#[derive(Clone, Serialize, Deserialize)]
struct List {
    #[serde(flatten)]
    shape: Shape,
    /// A bit for each part.
    #[serde(with = "hex")]
    have: Vec<u8>,
}

impl List {
    fn has(&self, unit: u64) -> bool {
        self.have.get(unit as usize / 8).is_some_and(|b| b >> (unit % 8) & 1 == 1)
    }

    fn set(&mut self, unit: u64, on: bool) {
        let (byte, bit) = (&mut self.have[unit as usize / 8], 1 << (unit % 8));
        *byte = if on { *byte | bit } else { *byte & !bit };
    }

    fn count(&self) -> u64 {
        self.have.iter().map(|b| b.count_ones() as u64).sum()
    }

    fn bytes(&self) -> u64 {
        (self.count() * self.shape.unit).min(self.shape.size)
    }

    fn read(path: &Path) -> Option<Self> {
        let l: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (l.shape.fits() && l.have.len() as u64 == l.shape.units().div_ceil(8)).then_some(l)
    }
}

/// One song in the cache that is open.
pub struct Kept {
    /// The path of the list. The song is beside it.
    path: PathBuf,
    file: Mutex<File>,
    list: Mutex<List>,
    unsaved: AtomicU64,
    /// Set when it was deleted, so that it does not come back.
    gone: Arc<Mutex<bool>>,
    /// The disk is full or fails. The song goes on without it.
    broken: AtomicBool,
}

impl Kept {
    pub fn shape(&self) -> Shape {
        self.list.lock().unwrap().shape.clone()
    }

    fn get(&self, unit: u64, out: &mut Vec<u8>) -> bool {
        let (from, to) = {
            let l = self.list.lock().unwrap();
            if !l.has(unit) {
                return false;
            }
            l.shape.range(unit)
        };
        out.resize((to - from) as usize, 0);
        let mut f = self.file.lock().unwrap();
        let r = f.seek(SeekFrom::Start(from)).and_then(|_| f.read_exact(out));
        if r.is_err() {
            self.list.lock().unwrap().set(unit, false);
        }
        r.is_ok()
    }

    fn put(&self, unit: u64, bytes: &[u8]) {
        if self.broken.load(Relaxed) {
            return;
        }
        let from = self.list.lock().unwrap().shape.range(unit).0;
        let r = {
            let mut f = self.file.lock().unwrap();
            f.seek(SeekFrom::Start(from)).and_then(|_| f.write_all(bytes))
        };
        if let Err(e) = r {
            tracing::warn!("cannot keep a played song: {e}");
            self.broken.store(true, Relaxed);
            return;
        }
        let complete = {
            let mut l = self.list.lock().unwrap();
            l.set(unit, true);
            l.count() == l.shape.units()
        };
        if self.unsaved.fetch_add(bytes.len() as u64, Relaxed) >= SAVE_EVERY || complete {
            self.save();
        }
    }

    /// The first part from `unit` on that is there already.
    fn next(&self, unit: u64) -> Option<u64> {
        let l = self.list.lock().unwrap();
        (unit..l.shape.units()).find(|u| l.has(*u))
    }

    /// Saves the list in the background, because writing through to the disk can take long and the player waits.
    fn save(&self) {
        self.unsaved.store(0, Relaxed);
        // The list is taken first, so it never names a part that is not safely on the disk.
        let list = self.list.lock().unwrap().clone();
        let (path, gone, file) = (self.path.clone(), self.gone.clone(), self.file.lock().unwrap().try_clone());
        std::thread::spawn(move || {
            let write = || {
                file?.sync_data()?;
                let gone = gone.lock().unwrap();
                if !*gone {
                    write_atomic(&path, &serde_json::to_vec(&list)?)?;
                }
                anyhow::Ok(())
            };
            if let Err(e) = write() {
                tracing::warn!("cannot keep a played song: {e:#}");
            }
        });
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if *self.unsaved.get_mut() > 0 {
            self.save();
        }
    }
}

fn song_file(list: &Path) -> PathBuf {
    list.with_extension("song")
}

pub struct Cache {
    dir: PathBuf,
    /// The most bytes to keep, or 0 to keep nothing.
    limit: AtomicU64,
    open: Mutex<HashMap<PathBuf, Weak<Kept>>>,
}

impl Cache {
    /// Forgets what belongs to servers that are not in `servers`.
    pub fn new(dir: PathBuf, limit: u64, servers: &[&str]) -> Self {
        for d in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !servers.iter().any(|s| d.file_name() == **s) {
                let _ = std::fs::remove_dir_all(d.path());
                continue;
            }
            // A song without a list was interrupted before anything was saved.
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                if f.path().extension().is_none_or(|e| e != "json") && !f.path().with_extension("json").exists() {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
        let me = Self { dir, limit: AtomicU64::new(limit), open: Default::default() };
        me.make_room(0, None);
        me
    }

    fn path(&self, server: &str, name: &str) -> PathBuf {
        self.dir.join(server).join(format!("{name}.json"))
    }

    /// A song that is there from start to end.
    pub fn complete(&self, server: &str, name: &str) -> Option<Arc<Kept>> {
        let path = self.path(server, name);
        let mut open = self.open.lock().unwrap();
        let k = match open.get(&path).and_then(Weak::upgrade) {
            Some(k) => k,
            None => {
                let list = List::read(&path).filter(|l| l.count() == l.shape.units())?;
                self.start(&mut open, path, list).ok()?
            }
        };
        let done = { let l = k.list.lock().unwrap(); l.count() == l.shape.units() };
        done.then_some(k)
    }

    /// Where to keep a song that is about to play. Nothing when it is too large or nothing should be kept.
    pub fn keep(&self, server: &str, name: &str, shape: Shape) -> Option<Arc<Kept>> {
        let path = self.path(server, name);
        if !shape.fits() || shape.size > self.limit.load(Relaxed) {
            return None;
        }
        let mut open = self.open.lock().unwrap();
        if let Some(k) = open.get(&path).and_then(Weak::upgrade) {
            return (k.shape() == shape).then_some(k);
        }
        let list = List::read(&path).filter(|l| l.shape == shape).unwrap_or_else(|| {
            let _ = std::fs::remove_file(song_file(&path));
            List { have: vec![0; shape.units().div_ceil(8) as usize], shape }
        });
        let missing = list.shape.size - list.bytes();
        let k = self.start(&mut open, path.clone(), list).inspect_err(|e| tracing::warn!("cannot keep a played song: {e:#}")).ok()?;
        drop(open);
        self.make_room(missing, Some(&path));
        Some(k)
    }

    fn start(&self, open: &mut HashMap<PathBuf, Weak<Kept>>, path: PathBuf, list: List) -> Result<Arc<Kept>> {
        std::fs::create_dir_all(path.parent().context("no folder")?)?;
        let file = File::options().read(true).write(true).create(true).truncate(false).open(song_file(&path))?;
        // The time of the song file tells when it was played last.
        file.set_modified(SystemTime::now())?;
        let k = Arc::new(Kept { path: path.clone(), file: Mutex::new(file), list: Mutex::new(list), unsaved: AtomicU64::new(0), gone: Default::default(), broken: AtomicBool::new(false) });
        open.retain(|_, k| k.strong_count() > 0);
        open.insert(path, Arc::downgrade(&k));
        Ok(k)
    }

    /// Every song: when it was played, its size, and its list.
    fn all(&self) -> Vec<(SystemTime, u64, PathBuf)> {
        let open = self.open.lock().unwrap();
        let mut out = vec![];
        for d in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                let path = f.path().with_extension("json");
                if f.path().extension().is_some_and(|e| e == "song") {
                    let size = match open.get(&path).and_then(Weak::upgrade) {
                        Some(k) => k.list.lock().unwrap().bytes(),
                        None => List::read(&path).map_or(0, |l| l.bytes()),
                    };
                    out.push((f.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), size, path));
                }
            }
        }
        out
    }

    pub fn used(&self) -> u64 {
        self.all().iter().map(|s| s.1).sum()
    }

    pub fn set_limit(&self, bytes: u64) {
        self.limit.store(bytes, Relaxed);
        self.make_room(0, None);
    }

    /// Deletes the songs that were not played for the longest time, until there is room for `more` bytes.
    fn make_room(&self, more: u64, except: Option<&Path>) {
        let limit = self.limit.load(Relaxed);
        let mut all = self.all();
        all.sort();
        let mut used: u64 = all.iter().map(|s| s.1).sum::<u64>() + more;
        for (_, size, path) in all {
            if used <= limit && limit > 0 {
                break;
            }
            if Some(&*path) != except {
                self.delete(&path);
                used -= size;
            }
        }
    }

    fn delete(&self, path: &Path) {
        let open = self.open.lock().unwrap().remove(path).and_then(|k| k.upgrade());
        if let Some(k) = &open {
            *k.gone.lock().unwrap() = true;
            k.broken.store(true, Relaxed);
        }
        let _ = std::fs::remove_file(path);
        let song = song_file(path);
        // Windows does not delete a file that plays. Then it goes at the next start.
        let _ = std::fs::remove_file(song);
    }

    /// Deletes the songs of a server whose name `f` says so.
    pub fn forget(&self, server: &str, f: impl Fn(&str) -> bool) {
        for (_, _, path) in self.all() {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            if path.parent().and_then(Path::file_name).is_some_and(|s| s == server) && f(&name) {
                self.delete(&path);
            }
        }
    }
}

/// Reads a song from the cache, and what is missing there from the server.
pub struct Reader {
    kept: Arc<Kept>,
    shape: Shape,
    net: Option<HttpSource>,
    pos: u64,
    /// The part that is being read.
    buf: Vec<u8>,
    unit: Option<u64>,
}

impl Reader {
    /// Without `net`, the song must be complete.
    pub fn new(kept: Arc<Kept>, net: Option<HttpSource>, pos: u64) -> Self {
        Self { shape: kept.shape(), kept, net, pos, buf: vec![], unit: None }
    }

    fn load(&mut self, unit: u64) -> std::io::Result<()> {
        self.unit = None;
        if !self.kept.get(unit, &mut self.buf) {
            let net = self.net.as_mut().ok_or_else(|| Error::other("a kept song is damaged"))?;
            let (from, to) = self.shape.range(unit);
            // Nothing is fetched beyond the next part that is there.
            net.set_end(self.kept.next(unit).map_or(self.shape.size, |u| self.shape.range(u).0));
            net.seek(SeekFrom::Start(from))?;
            self.buf.resize((to - from) as usize, 0);
            net.read_exact(&mut self.buf)?;
            self.kept.put(unit, &self.buf);
        }
        self.unit = Some(unit);
        Ok(())
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.shape.size || out.is_empty() {
            return Ok(0);
        }
        let inside = self.pos.checked_sub(self.shape.first()).ok_or_else(|| Error::other("the start is not kept"))?;
        let unit = inside / self.shape.unit;
        if self.unit != Some(unit) {
            self.load(unit)?;
        }
        let rest = &self.buf[(inside % self.shape.unit) as usize..];
        let n = rest.len().min(out.len());
        out[..n].copy_from_slice(&rest[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.shape.size as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        self.pos = u64::try_from(p).map_err(|_| Error::new(ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

impl MediaSource for Reader {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.shape.size)
    }
}

/// A song that is read from the server, and kept when there is a place for it.
pub enum Song {
    Net(HttpSource),
    Kept(Reader),
}

impl Song {
    pub fn new(net: HttpSource, kept: Option<Arc<Kept>>, pos: u64) -> Self {
        match kept {
            Some(k) => Self::Kept(Reader::new(k, Some(net), pos)),
            None => Self::Net(net.at(pos)),
        }
    }
}

impl Read for Song {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Net(s) => s.read(out),
            Self::Kept(s) => s.read(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn song() -> Vec<u8> {
        (0..1_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
    }

    struct Setup {
        dir: PathBuf,
        url: String,
        /// Bytes that the server sent.
        sent: Arc<AtomicU64>,
    }

    async fn setup() -> Setup {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let sent = Arc::new(AtomicU64::new(0));
        let count = sent.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let count = count.clone();
                tokio::spawn(async move {
                    let mut b = vec![0; 4096];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&b[..n]).to_lowercase();
                    let Some(r) = head.split("bytes=").nth(1) else { return };
                    let (from, to) = r.lines().next().unwrap().trim().split_once('-').unwrap();
                    let part = song()[from.parse().unwrap()..=to.parse().unwrap()].to_vec();
                    count.fetch_add(part.len() as u64, Relaxed);
                    let _ = s.write_all(format!("HTTP/1.1 206 Partial Content\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", part.len()).as_bytes()).await;
                    let _ = s.write_all(&part).await;
                });
            }
        });
        Setup { dir: std::env::temp_dir().join(format!("sonora-cache-{}", crate::random_id())), url, sent }
    }

    impl Setup {
        fn cache(&self, limit: u64) -> Cache {
            Cache::new(self.dir.clone(), limit, &["s"])
        }

        fn net(&self) -> HttpSource {
            HttpSource::new(reqwest::Client::new(), tokio::runtime::Handle::current(), self.url.clone(), String::new(), 1_000_000, Arc::new(AtomicUsize::new(0)))
        }

        fn read(&self, c: &Cache, name: &str, from: usize, to: usize) {
            let k = c.keep("s", name, Shape::file(1_000_000)).unwrap();
            let mut r = Reader::new(k, Some(self.net()), from as u64);
            let mut b = vec![0; to - from];
            r.read_exact(&mut b).unwrap();
            assert!(b == song()[from..to]);
        }

        /// Lists are saved in the background.
        async fn saved(&self) {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_fetched_twice() {
        let s = setup().await;
        tokio::task::block_in_place(|| {
            let c = s.cache(10_000_000);
            // The end first, as players do, and then the middle.
            s.read(&c, "a+1-0", 990_000, 1_000_000);
            s.read(&c, "a+1-0", 300_000, 500_000);
            assert!(c.complete("s", "a+1-0").is_none());
        });
        s.saved().await;
        tokio::task::block_in_place(|| {
            // Also after the app was closed.
            let c = s.cache(10_000_000);
            let k = c.keep("s", "a+1-0", Shape::file(1_000_000)).unwrap();
            let there = k.list.lock().unwrap().bytes();
            assert!(there > 200_000, "{there}");
            s.sent.store(0, Relaxed);
            drop(k);
            s.read(&c, "a+1-0", 0, 1_000_000);
            assert!(s.sent.load(Relaxed) <= 1_000_000 - there + UNIT, "{} with {there} there", s.sent.load(Relaxed));
        });
        s.saved().await;
        tokio::task::block_in_place(|| {
            let k = s.cache(10_000_000).complete("s", "a+1-0").unwrap();
            let mut all = vec![];
            Reader::new(k, None, 0).read_to_end(&mut all).unwrap();
            assert!(all == song());
        });
        s.saved().await;
        assert!(s.cache(10_000_000).complete("s", "a+1-0").is_some());
        // A new version of the file has another size.
        assert!(s.cache(10_000_000).keep("s", "a+1-0", Shape::file(999_999)).unwrap().list.lock().unwrap().count() == 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_least_used_songs_go_first() {
        let s = setup().await;
        let c = s.cache(2_500_000);
        for name in ["a+1-0", "b+1-0", "a+1-0", "c+1-0"] {
            tokio::task::block_in_place(|| s.read(&c, name, 0, 1_000_000));
            s.saved().await;
        }
        let there = |c: &Cache| ["a+1-0", "b+1-0", "c+1-0"].map(|n| c.complete("s", n).is_some());
        assert_eq!(there(&c), [true, false, true]);
        assert_eq!(c.used(), 2_000_000);
        c.forget("s", |n| n.starts_with("a+"));
        assert_eq!(there(&c), [false, false, true]);
        assert!(c.keep("s", "d+1-0", Shape::file(2_600_000)).is_none(), "larger than everything");
        // A song that plays while the cache is turned off goes on, and leaves nothing behind.
        let k = c.keep("s", "d+1-0", Shape::file(1_000_000)).unwrap();
        c.set_limit(0);
        tokio::task::block_in_place(|| {
            let mut all = vec![];
            Reader::new(k, Some(s.net()), 0).read_to_end(&mut all).unwrap();
            assert!(all == song());
        });
        s.saved().await;
        assert_eq!(std::fs::read_dir(s.dir.join("s")).unwrap().count(), 0);
        assert!(c.keep("s", "a+1-0", Shape::file(1_000_000)).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn songs_of_a_removed_server_go() {
        let s = setup().await;
        tokio::task::block_in_place(|| s.read(&s.cache(10_000_000), "a+1-0", 0, 1_000_000));
        s.saved().await;
        assert!(s.cache(10_000_000).used() > 0);
        assert_eq!(Cache::new(s.dir.clone(), 10_000_000, &["other"]).used(), 0);
    }
}
