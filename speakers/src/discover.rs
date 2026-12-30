//! Finds speakers: mDNS for Cast, AirPlay and Sonos, SSDP for DLNA and Sonos.

use crate::media::limit;
use crate::upnp::Device;
use crate::{Kind, Link, Need, Speaker, airplay, http, sonos};
use anyhow::{Context, Result, bail};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

const CAST: &str = "_googlecast._tcp.local.";
const RAOP: &str = "_raop._tcp.local.";
const AIRPLAY: &str = "_airplay._tcp.local.";
const SONOS: &str = "_sonos._tcp.local.";

/// Time between searches while nobody is looking.
const PAUSE: Duration = Duration::from_secs(90);

struct Known {
    speaker: Speaker,
    /// When it is forgotten unless it answers again. mDNS says goodbye itself.
    until: Option<Instant>,
}

struct Shared {
    known: Mutex<HashMap<String, Known>>,
    list: watch::Sender<Vec<Speaker>>,
    again: Notify,
}

#[derive(Clone)]
pub struct Found(Arc<Shared>);

impl Default for Found {
    fn default() -> Self {
        Self(Arc::new(Shared { known: Default::default(), list: watch::channel(vec![]).0, again: Notify::new() }))
    }
}

/// How well a system suits lossless, gapless playback. Lower is better.
fn rank(s: &Speaker) -> u32 {
    let flac = s.limits.iter().any(|l| l.codec == "flac");
    match s.kind {
        Kind::Sonos => 0,
        Kind::Cast | Kind::CastGroup => 1,
        Kind::Dlna if flac && s.gapless => 2,
        Kind::AirPlay if s.need.is_none() => 3,
        Kind::Dlna => 4,
        Kind::AirPlay => 5,
    }
}

impl Found {
    pub fn watch(&self) -> watch::Receiver<Vec<Speaker>> {
        self.0.list.subscribe()
    }

    pub fn refresh(&self) {
        self.0.again.notify_one();
    }

    pub fn put(&self, s: Speaker) {
        self.insert(s, Some(Instant::now() + PAUSE * 2 + Duration::from_secs(20)));
    }

    /// Adds a speaker that stays until the program ends.
    pub fn keep(&self, s: Speaker) {
        self.insert(s, None);
    }

    fn insert(&self, speaker: Speaker, until: Option<Instant>) {
        let mut known = self.0.known.lock().unwrap();
        let until = if known.get(&speaker.id).is_some_and(|k| k.until.is_none()) { None } else { until };
        known.insert(speaker.id.clone(), Known { speaker, until });
        self.publish(&known);
    }

    fn remove(&self, id: &str) {
        let mut known = self.0.known.lock().unwrap();
        if known.remove(id).is_some() {
            self.publish(&known);
        }
    }

    /// Forgets speakers that stopped answering, and Sonos groups that no longer exist.
    fn tidy(&self, household: Option<&[Speaker]>) {
        let mut known = self.0.known.lock().unwrap();
        let before = known.len();
        let rooms: HashSet<&str> = household.into_iter().flatten().flat_map(|s| &s.rooms).map(|r| r.id.as_str()).collect();
        let leaders: HashSet<&str> = household.into_iter().flatten().map(|s| s.id.as_str()).collect();
        known.retain(|id, k| {
            let joined_another = k.speaker.kind == Kind::Sonos && !leaders.contains(id.as_str()) && rooms.contains(id.trim_start_matches("sonos:"));
            k.until.is_none_or(|t| t > Instant::now()) && !joined_another
        });
        if known.len() != before {
            self.publish(&known);
        }
    }

    fn publish(&self, known: &HashMap<String, Known>) {
        let mut list: Vec<Speaker> = known.values().map(|k| k.speaker.clone()).collect();
        // A Sonos group is one entry, but each of its rooms may also announce itself over AirPlay.
        let better: Vec<(IpAddr, Kind, u32)> = list.iter().filter(|s| s.kind != Kind::CastGroup).map(|s| (s.address, s.kind, rank(s))).collect();
        for s in &mut list {
            s.preferred = s.kind == Kind::CastGroup || !better.iter().any(|(a, k, r)| *a == s.address && *k != s.kind && *r < rank(s));
        }
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        self.0.list.send_if_modified(|old| {
            let same = old.len() == list.len()
                && old.iter().zip(&list).all(|(a, b)| {
                    (&a.id, &a.name, a.address, a.preferred, &a.rooms, &a.limits, a.need) == (&b.id, &b.name, b.address, b.preferred, &b.rooms, &b.limits, b.need)
                });
            *old = list;
            !same
        });
    }
}

#[derive(Default)]
pub struct Search {
    tasks: Vec<JoinHandle<()>>,
    mdns: Option<ServiceDaemon>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
        if let Some(m) = &self.mdns {
            let _ = m.shutdown();
        }
    }
}

impl Search {
    pub fn start(found: Found) -> Self {
        let mut tasks = vec![tokio::spawn(ssdp(found.clone()))];
        let mdns = ServiceDaemon::new().inspect_err(|e| tracing::warn!("cannot search with mDNS: {e}")).ok();
        for kind in [CAST, RAOP, AIRPLAY, SONOS] {
            if let Some(rx) = mdns.as_ref().and_then(|m| m.browse(kind).ok()) {
                let found = found.clone();
                tasks.push(tokio::spawn(async move {
                    // Announced name to speaker id, for when it says goodbye.
                    let mut names = HashMap::new();
                    while let Ok(e) = rx.recv_async().await {
                        match e {
                            ServiceEvent::ServiceResolved(s) => {
                                if let Some(id) = resolved(kind, &s, &found).await {
                                    names.insert(s.fullname, id);
                                }
                            }
                            ServiceEvent::ServiceRemoved(_, name) => {
                                if let Some(id) = names.remove(&name) {
                                    found.remove(&id);
                                }
                            }
                            _ => {}
                        }
                    }
                }));
            }
        }
        Self { tasks, mdns }
    }
}

async fn resolved(kind: &str, s: &ResolvedService, found: &Found) -> Option<String> {
    let ip: IpAddr = s.get_addresses_v4().into_iter().min_by_key(|a| (a.is_loopback(), a.is_link_local()))?.into();
    let txt = |k: &str| s.get_property_val_str(k).unwrap_or("");
    let label = mdns_sd::instance_name_unescaped(&s.fullname);
    let speaker = match kind {
        CAST => cast(txt("fn"), txt("md"), txt("id"), txt("ca"), ip, s.port),
        SONOS => {
            add_upnp(txt("location"), found).await.ok()?;
            return None; // forgotten by time, because its group may outlive it
        }
        _ => {
            let txt: HashMap<String, String> = s.txt_properties.iter().map(|p| (p.key().to_ascii_lowercase(), p.val_str().to_owned())).collect();
            let t = airplay::Target::from_txt(kind == RAOP, &label, &txt, SocketAddr::new(ip, s.port))?;
            // Devices announce themselves in two ways. The first one states the audio formats.
            if kind == AIRPLAY && found.0.known.lock().unwrap().contains_key(&t.id) {
                return None;
            }
            t.speaker()
        }
    };
    let id = speaker.id.clone();
    found.insert(speaker, Some(Instant::now() + Duration::from_secs(365 * 86_400)));
    Some(id)
}

fn cast(name: &str, model: &str, id: &str, abilities: &str, ip: IpAddr, port: u16) -> Speaker {
    let group = abilities.parse::<u32>().unwrap_or(0) & 32 != 0 || model == "Google Cast Group";
    Speaker {
        id: format!("cast:{}", if id.is_empty() { ip.to_string() } else { id.into() }),
        name: if name.is_empty() { "Chromecast".into() } else { name.into() },
        model: model.into(),
        kind: if group { Kind::CastGroup } else { Kind::Cast },
        address: ip,
        // https://developers.google.com/cast/docs/media
        limits: vec![limit("flac", 96_000, 24), limit("mp3", 48_000, 0), limit("aac", 96_000, 0), limit("opus", 48_000, 0), limit("vorbis", 48_000, 0), limit("pcm", 48_000, 16)],
        gapless: false,
        rooms: vec![],
        need: None,
        preferred: true,
        link: Link::Cast { port },
    }
}

/// Reads a UPnP description and turns it into speakers. A Sonos device describes its whole household.
pub async fn describe(location: &str) -> Result<Vec<Speaker>> {
    let d = Device::load(location).await?.context("this device does not play music")?;
    if sonos::is_sonos(&d) {
        return sonos::household(&d).await;
    }
    let (limits, gapless) = d.abilities().await;
    let address = location.parse::<hyper::Uri>()?.host().and_then(|h| h.parse().ok()).context("no address")?;
    Ok(vec![Speaker {
        id: format!("dlna:{}", d.udn),
        name: d.name.clone(),
        model: d.model.clone(),
        kind: Kind::Dlna,
        address,
        limits,
        gapless,
        rooms: vec![],
        need: None,
        preferred: true,
        link: Link::Upnp(Arc::new(d)),
    }])
}

async fn add_upnp(location: &str, found: &Found) -> Result<()> {
    let speakers = describe(location).await?;
    if speakers[0].kind == Kind::Sonos {
        found.tidy(Some(&speakers));
    }
    speakers.into_iter().for_each(|s| found.put(s));
    Ok(())
}

/// Finds out what is at an address that a person typed.
pub async fn probe(address: &str) -> Result<Vec<Speaker>> {
    if address.starts_with("http://") {
        return describe(address).await;
    }
    // Forms without a search, for speakers on unusual ports.
    if let Some(a) = address.strip_prefix("cast://") {
        let a: SocketAddr = a.parse()?;
        return Ok(vec![cast("", "", &a.to_string(), "", a.ip(), a.port())]);
    }
    if let Some(a) = address.strip_prefix("raop://") {
        let (a, query) = a.split_once('?').unwrap_or((a, ""));
        let mut txt: HashMap<String, String> = query.split('&').filter_map(|q| q.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
        txt.entry("md".into()).or_insert_with(|| "0,1,2".into());
        let t = airplay::Target::from_txt(true, &format!("{a}@AirPlay {a}"), &txt, a.parse()?).context("not an AirPlay speaker")?;
        return Ok(vec![t.speaker()]);
    }
    let ip: IpAddr = address.parse().context("Type an IP address, such as 192.168.1.20.")?;
    if let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect((ip, 8009))).await {
        let info = http::get(&format!("http://{ip}:8008/setup/eureka_info?params=name,device_info")).await.unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&info).unwrap_or_default();
        let id = v["device_info"]["ssdp_udn"].as_str().unwrap_or("").replace('-', "");
        return Ok(vec![cast(v["name"].as_str().unwrap_or(""), v["device_info"]["model_name"].as_str().unwrap_or(""), &id, "", ip, 8009)]);
    }
    if let Ok(s) = describe(&format!("http://{ip}:1400/xml/device_description.xml")).await {
        return Ok(s);
    }
    if let Some(l) = ask(ip).await {
        return describe(&l).await;
    }
    bail!("No speaker was found at this address.")
}

const TYPES: [&str; 2] = ["urn:schemas-upnp-org:device:MediaRenderer:1", "urn:schemas-upnp-org:device:ZonePlayer:1"];

fn question(host: SocketAddr, kind: &str) -> String {
    format!("M-SEARCH * HTTP/1.1\r\nHOST: {host}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {kind}\r\n\r\n")
}

fn location(answer: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(answer);
    s.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("location")).map(|(_, v)| v.trim().to_owned()))
}

/// Asks one device directly for its description.
async fn ask(ip: IpAddr) -> Option<String> {
    let s = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    s.send_to(question(SocketAddr::new(ip, 1900), TYPES[0]).as_bytes(), (ip, 1900)).await.ok()?;
    let mut buf = [0; 2048];
    let n = tokio::time::timeout(Duration::from_secs(3), s.recv(&mut buf)).await.ok()?.ok()?;
    location(&buf[..n])
}

async fn ssdp(found: Found) {
    for round in 0u32.. {
        search_once(&found).await;
        found.tidy(None);
        // Answers get lost easily, so the first searches come close together.
        let pause = if round < 3 { Duration::from_secs(3) } else { PAUSE };
        tokio::select! {
            _ = tokio::time::sleep(pause) => {}
            _ = found.0.again.notified() => {}
        }
    }
}

async fn search_once(found: &Found) {
    let group = SocketAddr::from((Ipv4Addr::new(239, 255, 255, 250), 1900));
    let mut listeners = tokio::task::JoinSet::new();
    for ip in if_addrs::get_if_addrs().unwrap_or_default().into_iter().map(|i| i.ip()) {
        let IpAddr::V4(v4) = ip else { continue };
        let Ok(sock) = UdpSocket::bind((v4, 0)).await else { continue };
        let s = socket2::SockRef::from(&sock);
        if s.set_multicast_if_v4(&v4).is_err() || s.set_multicast_ttl_v4(4).is_err() {
            continue;
        }
        for t in TYPES {
            let _ = sock.send_to(question(group, t).as_bytes(), group).await;
        }
        listeners.spawn(async move {
            let mut seen = HashSet::new();
            let end = tokio::time::Instant::now() + Duration::from_secs(3);
            let mut buf = [0; 2048];
            while let Ok(Ok(n)) = tokio::time::timeout_at(end, sock.recv(&mut buf)).await {
                seen.extend(location(&buf[..n]));
            }
            seen
        });
    }
    let places: HashSet<String> = listeners.join_all().await.into_iter().flatten().collect();
    // One Sonos device answers for its whole household.
    let (sonos, other): (Vec<_>, Vec<_>) = places.into_iter().partition(|p| p.ends_with(":1400/xml/device_description.xml"));
    let mut tasks = tokio::task::JoinSet::new();
    for place in other {
        let found = found.clone();
        tasks.spawn(async move {
            if let Err(e) = add_upnp(&place, &found).await {
                tracing::debug!("{place}: {e:#}");
            }
        });
    }
    let mut covered = HashSet::new();
    for place in sonos {
        if covered.contains(&place) {
            continue;
        }
        if let Ok(speakers) = describe(&place).await {
            found.tidy(Some(&speakers));
            for s in speakers {
                if let Link::Upnp(d) = &s.link {
                    covered.extend(d.sonos.iter().flat_map(|s| s.places.clone()));
                }
                found.put(s);
            }
        }
    }
    tasks.join_all().await;
}

/// Used by the AirPlay module to describe itself.
pub fn airplay_speaker(t: &airplay::Target, name: String, model: String, need: Option<Need>) -> Speaker {
    Speaker {
        id: t.id.clone(),
        name,
        model,
        kind: Kind::AirPlay,
        address: t.addr.ip(),
        limits: vec![limit("airplay", 44_100, 16)],
        gapless: true,
        rooms: vec![],
        need,
        preferred: true,
        link: Link::AirPlay(t.clone()),
    }
}
