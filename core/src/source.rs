//! Reads a remote file in pieces, a little ahead of the player, so memory use stays small.

use bytes::Bytes;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

const CHUNK: u64 = 512 * 1024;
const AHEAD: u64 = 3;

enum Chunk {
    Loading(JoinHandle<Result<Bytes>>),
    Ready(Bytes),
}

pub struct HttpSource {
    client: reqwest::Client,
    rt: Handle,
    url: String,
    token: String,
    len: u64,
    pos: u64,
    chunks: BTreeMap<u64, Chunk>,
    cancel: Arc<AtomicUsize>,
}

impl HttpSource {
    /// `len` is the file size from the library. A waiting read stops while `cancel` is above zero, for example on skip.
    pub fn new(client: reqwest::Client, rt: Handle, url: String, token: String, len: u64, cancel: Arc<AtomicUsize>) -> Self {
        Self { client, rt, url, token, len, pos: 0, chunks: BTreeMap::new(), cancel }
    }

    fn load(&mut self, i: u64) {
        if i * CHUNK >= self.len || self.chunks.contains_key(&i) {
            return;
        }
        let (client, url, token) = (self.client.clone(), self.url.clone(), self.token.clone());
        let (from, to) = (i * CHUNK, ((i + 1) * CHUNK).min(self.len) - 1);
        let task = self.rt.spawn(async move {
            let mut wait = Duration::from_millis(300);
            for attempt in 0.. {
                let res = async {
                    let r = client.get(&url).bearer_auth(&token).header("range", format!("bytes={from}-{to}")).send().await?;
                    r.error_for_status()?.bytes().await
                }
                .await;
                match res {
                    Ok(b) if b.len() as u64 == to - from + 1 => return Ok(b),
                    Ok(_) => return Err(Error::new(ErrorKind::InvalidData, "the file changed on the server")),
                    Err(e) if attempt >= 6 || e.status().is_some_and(|s| s.is_client_error()) => return Err(Error::other(e)),
                    Err(_) => tokio::time::sleep(wait).await,
                }
                wait = (wait * 2).min(Duration::from_secs(8));
            }
            unreachable!()
        });
        self.chunks.insert(i, Chunk::Loading(task));
    }

    fn chunk(&mut self, i: u64) -> Result<Bytes> {
        // Keep the piece before this one for small backward seeks, and drop the rest.
        self.chunks.retain(|k, c| {
            let keep = *k + 1 >= i && *k <= i + AHEAD;
            if let (false, Chunk::Loading(t)) = (keep, c) {
                t.abort();
            }
            keep
        });
        for k in i..=i + AHEAD {
            self.load(k);
        }
        if let Some(Chunk::Ready(b)) = self.chunks.get(&i) {
            return Ok(b.clone());
        }
        let Some(Chunk::Loading(mut task)) = self.chunks.remove(&i) else { return Ok(Bytes::new()) };
        let cancel = self.cancel.clone();
        let done = self.rt.block_on(async {
            loop {
                tokio::select! {
                    r = &mut task => return r.map_err(Error::other)?,
                    _ = tokio::time::sleep(Duration::from_millis(20)) => if cancel.load(Ordering::Relaxed) > 0 {
                        task.abort();
                        return Err(Error::other("cancelled"));
                    }
                }
            }
        })?;
        self.chunks.insert(i, Chunk::Ready(done.clone()));
        Ok(done)
    }
}

impl Drop for HttpSource {
    fn drop(&mut self) {
        for c in self.chunks.values() {
            if let Chunk::Loading(t) = c {
                t.abort();
            }
        }
    }
}

impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let b = self.chunk(self.pos / CHUNK)?;
        let at = (self.pos % CHUNK) as usize;
        let n = out.len().min(b.len() - at);
        out[..n].copy_from_slice(&b[at..at + n]);
        self.pos += n as u64;
        Ok(n)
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

impl symphonia_source::MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

use sonora_media::source as symphonia_source;
