//! Reads a remote file while it arrives, a little ahead of the player, so memory use stays small.
//! One long answer brings the file in order, so on a slow connection the first bytes can be used at once,
//! and nothing that arrived is fetched twice after an interruption.

use bytes::{Buf, Bytes, BytesMut};
use futures_util::StreamExt;
use sonora_media::source::MediaSource;
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// What is kept behind the reader for small steps back, and what is fetched ahead of it.
const BEHIND: u64 = 512 * 1024;
const AHEAD: u64 = 2 * 1024 * 1024;
/// A step forward up to this size waits for the running answer. Anything further asks again from there.
const SKIP: u64 = 256 * 1024;
/// Tries in a row without a single byte before giving up.
const TRIES: u32 = 7;

pub struct HttpSource {
    client: reqwest::Client,
    rt: Handle,
    url: String,
    token: String,
    len: u64,
    /// Nothing is fetched from here on.
    end: u64,
    pages: Option<(u64, u64)>,
    pos: u64,
    /// The part in use, and the one before it: reading the end of a file for its tags must not lose the start.
    parts: Vec<Part>,
    cancel: Arc<AtomicUsize>,
}

struct Part {
    end: u64,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    arrived: Condvar,
    /// The reader moved on, so there is room for more.
    room: Notify,
}

#[derive(Default)]
struct State {
    /// Where the first piece starts in the file, and where the last one ends.
    start: u64,
    end: u64,
    /// Where the reader is.
    pos: u64,
    pieces: VecDeque<Bytes>,
    failed: Option<String>,
}

impl Drop for Part {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HttpSource {
    /// `len` is the file size from the library. A waiting read stops while `cancel` is above zero, for example on skip.
    pub fn new(client: reqwest::Client, rt: Handle, url: String, token: String, len: u64, cancel: Arc<AtomicUsize>) -> Self {
        Self { client, rt, url, token, len, end: len, pages: None, pos: 0, parts: vec![], cancel }
    }

    /// For a file that the server makes in pages of `page` bytes from `first` on. A page that broke off is fetched again
    /// as a whole, because its halves do not have to match when the server makes it twice.
    pub fn pages(self, first: u64, page: u64) -> Self {
        Self { pages: Some((first, page)), ..self }
    }

    /// Sets where the next request ends. Reading beyond it starts another one.
    pub fn set_end(&mut self, end: u64) {
        self.end = end;
    }

    /// Starts reading at `pos`.
    pub fn at(self, pos: u64) -> Self {
        Self { pos, ..self }
    }

    /// Makes the part that holds the current position the first one.
    fn part(&mut self) -> Arc<Shared> {
        let pos = self.pos;
        let fits = |p: &Part| {
            let s = p.shared.state.lock().unwrap();
            s.start <= pos && pos < p.end && pos <= s.end + SKIP && s.failed.is_none()
        };
        match self.parts.iter().position(fits) {
            Some(i) => self.parts.swap(0, i),
            None => {
                let end = if self.end > pos { self.end } else { self.len };
                let shared = Arc::new(Shared { state: Mutex::new(State { start: pos, end: pos, pos, ..Default::default() }), ..Default::default() });
                let task = self.rt.spawn(fetch(shared.clone(), self.client.clone(), self.url.clone(), self.token.clone(), end, self.pages));
                self.parts.insert(0, Part { end, shared, task });
                self.parts.truncate(2);
            }
        }
        self.parts[0].shared.clone()
    }
}

/// Keeps asking until `len`, each time from where the last answer stopped.
async fn fetch(me: Arc<Shared>, client: reqwest::Client, url: String, token: String, len: u64, pages: Option<(u64, u64)>) {
    let (mut tries, mut wait) = (0, Duration::from_millis(300));
    loop {
        let from = me.state.lock().unwrap().end;
        if from >= len {
            return;
        }
        let answer = async {
            let r = client.get(&url).bearer_auth(&token).header("range", format!("bytes={from}-{}", len - 1)).send().await?.error_for_status()?;
            if from > 0 && r.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                return Ok(false);
            }
            let mut body = r.bytes_stream();
            let mut held = BytesMut::new();
            while let Some(b) = body.next().await.transpose()? {
                let b = match pages {
                    Some((first, page)) => {
                        held.extend_from_slice(&b);
                        let start = me.state.lock().unwrap().end;
                        let end = start + held.len() as u64;
                        let whole = if end >= len { end } else { first + end.saturating_sub(first) / page * page };
                        held.split_to(whole.saturating_sub(start) as usize).freeze()
                    }
                    None => b,
                };
                if b.is_empty() {
                    continue;
                }
                loop {
                    let room = me.room.notified();
                    {
                        let s = me.state.lock().unwrap();
                        if s.end < s.pos + AHEAD {
                            break;
                        }
                    }
                    room.await;
                }
                let mut s = me.state.lock().unwrap();
                s.end += b.len() as u64;
                s.pieces.push_back(b);
                me.arrived.notify_all();
            }
            Ok::<_, reqwest::Error>(true)
        };
        let r = answer.await;
        let end = me.state.lock().unwrap().end;
        if end > from {
            (tries, wait) = (0, Duration::from_millis(300));
        } else {
            tries += 1;
        }
        let why = match r {
            _ if end > len => Some("the file changed on the server".into()),
            Ok(false) => Some("the server cannot send parts of the file".into()),
            Err(e) if e.status() == Some(reqwest::StatusCode::UNAUTHORIZED) => Some("please sign in to the server again".into()),
            Err(e) if e.status().is_some_and(|s| s.is_client_error()) => Some("the server does not have this file any more".into()),
            Err(e) if tries >= TRIES => {
                tracing::warn!("cannot read a song: {e:?}");
                Some("the connection to the server was lost".into())
            }
            Ok(true) if end < len && tries >= TRIES => Some("the file changed on the server".into()),
            _ => None,
        };
        if why.is_some() {
            me.state.lock().unwrap().failed = why;
            me.arrived.notify_all();
            return;
        }
        if end < len {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(8));
        }
    }
}

impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let part = self.part();
        let mut s = part.state.lock().unwrap();
        s.pos = self.pos;
        while s.pieces.front().is_some_and(|p| s.start + p.len() as u64 + BEHIND <= s.pos) {
            let n = s.pieces.pop_front().map_or(0, |p| p.len() as u64);
            s.start += n;
        }
        part.room.notify_one();
        while s.end <= self.pos {
            if let Some(e) = &s.failed {
                return Err(Error::other(e.clone()));
            }
            if self.cancel.load(Ordering::Relaxed) > 0 {
                return Err(Error::other("cancelled"));
            }
            s = part.arrived.wait_timeout(s, Duration::from_millis(20)).unwrap().0;
        }
        let mut at = (self.pos - s.start) as usize;
        let mut done = 0;
        for p in &s.pieces {
            if at >= p.len() {
                at -= p.len();
                continue;
            }
            let mut p = &p[at..];
            at = 0;
            let n = p.len().min(out.len() - done);
            p.copy_to_slice(&mut out[done..done + n]);
            done += n;
            if done == out.len() {
                break;
            }
        }
        self.pos += done as u64;
        Ok(done)
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        self.pos = u64::try_from(p).map_err(|_| Error::new(ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn file() -> Vec<u8> {
        (0..6_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
    }

    /// Sends `rate` bytes per second over all connections together, and cuts each one after `cut` bytes.
    async fn slow_server(rate: usize, cut: usize) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let line = Arc::new(tokio::sync::Mutex::new(()));
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let line = line.clone();
                tokio::spawn(async move {
                    let mut b = vec![0; 4096];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&b[..n]).to_lowercase();
                    let Some(r) = head.split("bytes=").nth(1) else { return };
                    let (from, to) = r.lines().next().unwrap().trim().split_once('-').unwrap();
                    let all = file();
                    let (from, to) = (from.parse::<usize>().unwrap(), to.parse().map_or(all.len(), |t: usize| t + 1));
                    let _ = s.write_all(format!("HTTP/1.1 206 Partial Content\r\ncontent-length: {}\r\n\r\n", to - from).as_bytes()).await;
                    for p in all[from..to].chunks(8192).take(cut / 8192) {
                        {
                            let _turn = line.lock().await;
                            tokio::time::sleep(Duration::from_secs_f64(p.len() as f64 / rate as f64)).await;
                        }
                        if s.write_all(p).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        url
    }

    fn open(url: String) -> HttpSource {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        HttpSource::new(reqwest::Client::new(), Handle::current(), url, String::new(), 6_000_000, Default::default())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn starts_soon_on_a_slow_line() {
        let mut s = open(slow_server(200_000, usize::MAX).await);
        tokio::task::spawn_blocking(move || {
            let t = Instant::now();
            let mut b = vec![0; 100_000];
            s.read_exact(&mut b).unwrap();
            assert!(b == file()[..100_000]);
            assert!(t.elapsed() < Duration::from_secs(2), "the first half second of music took {:?}", t.elapsed());
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_never_comes_from_two_answers() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        // Every answer has other bytes, and breaks off in the middle of a page.
        tokio::spawn(async move {
            for n in 1..=u8::MAX {
                let (mut s, _) = l.accept().await.unwrap();
                let mut b = vec![0; 4096];
                let r = s.read(&mut b).await.unwrap();
                let head = String::from_utf8_lossy(&b[..r]).to_lowercase();
                let from: usize = head.split("bytes=").nth(1).unwrap().split('-').next().unwrap().parse().unwrap();
                let left = 10_500 - from;
                s.write_all(format!("HTTP/1.1 206 Partial Content\r\ncontent-length: {left}\r\n\r\n").as_bytes()).await.unwrap();
                s.write_all(&vec![n; left.min(3300)]).await.unwrap();
            }
        });
        let mut s = HttpSource { len: 10_500, end: 10_500, ..open(url) }.pages(100, 1000).at(1100);
        tokio::task::spawn_blocking(move || {
            let mut b = vec![];
            s.read_to_end(&mut b).unwrap();
            assert_eq!(b.len(), 9400);
            assert!(b.chunks(1000).all(|p| p.iter().all(|x| *x == p[0])) && b[0] == 1 && b[9399] > 2);
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_line_that_breaks_all_the_time_still_brings_everything() {
        let mut s = open(slow_server(40_000_000, 900_000).await);
        tokio::task::spawn_blocking(move || {
            let mut b = vec![];
            // As players do: a look at the end first, and then from the start.
            s.seek(SeekFrom::End(-1000)).unwrap();
            s.read_to_end(&mut b).unwrap();
            assert!(b == file()[5_999_000..]);
            b.clear();
            s.seek(SeekFrom::Start(0)).unwrap();
            s.read_to_end(&mut b).unwrap();
            assert!(b == file());
            for at in [3_000_000u64, 2_900_000, 10, 5_000_000] {
                let mut b = [0; 5000];
                s.seek(SeekFrom::Start(at)).unwrap();
                s.read_exact(&mut b).unwrap();
                assert!(b == file()[at as usize..at as usize + 5000]);
            }
        })
        .await
        .unwrap();
    }
}
