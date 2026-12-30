//! The web server that speakers fetch audio and covers from.

use crate::media::{Delivery, Media};
use crate::render::{self, Layout};
use anyhow::Result;
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::net::{IpAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Tells DLNA devices that the file can be seeked by bytes and is sent as fast as they take it.
pub const DLNA: &str = "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";

type Body = BoxBody<Bytes, io::Error>;

struct Entry {
    media: Media,
    delivery: Delivery,
    layout: tokio::sync::OnceCell<Layout>,
}

#[derive(Default)]
struct Shelf(Mutex<HashMap<String, Arc<Entry>>>);

pub struct Relay {
    port: u16,
    shelf: Arc<Shelf>,
    task: JoinHandle<()>,
}

/// A song that speakers can fetch until this is dropped.
pub struct Published {
    pub url: String,
    pub cover: Option<String>,
    pub delivery: Delivery,
    token: String,
    shelf: Arc<Shelf>,
}

impl Published {
    /// True when `url` is this song, however the speaker rewrote it.
    pub fn is(&self, url: &str) -> bool {
        url == self.url || url.contains(&self.token)
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        self.shelf.0.lock().unwrap().remove(&self.token);
    }
}

/// This device's address as the speaker sees it.
pub fn local_ip(speaker: IpAddr) -> Result<IpAddr> {
    let any: IpAddr = if speaker.is_ipv4() { [0, 0, 0, 0].into() } else { [0u16; 8].into() };
    let s = UdpSocket::bind((any, 0))?;
    s.connect((speaker, 9))?;
    Ok(s.local_addr()?.ip())
}

impl Relay {
    pub async fn start() -> Result<Arc<Self>> {
        let listener = TcpListener::bind("0.0.0.0:0").await?;
        let port = listener.local_addr()?.port();
        let shelf = Arc::new(Shelf::default());
        let served = shelf.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    continue;
                };
                let shelf = served.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |r| serve(shelf.clone(), r));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .title_case_headers(true)
                        .half_close(true)
                        .serve_connection(TokioIo::new(tcp), service)
                        .await;
                });
            }
        });
        Ok(Arc::new(Self { port, shelf, task }))
    }

    pub fn publish(&self, media: &Media, delivery: Delivery, speaker: IpAddr) -> Result<Published> {
        let token = hex::encode(rand::random::<[u8; 16]>());
        let base = format!("http://{}:{}/{token}", local_ip(speaker)?, self.port);
        let ext = match delivery.codec.as_str() {
            _ if delivery.original => media.audio.ext.as_str(),
            "flac" => "flac",
            "l16" => "pcm",
            _ => "wav",
        };
        let published = Published {
            url: format!("{base}/song.{ext}"),
            cover: media.cover.as_ref().map(|c| format!("{base}/cover.{}", if c.mime.contains("png") { "png" } else { "jpg" })),
            delivery: delivery.clone(),
            token: token.clone(),
            shelf: self.shelf.clone(),
        };
        let entry = Entry { media: media.clone(), delivery, layout: Default::default() };
        self.shelf.0.lock().unwrap().insert(token, Arc::new(entry));
        Ok(published)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The full `Content-Type`. Bare samples must state their format in it.
pub fn content_type(d: &Delivery) -> String {
    if d.codec == "l16" { format!("{};rate={};channels=2", d.mime, d.rate) } else { d.mime.clone() }
}

fn plain(status: StatusCode) -> Response<Body> {
    let mut r = Response::new(Empty::new().map_err(|e| match e {}).boxed());
    *r.status_mut() = status;
    r
}

async fn serve(shelf: Arc<Shelf>, req: Request<Incoming>) -> Result<Response<Body>, hyper::http::Error> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return Ok(plain(StatusCode::METHOD_NOT_ALLOWED));
    }
    let mut parts = req.uri().path().trim_start_matches('/').splitn(2, '/');
    let entry = shelf.0.lock().unwrap().get(parts.next().unwrap_or("")).cloned();
    let Some(entry) = entry else { return Ok(plain(StatusCode::NOT_FOUND)) };
    if parts.next().is_some_and(|n| n.starts_with("cover")) {
        let Some(c) = &entry.media.cover else { return Ok(plain(StatusCode::NOT_FOUND)) };
        return Response::builder()
            .header(CONTENT_TYPE, &c.mime)
            .header(CONTENT_LENGTH, c.bytes.len())
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .body(Full::new(c.bytes.clone()).map_err(|e| match e {}).boxed());
    }
    let len = match length(entry.clone()).await {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("cannot send {:?} to a speaker: {e:#}", entry.media.title);
            return Ok(plain(StatusCode::BAD_GATEWAY));
        }
    };
    let asked = req.headers().get(RANGE).and_then(|r| r.to_str().ok()).and_then(|r| r.strip_prefix("bytes="));
    let range = match asked {
        None => None,
        Some(r) => match parse_range(r, len) {
            Some(r) => Some(r),
            None => return Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE).header(CONTENT_RANGE, format!("bytes */{len}")).body(plain(StatusCode::OK).into_body()),
        },
    };
    let (from, to) = range.unwrap_or((0, len));
    let mut res = Response::builder()
        .header(CONTENT_TYPE, content_type(&entry.delivery))
        .header(CONTENT_LENGTH, to - from)
        .header(ACCEPT_RANGES, "bytes")
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header("transferMode.dlna.org", "Streaming")
        .header("contentFeatures.dlna.org", DLNA);
    if range.is_some() {
        res = res.status(StatusCode::PARTIAL_CONTENT).header(CONTENT_RANGE, format!("bytes {from}-{}/{len}", to - 1));
    }
    if req.method() == Method::HEAD {
        return res.body(plain(StatusCode::OK).into_body());
    }
    let (tx, rx) = mpsc::channel(4);
    // A thread of its own, because a speaker may take as long as the song to read it.
    std::thread::spawn(move || {
        if let Err(e) = send(&entry, from, to, &tx) {
            tracing::warn!("sending {:?} to a speaker stopped: {e:#}", entry.media.title);
            let _ = tx.blocking_send(Err(io::Error::other(e.to_string())));
        }
    });
    let frames = futures_util::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|b| (b, rx)) }).map(|b| b.map(Frame::data));
    res.body(BodyExt::boxed(StreamBody::new(frames)))
}

/// `a-b`, `a-` or `-n`, as a start and an end that is not included.
fn parse_range(r: &str, len: u64) -> Option<(u64, u64)> {
    let (a, b) = r.split(',').next()?.trim().split_once('-')?;
    let (from, to) = match (a.parse::<u64>().ok(), b.parse::<u64>().ok()) {
        (Some(a), b) => (a, b.map_or(len, |b| b.saturating_add(1).min(len))),
        (None, Some(n)) => (len.saturating_sub(n), len),
        _ => return None,
    };
    (from < to).then_some((from, to))
}

async fn length(entry: Arc<Entry>) -> Result<u64> {
    if entry.delivery.original {
        return tokio::task::spawn_blocking(move || {
            let mut f = (entry.media.open)()?;
            Ok(match f.byte_len() {
                Some(n) => n,
                None => f.seek(SeekFrom::End(0))?,
            })
        })
        .await?;
    }
    let e = entry.clone();
    let layout = entry.layout.get_or_try_init(|| async move {
        tokio::task::spawn_blocking(move || {
            let d = &e.delivery;
            let frames = render::frames(&e.media.open, &e.media.audio, d.rate)?;
            Ok::<_, anyhow::Error>(Layout::new(&d.codec, d.rate, d.bits, frames))
        })
        .await?
    });
    Ok(layout.await?.len())
}

fn send(entry: &Entry, from: u64, to: u64, tx: &mpsc::Sender<io::Result<Bytes>>) -> Result<()> {
    if let Some(l) = entry.layout.get() {
        return l.write(&entry.media.open, &entry.media.audio, from, to, tx);
    }
    let mut f = (entry.media.open)()?;
    f.seek(SeekFrom::Start(from))?;
    let mut left = to - from;
    while left > 0 {
        let mut buf = vec![0; left.min(64 * 1024) as usize];
        f.read_exact(&mut buf)?;
        left -= buf.len() as u64;
        if tx.blocking_send(Ok(buf.into())).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("0-", 10), Some((0, 10)));
        assert_eq!(parse_range("2-4", 10), Some((2, 5)));
        assert_eq!(parse_range("-3", 10), Some((7, 10)));
        assert_eq!(parse_range("5-99", 10), Some((5, 10)));
        assert_eq!(parse_range("10-", 10), None);
        assert_eq!(parse_range("x", 10), None);
    }
}
