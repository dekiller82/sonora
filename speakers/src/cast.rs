//! Google Cast: JSON messages in small protocol buffers, over TLS.

use crate::media::{Delivery, Media, plain};
use crate::relay::{Published, Relay, content_type, local_ip};
use crate::{Cmd, Cmds, Event, Out, Speaker, Status};
use anyhow::{Context, Result, anyhow, bail};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::client::TlsStream;

const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const MEDIA: &str = "urn:x-cast:com.google.cast.media";
/// Google's own player app, present on every device.
const PLAYER: &str = "CC1AD845";
const ME: &str = "sender-sonora";

/// Cast devices make their own certificates, so there is nothing to check them against.
#[derive(Debug)]
struct AnyCertificate;

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(&self, _: &CertificateDer, _: &[CertificateDer], _: &ServerName, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

#[derive(Debug)]
struct Message {
    source: String,
    namespace: String,
    body: Value,
}

fn varint(mut n: usize, o: &mut Vec<u8>) {
    while n >= 0x80 {
        o.push(n as u8 | 0x80);
        n >>= 7;
    }
    o.push(n as u8);
}

fn encode(to: &str, namespace: &str, body: &str) -> Vec<u8> {
    let mut m = vec![0x08, 0]; // protocol version
    for (tag, s) in [(0x12, ME), (0x1A, to), (0x22, namespace)] {
        m.push(tag);
        varint(s.len(), &mut m);
        m.extend(s.as_bytes());
    }
    m.extend([0x28, 0, 0x32]); // text follows
    varint(body.len(), &mut m);
    m.extend(body.as_bytes());
    let mut o = (m.len() as u32).to_be_bytes().to_vec();
    o.extend(m);
    o
}

fn decode(mut m: &[u8]) -> Option<Message> {
    fn number(m: &mut &[u8]) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let (b, rest) = m.split_first()?;
            *m = rest;
            n |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
        None
    }
    let (mut source, mut namespace, mut body) = (String::new(), String::new(), Value::Null);
    while !m.is_empty() {
        let tag = number(&mut m)?;
        let n = number(&mut m)?;
        if tag & 7 == 0 {
            continue;
        }
        let data = m.get(..n as usize)?;
        m = &m[n as usize..];
        match tag >> 3 {
            2 => source = String::from_utf8_lossy(data).into(),
            4 => namespace = String::from_utf8_lossy(data).into(),
            6 => body = serde_json::from_slice(data).unwrap_or_default(),
            _ => {}
        }
    }
    Some(Message { source, namespace, body })
}

async fn read(r: &mut (impl AsyncRead + Unpin)) -> Result<Message> {
    let len = r.read_u32().await? as usize;
    if len > 1 << 20 {
        bail!("message too long");
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await?;
    decode(&buf).context("damaged message")
}

struct Link {
    tls: WriteHalf<TlsStream<TcpStream>>,
    messages: mpsc::Receiver<Message>,
    request: u64,
}

impl Link {
    #[allow(deprecated)] // the ring provider builds on every system we target
    async fn open(ip: IpAddr, port: u16) -> Result<Self> {
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate))
            .with_no_client_auth();
        let tcp = TcpStream::connect((ip, port)).await?;
        tcp.set_nodelay(true)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(ip.into(), tcp).await?;
        let (mut rx, tls) = tokio::io::split(tls);
        let (tx, messages) = mpsc::channel(32);
        tokio::spawn(async move {
            loop {
                let m = tokio::select! {
                    m = read(&mut rx) => m,
                    _ = tx.closed() => return,
                };
                let Ok(m) = m else { return };
                if tx.send(m).await.is_err() {
                    return;
                }
            }
        });
        Ok(Self { tls, messages, request: 0 })
    }

    /// Returns the request number, which answers repeat.
    async fn send(&mut self, to: &str, namespace: &str, mut body: Value) -> Result<u64> {
        if namespace == RECEIVER || namespace == MEDIA {
            self.request += 1;
            body["requestId"] = self.request.into();
        }
        self.tls.write_all(&encode(to, namespace, &body.to_string())).await?;
        self.tls.flush().await?;
        Ok(self.request)
    }

    async fn hello(&mut self, to: &str) -> Result<()> {
        self.send(to, CONNECTION, json!({"type": "CONNECT", "origin": {}})).await.map(drop)
    }
}

/// The player app running on the device.
struct App {
    session: String,
    transport: String,
}

struct Song {
    media: Media,
    /// Keeps the file and the cover available.
    file: Published,
    /// The address given to the device: the relay's, or a direct one.
    url: String,
    form: Form,
    /// The device has it in its queue.
    handed_over: bool,
}

/// How the file is offered. When one way fails, the next one is tried.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Direct,
    Relayed,
    Plain,
}

struct Driver {
    speaker: Speaker,
    relay: Arc<Relay>,
    out: Out,
    link: Link,
    app: Option<App>,
    launching: Option<Instant>,
    now: Option<Song>,
    next: Option<Song>,
    began: bool,
    /// Asked to load, and no answer yet.
    loading: Option<u64>,
    start_at: i64,
    paused: bool,
    media_session: Option<i64>,
    /// The device's number for each address in its queue.
    items: HashMap<String, i64>,
    /// Songs that were replaced before the device had told their numbers.
    unwanted: Vec<String>,
    /// Asked to add the next song to the queue.
    adding: Option<u64>,
    /// The last pause, play or seek. Reports from before it was carried out are out of date.
    asked: Option<(u64, Instant)>,
    /// The song ended, and the device may be about to begin the next one.
    ended: Option<Instant>,
    heard: Instant,
}

pub async fn connect(speaker: Speaker, port: u16, relay: Arc<Relay>, cmds: Cmds, out: Out) -> Result<()> {
    let mut link = Link::open(speaker.address, port).await.map_err(|e| {
        tracing::info!("{}: {e:#}", speaker.name);
        anyhow!("{} does not answer.", speaker.name)
    })?;
    link.hello("receiver-0").await?;
    link.send("receiver-0", RECEIVER, json!({"type": "GET_STATUS"})).await?;
    let d = Driver {
        speaker, relay, out, link,
        app: None,
        launching: None,
        now: None,
        next: None,
        began: false,
        loading: None,
        start_at: 0,
        paused: false,
        media_session: None,
        items: HashMap::new(),
        unwanted: vec![],
        adding: None,
        asked: None,
        ended: None,
        heard: Instant::now(),
    };
    tokio::spawn(d.run(cmds));
    Ok(())
}

impl Driver {
    async fn run(mut self, mut cmds: Cmds) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0u32;
        let why = loop {
            let r = tokio::select! {
                c = cmds.next() => match c {
                    Some(c) => self.command(c).await,
                    None => {
                        if let Some(a) = &self.app {
                            let stop = json!({"type": "STOP", "sessionId": a.session});
                            let _ = self.link.send("receiver-0", RECEIVER, stop).await;
                        }
                        let _ = self.link.send("receiver-0", CONNECTION, json!({"type": "CLOSE"})).await;
                        let _ = self.link.tls.shutdown().await;
                        return;
                    }
                },
                m = self.link.messages.recv() => match m {
                    Some(m) => {
                        self.heard = Instant::now();
                        self.message(m).await
                    }
                    None => Err(anyhow!("closed")),
                },
                _ = tick.tick() => {
                    ticks += 1;
                    self.tick(ticks).await
                }
            };
            if let Err(e) = r {
                break e;
            }
        };
        tracing::info!("{}: {why:#}", self.speaker.name);
        self.out.idle();
        self.out.event(Event::Lost { message: format!("The connection to {} was lost.", self.speaker.name) });
    }

    async fn tick(&mut self, n: u32) -> Result<()> {
        if self.heard.elapsed() > Duration::from_secs(20) {
            bail!("silent for 20 seconds");
        }
        if n % 5 == 1 {
            self.link.send("receiver-0", HEARTBEAT, json!({"type": "PING"})).await?;
            if self.began && !self.paused {
                // Without a media session, so that the answer shows whatever plays now.
                let (to, get) = (self.app.as_ref().map(|a| a.transport.clone()), json!({"type": "GET_STATUS"}));
                if let Some(to) = to {
                    self.link.send(&to, MEDIA, get).await?;
                }
            }
        }
        if self.launching.is_some_and(|t| t.elapsed() > Duration::from_secs(20)) {
            self.launching = None;
            self.give_up("did not start its player");
        }
        if self.ended.is_some_and(|t| t.elapsed() > Duration::from_secs(8)) {
            self.finish().await?;
        }
        Ok(())
    }

    /// Sends a message to the player app. The media session is added when there is one.
    async fn media(&mut self, mut body: Value) -> Result<u64> {
        let Some(app) = &self.app else { return Ok(0) };
        if let Some(s) = self.media_session {
            body["mediaSessionId"] = s.into();
        }
        body["sessionId"] = app.session.as_str().into();
        let to = app.transport.clone();
        self.link.send(&to, MEDIA, body).await
    }

    async fn ask(&mut self, body: Value) -> Result<()> {
        self.asked = Some((self.media(body).await?, Instant::now()));
        Ok(())
    }

    async fn command(&mut self, c: Cmd) -> Result<()> {
        match c {
            Cmd::Play(m, at) => {
                self.next = None;
                let form = self.first_form(&m);
                self.start(*m, at, form).await?;
            }
            Cmd::Next(m) => {
                if self.next.as_ref().map(|n| n.media.id) == m.as_ref().map(|m| m.id) {
                    return Ok(());
                }
                if let Some(old) = self.next.take().filter(|n| n.handed_over) {
                    match self.items.remove(&old.url) {
                        Some(id) => drop(self.media(json!({"type": "QUEUE_REMOVE", "itemIds": [id]})).await?),
                        None => self.unwanted.push(old.url.clone()),
                    }
                }
                if let Some(m) = m {
                    // What did not work for this song would not work for the next one either.
                    let form = self.first_form(&m);
                    let form = if self.now.as_ref().is_some_and(|n| n.form == Form::Plain) { Form::Plain } else { form };
                    match self.offer(*m, form) {
                        Ok(s) => self.next = Some(s),
                        Err(e) => tracing::warn!("{e:#}"),
                    }
                    self.hand_over().await?;
                }
            }
            Cmd::Pause if self.now.is_some() => {
                self.paused = true;
                self.out.status(Status::Paused);
                if self.began {
                    self.ask(json!({"type": "PAUSE"})).await?;
                }
            }
            Cmd::Resume if self.now.is_some() => {
                self.paused = false;
                if self.began {
                    self.ask(json!({"type": "PLAY"})).await?;
                }
            }
            Cmd::Seek(ms) if self.now.is_some() => {
                self.out.position(ms, 0);
                if self.began {
                    self.ask(json!({"type": "SEEK", "currentTime": ms as f64 / 1000.0})).await?;
                } else {
                    self.start_at = ms;
                }
            }
            Cmd::Stop => {
                if self.media_session.is_some() {
                    self.media(json!({"type": "STOP"})).await?;
                }
                self.clear();
                self.out.idle();
            }
            Cmd::Volume(v) => {
                self.out.volume(v);
                self.link.send("receiver-0", RECEIVER, json!({"type": "SET_VOLUME", "volume": {"level": v}})).await?;
            }
            _ => {}
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.now = None;
        self.next = None;
        self.began = false;
        self.loading = None;
        self.asked = None;
        self.media_session = None;
        self.ended = None;
        self.items.clear();
        self.unwanted.clear();
        self.adding = None;
    }

    fn give_up(&mut self, why: &str) {
        if let Some(s) = self.now.take() {
            self.clear();
            self.out.failed(s.media.id, format!("{} {why}.", self.speaker.name));
        }
    }

    fn first_form(&self, m: &Media) -> Form {
        let direct = m.direct.as_ref().is_some_and(|u| same_network(u, self.speaker.address));
        if direct && self.speaker.delivery(&m.audio).original { Form::Direct } else { Form::Relayed }
    }

    fn offer(&self, media: Media, form: Form) -> Result<Song> {
        let d = if form == Form::Plain { plain(&self.speaker.limits, &media.audio) } else { self.speaker.delivery(&media.audio) };
        let file = self.relay.publish(&media, d, self.speaker.address)?;
        let url = media.direct.clone().filter(|_| form == Form::Direct).unwrap_or_else(|| file.url.clone());
        Ok(Song { media, file, url, form, handed_over: false })
    }

    async fn start(&mut self, media: Media, at: i64, form: Form) -> Result<()> {
        let id = media.id;
        let next = self.next.take();
        self.clear();
        self.next = next;
        self.start_at = at;
        self.paused = false;
        let song = match self.offer(media, form) {
            Ok(s) => s,
            Err(e) => {
                self.out.failed(id, e.to_string());
                return Ok(());
            }
        };
        self.out.song(id, song.file.delivery.clone(), at, Status::Loading);
        self.now = Some(song);
        if self.app.is_some() {
            return self.load().await;
        }
        if self.launching.is_none() {
            self.launching = Some(Instant::now());
            self.link.send("receiver-0", RECEIVER, json!({"type": "LAUNCH", "appId": PLAYER})).await?;
        }
        Ok(())
    }

    async fn load(&mut self) -> Result<()> {
        let Some(s) = &self.now else { return Ok(()) };
        let at = self.start_at as f64 / 1000.0;
        let mut item = item(s);
        item["startTime"] = at.into();
        let queue = json!({"type": "QUEUE_LOAD", "items": [item], "startIndex": 0, "currentTime": at, "repeatMode": "REPEAT_OFF"});
        self.media_session = None;
        self.loading = Some(self.media(queue).await?);
        Ok(())
    }

    async fn hand_over(&mut self) -> Result<()> {
        if !self.began || self.media_session.is_none() {
            return Ok(());
        }
        if let Some(n) = self.next.as_mut().filter(|n| !n.handed_over) {
            n.handed_over = true;
            let insert = json!({"type": "QUEUE_INSERT", "items": [item(n)]});
            self.adding = Some(self.media(insert).await?);
        }
        Ok(())
    }

    async fn message(&mut self, m: Message) -> Result<()> {
        let kind = m.body["type"].as_str().unwrap_or("");
        match (m.namespace.as_str(), kind) {
            (HEARTBEAT, "PING") => {
                self.link.send(&m.source, HEARTBEAT, json!({"type": "PONG"})).await?;
            }
            (CONNECTION, "CLOSE") => {
                if self.app.as_ref().is_some_and(|a| a.transport == m.source) {
                    self.taken_over();
                }
            }
            (RECEIVER, "RECEIVER_STATUS") => self.receiver(&m.body["status"]).await?,
            (RECEIVER, "LAUNCH_ERROR") => {
                self.launching = None;
                self.give_up("could not start its player");
            }
            (MEDIA, "MEDIA_STATUS") => {
                let answers = m.body["requestId"].as_u64().unwrap_or(0);
                if self.asked.is_some_and(|(id, at)| answers >= id || at.elapsed() > Duration::from_secs(2)) {
                    self.asked = None;
                }
                for s in m.body["status"].as_array().into_iter().flatten() {
                    self.status(s).await?;
                }
            }
            (MEDIA, "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "ERROR") => {
                let answers = |r: Option<u64>| r.is_some() && m.body["requestId"].as_u64() == r;
                let item = m.body["itemId"].as_i64();
                let current = item.is_some() && self.now.as_ref().is_some_and(|n| self.items.get(&n.url).copied() == item);
                if answers(self.adding) {
                    // It is not in the queue, so it starts when the current song has ended.
                    self.adding = None;
                    if let Some(n) = &mut self.next {
                        n.handed_over = false;
                    }
                } else if kind != "LOAD_CANCELLED" && (answers(self.loading) || (current && !self.began)) {
                    self.other_form().await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn receiver(&mut self, s: &Value) -> Result<()> {
        if let Some(v) = s["volume"]["level"].as_f64() {
            self.out.volume(v as f32);
        }
        let apps = s["applications"].as_array().cloned().unwrap_or_default();
        let player = apps.iter().find(|a| a["appId"] == PLAYER);
        match (&self.app, player) {
            (Some(a), Some(p)) if p["sessionId"] == a.session.as_str() => {}
            (Some(_), _) => self.taken_over(),
            (None, Some(p)) if self.launching.is_some() => {
                let text = |k: &str| p[k].as_str().unwrap_or("").to_owned();
                let app = App { session: text("sessionId"), transport: text("transportId") };
                self.launching = None;
                self.link.hello(&app.transport).await?;
                self.app = Some(app);
                self.load().await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Another app or person uses the device now.
    fn taken_over(&mut self) {
        self.app = None;
        let song = self.now.take();
        self.clear();
        self.out.idle();
        if let Some(s) = song {
            self.out.event(Event::Stopped { media: s.media.id });
        }
    }

    async fn status(&mut self, s: &Value) -> Result<()> {
        let session = s["mediaSessionId"].as_i64();
        for i in s["items"].as_array().into_iter().flatten() {
            if let (Some(u), Some(id)) = (i["media"]["contentId"].as_str(), i["itemId"].as_i64()) {
                self.items.insert(u.into(), id);
            }
        }
        for url in std::mem::take(&mut self.unwanted) {
            match self.items.remove(&url) {
                Some(id) if s["currentItemId"].as_i64() != Some(id) => drop(self.media(json!({"type": "QUEUE_REMOVE", "itemIds": [id]})).await?),
                _ => self.unwanted.push(url),
            }
        }
        let Some(now) = &self.now else { return Ok(()) };
        let id = now.media.id;
        let state = s["playerState"].as_str().unwrap_or("");
        let content = s["media"]["contentId"].as_str();
        let item = s["currentItemId"].as_i64();
        let is = |url: &str| content == Some(url) || (content.is_none() && item.is_some() && self.items.get(url).copied() == item);

        let ours = is(&now.url) || self.next.as_ref().is_some_and(|n| n.handed_over && is(&n.url));
        let active = matches!(state, "PLAYING" | "PAUSED" | "BUFFERING");
        if self.began && active && !ours && content.is_some() {
            if content.is_some_and(|c| self.unwanted.iter().any(|u| u == c)) {
                return self.finish().await; // it went on to a song that was replaced
            }
            // Someone else plays something in the same player app.
            self.clear();
            self.out.idle();
            self.out.event(Event::Stopped { media: id });
            return Ok(());
        }
        if session != self.media_session {
            // Reports about whatever played before keep coming until ours is loaded.
            // A song in the queue may get a media session of its own.
            let failed = self.media_session.is_none() && s["idleReason"] == "ERROR";
            if !ours || (state == "IDLE" && !failed) {
                return Ok(());
            }
            self.media_session = session;
        }

        if state != "IDLE" && self.next.as_ref().is_some_and(|n| n.handed_over && is(&n.url)) {
            let next = self.next.take().unwrap();
            self.ended = None;
            if self.began {
                self.out.event(Event::Finished { media: id });
            }
            let at = s["currentTime"].as_f64().unwrap_or(0.0) * 1000.0;
            self.out.song(next.media.id, next.file.delivery.clone(), at as i64, Status::Loading);
            self.now = Some(next);
            self.began = false;
        }
        let Some(now) = &self.now else { return Ok(()) };
        let id = now.media.id;
        match state {
            "PLAYING" | "PAUSED" if self.began && self.asked.is_some() => {}
            "PLAYING" | "PAUSED" => {
                self.loading = None;
                self.ended = None;
                let first = !self.began;
                self.began = true;
                self.out.status(if state == "PLAYING" { Status::Playing } else { Status::Paused });
                if let Some(t) = s["currentTime"].as_f64() {
                    self.out.position((t * 1000.0) as i64, 400);
                }
                if first {
                    self.out.event(Event::Started { media: id });
                    if self.paused && state == "PLAYING" {
                        self.out.status(Status::Paused);
                        self.media(json!({"type": "PAUSE"})).await?;
                    }
                    self.hand_over().await?;
                } else {
                    self.paused = state == "PAUSED";
                }
            }
            "BUFFERING" | "LOADING" if self.began => {
                if let Some(t) = s["currentTime"].as_f64() {
                    self.out.position((t * 1000.0) as i64, 0);
                }
                self.out.status(Status::Loading);
            }
            // Between two songs of the queue.
            "IDLE" if self.began && s["loadingItemId"].is_i64() => {
                self.ended.get_or_insert_with(Instant::now);
            }
            "IDLE" => match s["idleReason"].as_str().unwrap_or("") {
                "FINISHED" if self.began => {
                    // With a next song in its queue the device goes on by itself.
                    if self.next.as_ref().is_some_and(|n| n.handed_over) {
                        self.ended = Some(Instant::now());
                    } else {
                        self.finish().await?;
                    }
                }
                "ERROR" => {
                    self.start_at = if self.began { self.out.position_ms() } else { self.start_at };
                    self.other_form().await?;
                }
                "CANCELLED" | "INTERRUPTED" if self.began => {
                    self.clear();
                    self.out.idle();
                    self.out.event(Event::Stopped { media: id });
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<()> {
        self.ended = None;
        let Some(s) = self.now.take() else { return Ok(()) };
        self.out.event(Event::Finished { media: s.media.id });
        match self.next.take() {
            Some(n) => self.start(n.media, 0, n.form).await,
            None => {
                self.clear();
                self.out.idle();
                Ok(())
            }
        }
    }

    /// The device could not play what it was offered.
    async fn other_form(&mut self) -> Result<()> {
        let Some(s) = self.now.take() else { return Ok(()) };
        let form = match s.form {
            Form::Direct => Form::Relayed,
            Form::Relayed if worth_retrying(&s.file.delivery) => Form::Plain,
            _ => {
                self.now = Some(s);
                self.give_up("could not play this song");
                return Ok(());
            }
        };
        tracing::info!("{} refused {}; trying {form:?}", self.speaker.name, s.url);
        if let Some(n) = &mut self.next {
            n.handed_over = false;
        }
        self.start(s.media, self.start_at, form).await
    }
}

fn worth_retrying(d: &Delivery) -> bool {
    d.original || d.rate > 48_000 || d.bits > 16
}

fn item(s: &Song) -> Value {
    let m = &s.media;
    let images: Vec<Value> = s.file.cover.iter().map(|u| json!({"url": u})).collect();
    json!({
        "media": {
            "contentId": s.url,
            "contentType": content_type(&s.file.delivery),
            "streamType": "BUFFERED",
            "duration": m.audio.duration_ms as f64 / 1000.0,
            "metadata": {"metadataType": 3, "title": m.title, "artist": m.artist, "albumName": m.album, "images": images},
        },
        "autoplay": true,
        "preloadTime": 20,
    })
}

/// True when the address in `url` is on the same home network as the speaker. Anything else, such as a
/// tunnel, Tailscale or a name, may be out of the speaker's reach.
fn same_network(url: &str, speaker: IpAddr) -> bool {
    let host = url.parse::<hyper::Uri>().ok().filter(|u| u.scheme_str() == Some("http"));
    let Some(IpAddr::V4(server)) = host.and_then(|u| u.host()?.parse().ok()) else { return false };
    let (IpAddr::V4(speaker), Ok(IpAddr::V4(me))) = (speaker, local_ip(speaker)) else { return false };
    if server.is_loopback() {
        return speaker.is_loopback();
    }
    if_addrs::get_if_addrs().unwrap_or_default().into_iter().any(|i| match i.addr {
        if_addrs::IfAddr::V4(a) if a.ip == me => {
            let mask = u32::from(a.netmask);
            u32::from(server) & mask == u32::from(me) & mask && u32::from(speaker) & mask == u32::from(me) & mask
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_wire() {
        let long = "x".repeat(300);
        let bytes = encode("receiver-0", MEDIA, &json!({"type": long}).to_string());
        assert_eq!(u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize, bytes.len() - 4);
        let m = decode(&bytes[4..]).unwrap();
        assert_eq!((m.source.as_str(), m.namespace.as_str()), (ME, MEDIA));
        assert_eq!(m.body["type"], long.as_str());
        assert!(decode(&bytes[4..bytes.len() - 1]).is_none());
    }

    #[test]
    fn only_home_addresses_are_direct() {
        let speaker = [192, 168, 1, 20].into();
        for url in ["http://127.0.0.1:4000/x", "http://100.64.1.2/x", "http://music.local/x", "https://192.168.1.2/x"] {
            assert!(!same_network(url, speaker), "{url}");
        }
    }
}
