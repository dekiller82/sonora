//! Controls DLNA players, and Sonos through its own queue.

use crate::media::{Delivery, Limit, Media, limit};
use crate::relay::{DLNA, Published, Relay, content_type};
use crate::sonos::Sonos;
use crate::{Cmd, Cmds, Event, Out, Speaker, Status, http};
use anyhow::{Context, Result, anyhow, bail};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TRANSPORT: &str = "AVTransport";
pub const RENDERING: &str = "RenderingControl";

/// What a device's description says.
#[derive(Clone, Debug, Default)]
pub struct Device {
    pub location: String,
    pub udn: String,
    pub name: String,
    pub maker: String,
    pub model: String,
    /// The Sonos system generation.
    pub generation: u32,
    /// Service name to its type and control address.
    pub services: HashMap<String, (String, String)>,
    /// Service name to the address of its action list.
    scpd: HashMap<String, String>,
    pub sonos: Option<Sonos>,
}

pub fn text<'a>(n: Node<'a, '_>, name: &str) -> &'a str {
    n.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).unwrap_or("").trim()
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if c < ' ' => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

fn join(base: &str, path: &str) -> String {
    if path.starts_with("http://") {
        return path.to_owned();
    }
    let host = base.find("://").and_then(|i| base[i + 3..].find('/').map(|j| i + 3 + j)).unwrap_or(base.len());
    match path.strip_prefix('/') {
        Some(p) => format!("{}/{p}", &base[..host]),
        None => format!("{}/{path}", &base[..base.rfind('/').filter(|i| *i >= host).unwrap_or(host)]),
    }
}

impl Device {
    /// Reads a description. `None` when the device does not play music.
    pub async fn load(location: &str) -> Result<Option<Self>> {
        let xml = http::get(location).await?;
        Self::parse(location, &xml)
    }

    fn parse(location: &str, xml: &str) -> Result<Option<Self>> {
        let doc = Document::parse(xml.trim_start_matches('\u{feff}').trim())?;
        let root = doc.root_element().children().find(|c| c.tag_name().name() == "device").context("no device")?;
        let base = text(doc.root_element(), "URLBase");
        let base = if base.starts_with("http://") { base } else { location };
        let mut d = Self {
            location: location.into(),
            udn: text(root, "UDN").trim_start_matches("uuid:").into(),
            name: text(root, "friendlyName").into(),
            maker: text(root, "manufacturer").into(),
            model: text(root, "modelName").into(),
            generation: text(root, "swGen").parse().unwrap_or(0),
            ..Default::default()
        };
        // Sonos keeps playback in a device inside the main one, so look through all of them.
        for s in root.descendants().filter(|n| n.tag_name().name() == "service") {
            let kind = text(s, "serviceType");
            let name = kind.rsplit(':').nth(1).unwrap_or("").to_owned();
            d.scpd.entry(name.clone()).or_insert_with(|| join(base, text(s, "SCPDURL")));
            d.services.entry(name).or_insert_with(|| (kind.into(), join(base, text(s, "controlURL"))));
        }
        Ok(d.services.contains_key(TRANSPORT).then_some(d))
    }

    /// Runs an action and returns its results.
    pub async fn call(&self, service: &str, action: &str, args: &[(&str, &str)]) -> Result<HashMap<String, String>> {
        let (kind, url) = self.services.get(service).with_context(|| format!("no {service} service"))?;
        let args: String = args.iter().map(|(k, v)| format!("<{k}>{}</{k}>", escape(v))).collect();
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{kind}\">{args}</u:{action}></s:Body></s:Envelope>"
        );
        let soap = format!("\"{kind}#{action}\"");
        let headers = [("content-type", "text/xml; charset=\"utf-8\""), ("soapaction", soap.as_str())];
        let (status, xml) = http::request("POST", url, &headers, body).await?;
        let doc = Document::parse(xml.trim());
        if status != 200 {
            let find = |name| doc.as_ref().ok().and_then(|d| d.descendants().find(|n| n.tag_name().name() == name)?.text().map(str::to_owned));
            let code = find("errorCode").and_then(|c| c.trim().parse().ok()).unwrap_or(0);
            return Err(Refused { action: action.into(), code, text: find("errorDescription").unwrap_or_else(|| format!("status {status}")) }.into());
        }
        let doc = doc?;
        let answer = doc.descendants().find(|n| n.tag_name().name() == format!("{action}Response"));
        Ok(answer.into_iter().flat_map(|a| a.children()).filter(|n| n.is_element()).map(|n| (n.tag_name().name().into(), n.text().unwrap_or("").into())).collect())
    }

    pub async fn transport(&self, action: &str, args: &[(&str, &str)]) -> Result<HashMap<String, String>> {
        let mut all = vec![("InstanceID", "0")];
        all.extend(args);
        self.call(TRANSPORT, action, &all).await
    }

    /// The formats the device lists, and whether it takes the next song early.
    pub async fn abilities(&self) -> (Vec<Limit>, bool) {
        let sink = match self.call("ConnectionManager", "GetProtocolInfo", &[]).await {
            Ok(mut r) => r.remove("Sink").unwrap_or_default(),
            Err(_) => String::new(),
        };
        let gapless = match self.scpd.get(TRANSPORT) {
            Some(u) => http::get(u).await.is_ok_and(|x| x.contains("SetNextAVTransportURI")),
            None => false,
        };
        (sink_limits(&sink), gapless)
    }
}

/// An action that the device turned down.
#[derive(Debug)]
struct Refused {
    action: String,
    code: u32,
    text: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} was refused ({}: {})", self.action, self.code, self.text)
    }
}

impl std::error::Error for Refused {}

fn sink_limits(sink: &str) -> Vec<Limit> {
    let mut limits: Vec<Limit> = Vec::new();
    for item in sink.split(',') {
        let mut parts = item.trim().split(':');
        if parts.next() != Some("http-get") {
            continue;
        }
        let Some(mime) = parts.nth(1) else { continue };
        let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        // Devices do not say how far they go. FLAC and WAV are tried as they are, and sent at 48 kHz if refused.
        let codecs: &[(&'static str, u32, u32)] = match base.as_str() {
            "audio/flac" | "audio/x-flac" => &[("flac", 192_000, 24)],
            "audio/mpeg" | "audio/mp3" | "audio/x-mp3" => &[("mp3", 48_000, 0)],
            "audio/mp4" | "audio/m4a" | "audio/x-m4a" => &[("aac", 96_000, 0)],
            "audio/x-alac" | "audio/alac" => &[("alac", 192_000, 24)],
            "audio/wav" | "audio/x-wav" | "audio/wave" => &[("pcm", 192_000, 24)],
            "audio/l16" => &[("l16", 48_000, 16)],
            "audio/ogg" | "audio/x-ogg" | "application/ogg" => &[("vorbis", 48_000, 0)],
            "audio/opus" | "audio/x-opus" => &[("opus", 48_000, 0)],
            "*" | "audio/*" => &[("flac", 192_000, 24), ("mp3", 48_000, 0), ("pcm", 192_000, 24)],
            _ => &[],
        };
        for (codec, rate, bits) in codecs {
            if !limits.iter().any(|l| l.codec == *codec) {
                let mut l = limit(codec, *rate, *bits);
                if !base.contains('*') && *codec != "l16" {
                    l.mime = base.clone();
                }
                limits.push(l);
            }
        }
    }
    if limits.is_empty() {
        limits = vec![limit("mp3", 48_000, 0), limit("pcm", 48_000, 16)];
    }
    limits
}

fn clock(ms: i64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn parse_clock(s: &str) -> Option<i64> {
    let mut total = 0.0;
    for part in s.trim().split(':') {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    s.contains(':').then_some((total * 1000.0) as i64)
}

/// The description of a song that speakers show on their screens.
fn didl(m: &Media, p: &Published, sonos: bool) -> String {
    let d = &p.delivery;
    let extra = if d.codec == "l16" { format!("DLNA.ORG_PN=LPCM;{DLNA}") } else if sonos { "*".into() } else { DLNA.into() };
    let mut s = String::from(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\"><item id=\"-1\" parentID=\"-1\" restricted=\"1\">",
    );
    let mut add = |tag: &str, v: &str| {
        if !v.is_empty() {
            s.push_str(&format!("<{tag}>{}</{tag}>", escape(v)));
        }
    };
    add("dc:title", if m.title.is_empty() { "Sonora" } else { &m.title });
    add("dc:creator", &m.artist);
    add("upnp:artist", &m.artist);
    add("upnp:album", &m.album);
    add("upnp:albumArtURI", p.cover.as_deref().unwrap_or(""));
    add("upnp:class", "object.item.audioItem.musicTrack");
    if sonos {
        // Sonos files each song under a music service. This one stands for none.
        s.push_str("<desc id=\"cdudn\" nameSpace=\"urn:schemas-rinconnetworks-com:metadata-1-0/\">RINCON_AssociatedZPUDN</desc>");
    }
    s.push_str(&format!(
        "<res protocolInfo=\"http-get:*:{}:{extra}\" duration=\"{}.000\" sampleFrequency=\"{}\" nrAudioChannels=\"2\">{}</res></item></DIDL-Lite>",
        escape(&content_type(d)), clock(m.audio.duration_ms), d.rate, escape(&p.url)
    ));
    s
}

struct Song {
    media: Media,
    file: Published,
    /// Sent in the simple form because the device refused the better one.
    simple: bool,
    /// There is nothing left to fall back to.
    plain: bool,
    /// Its place in the Sonos queue.
    number: u32,
    /// The device has it, and moves on to it by itself.
    handed_over: bool,
}

struct Driver {
    speaker: Speaker,
    dev: Arc<Device>,
    relay: Arc<Relay>,
    out: Out,
    now: Option<Song>,
    next: Option<Song>,
    /// The device has reported that the current song plays.
    began: bool,
    since: Instant,
    start_at: i64,
    paused: bool,
    /// The last pause, resume or seek. The device needs a moment before its reports show it.
    asked: Option<Instant>,
    /// The device just went on to a new song. Some do so a little before the old one has finished sounding,
    /// and report its position until then.
    moved: Option<Instant>,
    /// Last position the device reported.
    seen_ms: i64,
    errors: u32,
    polls: u32,
}

pub async fn connect(speaker: Speaker, dev: Arc<Device>, relay: Arc<Relay>, cmds: Cmds, out: Out) -> Result<()> {
    dev.transport("GetTransportInfo", &[]).await.map_err(|_| anyhow!("{} does not answer.", speaker.name))?;
    let d = Driver {
        speaker, dev, relay, out,
        now: None,
        next: None,
        began: false,
        since: Instant::now(),
        start_at: 0,
        paused: false,
        asked: None,
        moved: None,
        seen_ms: 0,
        errors: 0,
        polls: 0,
    };
    d.read_volume().await;
    tokio::spawn(d.run(cmds));
    Ok(())
}

impl Driver {
    async fn run(mut self, mut cmds: Cmds) {
        loop {
            let left = self.now.as_ref().map_or(i64::MAX, |s| s.media.audio.duration_ms - self.out.position_ms());
            let pause = if !self.began || left < 4000 { 300 } else if self.paused { 3000 } else { 1000 };
            tokio::select! {
                c = cmds.next() => match c {
                    Some(c) => self.command(c).await,
                    None => {
                        if self.now.is_some() {
                            let _ = self.dev.transport("Stop", &[]).await;
                        }
                        return;
                    }
                },
                _ = tokio::time::sleep(Duration::from_millis(pause)), if self.now.is_some() => {
                    match self.poll().await {
                        Ok(()) => self.errors = 0,
                        Err(e) => {
                            tracing::debug!("{}: {e:#}", self.speaker.name);
                            self.errors += 1;
                        }
                    }
                    if self.errors >= 5 {
                        self.out.idle();
                        self.out.event(Event::Lost { message: format!("{} stopped answering.", self.speaker.name) });
                        return;
                    }
                }
            }
        }
    }

    async fn command(&mut self, c: Cmd) {
        if matches!(c, Cmd::Pause | Cmd::Resume | Cmd::Seek(_)) {
            self.asked = Some(Instant::now());
        }
        let result = match c {
            Cmd::Play(m, at) => {
                self.next = None;
                self.start(*m, at, false).await;
                Ok(())
            }
            Cmd::Next(m) => self.set_next(m.map(|m| *m)).await,
            Cmd::Pause if self.now.is_some() => {
                self.paused = true;
                self.out.status(Status::Paused);
                self.dev.transport("Pause", &[]).await.map(drop)
            }
            Cmd::Resume if self.now.is_some() => {
                self.paused = false;
                self.play().await.map(|()| if self.began { self.out.status(Status::Playing) })
            }
            Cmd::Seek(ms) if self.now.is_some() => {
                self.out.position(ms, 0);
                self.moved = None;
                self.seen_ms = ms;
                if self.began { self.seek(ms).await } else {
                    self.start_at = ms;
                    Ok(())
                }
            }
            Cmd::Stop => {
                self.now = None;
                self.next = None;
                self.out.idle();
                self.dev.transport("Stop", &[]).await.map(drop)
            }
            Cmd::Volume(v) => {
                self.out.volume(v);
                self.write_volume(v).await
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::warn!("{}: {e:#}", self.speaker.name);
        }
    }

    async fn play(&self) -> Result<()> {
        self.dev.transport("Play", &[("Speed", "1")]).await.map(drop)
    }

    async fn seek(&self, ms: i64) -> Result<()> {
        self.dev.transport("Seek", &[("Unit", "REL_TIME"), ("Target", &clock(ms))]).await.map(drop)
    }

    fn publish(&self, media: Media, simple: bool) -> Result<Song> {
        let d = if simple { crate::media::plain(&self.speaker.limits, &media.audio) } else { self.speaker.delivery(&media.audio) };
        let plain = simple || !worth_retrying(&d);
        let file = self.relay.publish(&media, d, self.speaker.address)?;
        Ok(Song { media, file, simple, plain, number: 0, handed_over: false })
    }

    /// Starts a song, in the simple form if the device refuses the first one.
    async fn start(&mut self, media: Media, at: i64, simple: bool) {
        let id = media.id;
        self.began = false;
        self.paused = false;
        self.moved = None;
        self.since = Instant::now();
        self.start_at = at;
        self.seen_ms = at;
        let mut simple = simple;
        loop {
            let mut song = match self.publish(media.clone(), simple) {
                Ok(s) => s,
                Err(e) => {
                    self.now = None;
                    return self.out.failed(id, e.to_string());
                }
            };
            self.out.song(id, song.file.delivery.clone(), at, Status::Loading);
            match self.load(&mut song).await {
                Ok(()) => {
                    self.now = Some(song);
                    return;
                }
                Err(e) if !song.plain && e.is::<Refused>() => {
                    tracing::info!("{}: {e:#}; trying a simpler format", self.speaker.name);
                    simple = true;
                }
                Err(e) => {
                    self.now = None;
                    return self.out.failed(id, format!("{} could not play this song: {e}", self.speaker.name));
                }
            }
        }
    }

    async fn load(&self, song: &mut Song) -> Result<()> {
        let sonos = self.dev.sonos.is_some();
        let meta = didl(&song.media, &song.file, sonos);
        if sonos {
            self.dev.transport("RemoveAllTracksFromQueue", &[]).await?;
            song.number = self.enqueue(&song.file.url, &meta).await?;
            let queue = format!("x-rincon-queue:{}#0", self.dev.udn);
            self.dev.transport("SetAVTransportURI", &[("CurrentURI", &queue), ("CurrentURIMetaData", "")]).await?;
            self.dev.transport("SetPlayMode", &[("NewPlayMode", "NORMAL")]).await.ok();
            self.dev.transport("Seek", &[("Unit", "TRACK_NR"), ("Target", &song.number.to_string())]).await.ok();
        } else {
            let state = self.dev.transport("GetTransportInfo", &[]).await?.remove("CurrentTransportState").unwrap_or_default();
            if state != "STOPPED" && state != "NO_MEDIA_PRESENT" {
                self.dev.transport("Stop", &[]).await.ok(); // many devices need this before a new song
            }
            self.dev.transport("SetAVTransportURI", &[("CurrentURI", &song.file.url), ("CurrentURIMetaData", &meta)]).await?;
        }
        self.play().await
    }

    async fn enqueue(&self, url: &str, meta: &str) -> Result<u32> {
        let args = [("EnqueuedURI", url), ("EnqueuedURIMetaData", meta), ("DesiredFirstTrackNumberEnqueued", "0"), ("EnqueueAsNext", "0")];
        let r = self.dev.transport("AddURIToQueue", &args).await?;
        r.get("FirstTrackNumberEnqueued").and_then(|n| n.parse().ok()).context("no place in the queue")
    }

    async fn set_next(&mut self, media: Option<Media>) -> Result<()> {
        if self.next.as_ref().map(|n| n.media.id) == media.as_ref().map(|m| m.id) {
            return Ok(());
        }
        if let Some(old) = self.next.take().filter(|n| n.handed_over) {
            if self.dev.sonos.is_some() {
                let id = format!("Q:0/{}", old.number);
                self.dev.transport("RemoveTrackFromQueue", &[("ObjectID", &id), ("UpdateID", "0")]).await?;
            } else if media.is_none() {
                self.dev.transport("SetNextAVTransportURI", &[("NextURI", ""), ("NextURIMetaData", "")]).await?;
            }
        }
        let Some(media) = media else { return Ok(()) };
        // A device that refused the first form of this song would refuse it for the next one too.
        let simple = self.now.as_ref().is_some_and(|n| n.simple);
        self.next = Some(self.publish(media, simple)?);
        self.hand_over().await
    }

    /// Gives the next song to the device. Without that it starts when the current one has ended.
    async fn hand_over(&mut self) -> Result<()> {
        if !self.began || !self.speaker.gapless {
            return Ok(());
        }
        let Some(mut next) = self.next.take() else { return Ok(()) };
        if !next.handed_over {
            let meta = didl(&next.media, &next.file, self.dev.sonos.is_some());
            let result = if self.dev.sonos.is_some() {
                self.enqueue(&next.file.url, &meta).await.map(|n| next.number = n)
            } else {
                self.dev.transport("SetNextAVTransportURI", &[("NextURI", &next.file.url), ("NextURIMetaData", &meta)]).await.map(drop)
            };
            match result {
                Ok(()) => next.handed_over = true,
                Err(e) => tracing::info!("{}: {e:#}; the next song will start with a gap", self.speaker.name),
            }
        }
        self.next = Some(next);
        Ok(())
    }

    async fn poll(&mut self) -> Result<()> {
        // In this order. A song that ends in between would otherwise seem to play from the start again, and then to be stopped.
        let info = self.dev.transport("GetPositionInfo", &[]).await?;
        let state = self.dev.transport("GetTransportInfo", &[]).await?.remove("CurrentTransportState").unwrap_or_default();
        let get = |k: &str| info.get(k).map_or("", |s| s.as_str());
        let Some(now) = &self.now else { return Ok(()) };
        let id = now.media.id;
        let at = parse_clock(get("RelTime"));
        let at = match (at, self.moved) {
            (Some(t), Some(m)) if t > m.elapsed().as_millis() as i64 + 3500 && m.elapsed() < Duration::from_secs(10) => None,
            (at, _) => at,
        };
        let uri = get("TrackURI");
        let near_end = self.out.position_ms() >= now.media.audio.duration_ms - 3000;

        // Did the device move on by itself?
        let moved = self.next.as_ref().is_some_and(|n| {
            n.handed_over && if uri.is_empty() || now.file.is(uri) {
                // Some devices keep showing the first address, but their clock starts again.
                near_end && self.began && !now.file.is(uri) && at.is_some_and(|t| t < 3000 && t + 3000 < self.seen_ms)
            } else {
                n.file.is(uri)
            }
        });
        if moved {
            let next = self.next.take().unwrap();
            self.out.event(Event::Finished { media: id });
            let at = at.filter(|t| *t < 3000).unwrap_or(0);
            self.out.song(next.media.id, next.file.delivery.clone(), at, Status::Playing);
            self.out.event(Event::Started { media: next.media.id });
            self.seen_ms = at;
            self.moved = Some(Instant::now());
            self.now = Some(next);
            self.since = Instant::now();
            return Ok(());
        }
        let foreign = matches!(state.as_str(), "PLAYING" | "PAUSED_PLAYBACK") && self.began && !uri.is_empty() && uri.contains("://") && !now.file.is(uri) && !uri.starts_with("x-rincon-queue");
        if foreign {
            self.now = None;
            self.next = None;
            self.out.idle();
            self.out.event(Event::Stopped { media: id });
            return Ok(());
        }

        let settling = self.began && self.asked.is_some_and(|t| t.elapsed() < Duration::from_millis(800));
        match state.as_str() {
            "PLAYING" | "PAUSED_PLAYBACK" | "TRANSITIONING" if settling => {}
            "PLAYING" => {
                if !self.began {
                    self.began = true;
                    self.out.status(Status::Playing);
                    self.out.event(Event::Started { media: id });
                    if self.start_at > 0 {
                        self.out.position(self.start_at, 0);
                        if let Err(e) = self.seek(self.start_at).await {
                            tracing::info!("{}: {e:#}", self.speaker.name);
                            self.out.position(0, 0);
                        }
                    }
                    if self.paused {
                        self.dev.transport("Pause", &[]).await?;
                    }
                    return self.hand_over().await;
                }
                self.paused = false;
                self.out.status(Status::Playing);
                if let Some(t) = at {
                    self.seen_ms = t;
                    self.out.position(t, 1500);
                }
            }
            "PAUSED_PLAYBACK" => {
                self.paused = true;
                self.out.status(Status::Paused);
                if let Some(t) = at {
                    self.seen_ms = t;
                    self.out.position(t, 1500);
                }
            }
            "TRANSITIONING" => {
                if self.began {
                    self.out.position(self.seen_ms, 0); // hold the clock while the device waits for data
                }
            }
            "STOPPED" | "NO_MEDIA_PRESENT" | "ERROR_OCCURRED" => {
                if self.began && near_end {
                    let next = self.next.take();
                    self.now = None;
                    self.out.event(Event::Finished { media: id });
                    match next {
                        Some(n) => self.start(n.media, 0, n.simple).await,
                        None => self.out.idle(),
                    }
                } else if self.began {
                    self.now = None;
                    self.next = None;
                    self.out.idle();
                    self.out.event(Event::Stopped { media: id });
                } else if self.since.elapsed() > Duration::from_secs(if state == "ERROR_OCCURRED" { 1 } else { 6 }) {
                    // It accepted the song and then gave up on it.
                    let song = self.now.take().unwrap();
                    if song.plain {
                        self.next = None;
                        self.out.failed(id, format!("{} could not play this song.", self.speaker.name));
                    } else {
                        self.start(song.media, self.start_at, true).await;
                    }
                }
            }
            _ => {}
        }
        self.polls += 1;
        if self.polls.is_multiple_of(5) {
            self.read_volume().await;
        }
        Ok(())
    }

    async fn read_volume(&self) {
        let r = if self.dev.sonos.is_some() {
            self.dev.call("GroupRenderingControl", "GetGroupVolume", &[("InstanceID", "0")]).await
        } else {
            self.dev.call(RENDERING, "GetVolume", &[("InstanceID", "0"), ("Channel", "Master")]).await
        };
        if let Some(v) = r.ok().and_then(|r| r.get("CurrentVolume")?.parse::<f32>().ok()) {
            self.out.volume(v / 100.0);
        }
    }

    async fn write_volume(&self, v: f32) -> Result<()> {
        let v = ((v * 100.0).round() as u32).to_string();
        if self.dev.sonos.is_some() {
            // The snapshot keeps the balance between rooms.
            self.dev.call("GroupRenderingControl", "SnapshotGroupVolume", &[("InstanceID", "0")]).await?;
            self.dev.call("GroupRenderingControl", "SetGroupVolume", &[("InstanceID", "0"), ("DesiredVolume", &v)]).await?;
        } else if self.dev.services.contains_key(RENDERING) {
            self.dev.call(RENDERING, "SetVolume", &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredVolume", &v)]).await?;
        } else {
            bail!("this device has no volume control");
        }
        Ok(())
    }
}

/// False when the simple form would be no simpler.
fn worth_retrying(d: &Delivery) -> bool {
    d.original || d.rate > 48_000 || d.bits > 16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_formats_from_a_device() {
        let l = sink_limits("http-get:*:audio/x-flac:*,http-get:*:audio/L16;rate=44100;channels=2:DLNA.ORG_PN=LPCM,rtsp-rtp-udp:*:audio/mpeg:*,http-get:*:video/mp4:*");
        assert_eq!(l.iter().map(|l| l.codec).collect::<Vec<_>>(), ["flac", "l16"]);
        assert_eq!(l[0].mime, "audio/x-flac");
        assert_eq!(sink_limits("").len(), 2);
    }

    #[test]
    fn addresses_and_times() {
        assert_eq!(join("http://1.2.3.4:80/a/b.xml", "/c"), "http://1.2.3.4:80/c");
        assert_eq!(join("http://1.2.3.4:80/a/b.xml", "c"), "http://1.2.3.4:80/a/c");
        assert_eq!(join("http://1.2.3.4:80", "c"), "http://1.2.3.4:80/c");
        assert_eq!(parse_clock("0:01:02.500"), Some(62_500));
        assert_eq!(parse_clock("NOT_IMPLEMENTED"), None);
        assert_eq!(clock(3_723_000), "1:02:03");
    }
}
