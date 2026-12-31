//! A pretend DLNA player, which can also be a Sonos room.

use super::{Clock, Fetched, Log, fetch};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Default)]
pub struct Traits {
    /// The song ends right after an answer that it still plays.
    pub ends_unseen: bool,
    pub sonos: bool,
    /// Takes the next song early.
    pub next: bool,
    /// Accepts a song and then stops, when its rate is higher.
    pub max_rate: Option<u32>,
    /// Refuses this file type at once.
    pub refuses: Option<&'static str>,
}

#[derive(Default)]
struct Inner {
    uri: String,
    next: String,
    queue: Vec<String>,
    track: usize,
    song: Option<Fetched>,
    clock: Clock,
    volume: u32,
}

pub struct Player {
    pub traits: Traits,
    pub log: Log,
    /// Everything that was played, in order.
    pub played: Mutex<Vec<Fetched>>,
    inner: tokio::sync::Mutex<Inner>,
    pub base: String,
}

pub async fn start(traits: Traits) -> Arc<Player> {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let p = Arc::new(Player { traits, log: Default::default(), played: Default::default(), inner: Default::default(), base });
    p.inner.lock().await.volume = 30;
    let app = Router::new().route("/desc.xml", get(describe)).route("/scpd.xml", get(actions)).route("/control", post(control)).with_state(p.clone());
    tokio::spawn(async move { axum::serve(l, app).await });
    p
}

fn field(xml: &str, name: &str) -> String {
    let v = xml.split_once(&format!("<{name}>")).and_then(|(_, r)| r.split_once(&format!("</{name}>"))).map_or("", |v| v.0);
    v.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

async fn describe(State(p): State<Arc<Player>>) -> String {
    let mut names = vec!["AVTransport", "RenderingControl", "ConnectionManager"];
    if p.traits.sonos {
        names.extend(["ZoneGroupTopology", "GroupRenderingControl"]);
    }
    let service = |n: &&str| format!("<service><serviceType>urn:schemas-upnp-org:service:{n}:1</serviceType><controlURL>/control</controlURL><SCPDURL>/scpd.xml</SCPDURL></service>");
    let services: String = names.iter().map(service).collect();
    let (maker, id) = if p.traits.sonos { ("Sonos, Inc.", "RINCON_1") } else { ("Fake", "fake-1") };
    format!(
        "<?xml version=\"1.0\"?><root xmlns=\"urn:schemas-upnp-org:device-1-0\"><device><friendlyName>Den &amp; Bar</friendlyName><manufacturer>{maker}</manufacturer>\
         <modelName>One</modelName><UDN>uuid:{id}</UDN><serviceList></serviceList><deviceList><device><serviceList>{services}</serviceList></device></deviceList></device></root>"
    )
}

async fn actions(State(p): State<Arc<Player>>) -> &'static str {
    if p.traits.next { "<scpd><name>SetNextAVTransportURI</name></scpd>" } else { "<scpd/>" }
}

fn clock(d: Duration) -> String {
    format!("0:{:02}:{:02}", d.as_secs() / 60, d.as_secs() % 60)
}

fn parse(s: &str) -> Duration {
    Duration::from_secs(s.split(':').fold(0, |t, p| t * 60 + p.parse::<u64>().unwrap()))
}

impl Player {
    /// Lets time pass: ends the song, and goes on to the next one.
    async fn catch_up(&self, i: &mut Inner) {
        let Some(len) = i.song.as_ref().map(|s| s.duration()) else { return };
        if !i.clock.running() || i.clock.now() < len {
            return;
        }
        let over = i.clock.now() - len;
        self.played.lock().unwrap().push(i.song.take().unwrap());
        i.clock.set(Duration::ZERO, false);
        let next = if self.traits.sonos {
            i.track += 1;
            i.queue.get(i.track).cloned().unwrap_or_default()
        } else {
            std::mem::take(&mut i.next)
        };
        if !next.is_empty() {
            i.uri = next;
            self.play(i).await;
            i.clock.set(over, i.song.is_some());
        }
    }

    async fn play(&self, i: &mut Inner) {
        if i.song.is_none() {
            i.song = fetch(&i.uri).await.filter(|s| self.traits.max_rate.is_none_or(|m| s.rate <= m));
            i.clock.set(Duration::ZERO, i.song.is_some());
        } else if !i.clock.running() {
            let at = i.clock.now();
            i.clock.set(at, true);
        }
    }

    pub async fn volume(&self) -> u32 {
        self.inner.lock().await.volume
    }
}

async fn control(State(p): State<Arc<Player>>, h: HeaderMap, body: String) -> (StatusCode, String) {
    let action = h["soapaction"].to_str().unwrap().trim_matches('"').split_once('#').unwrap().1.to_owned();
    let mut guard = p.inner.lock().await;
    let i = &mut *guard;
    p.catch_up(i).await;
    if !action.starts_with("Get") {
        p.log.lock().unwrap().push(action.clone());
    }
    let refuse = |uri: &str| p.traits.refuses.is_some_and(|r| uri.ends_with(r));
    let mut out = String::new();
    match action.as_str() {
        "SetAVTransportURI" => {
            let uri = field(&body, "CurrentURI");
            let meta = field(&body, "CurrentURIMetaData");
            if refuse(&uri) {
                return (StatusCode::INTERNAL_SERVER_ERROR, "<e><errorCode>714</errorCode><errorDescription>Illegal MIME-Type</errorDescription></e>".into());
            }
            i.uri = match uri.starts_with("x-rincon-queue:") {
                true => {
                    i.track = 0;
                    i.queue[0].clone()
                }
                false => {
                    assert!(meta.contains("<upnp:artist>Tom &amp; &lt;Jerry&gt;</upnp:artist>"), "{meta}");
                    uri
                }
            };
            i.next.clear();
            i.song = None;
        }
        "SetNextAVTransportURI" => i.next = field(&body, "NextURI"),
        "RemoveAllTracksFromQueue" => i.queue.clear(),
        "AddURIToQueue" => {
            i.queue.push(field(&body, "EnqueuedURI"));
            out = format!("<FirstTrackNumberEnqueued>{}</FirstTrackNumberEnqueued>", i.queue.len());
        }
        "RemoveTrackFromQueue" => {
            let n: usize = field(&body, "ObjectID").strip_prefix("Q:0/").unwrap().parse().unwrap();
            i.queue.remove(n - 1);
        }
        "Play" => p.play(i).await,
        "Pause" => {
            let at = i.clock.now();
            i.clock.set(at, false);
        }
        "Stop" => {
            i.song = None;
            i.clock.set(Duration::ZERO, false);
        }
        "Seek" if field(&body, "Unit") == "TRACK_NR" => i.track = field(&body, "Target").parse::<usize>().unwrap() - 1,
        "Seek" => {
            let running = i.clock.running();
            i.clock.set(parse(&field(&body, "Target")), running);
        }
        "GetTransportInfo" => {
            let s = match (&i.song, i.clock.running()) {
                (None, _) => "STOPPED",
                (_, true) => "PLAYING",
                _ => "PAUSED_PLAYBACK",
            };
            out = format!("<CurrentTransportState>{s}</CurrentTransportState>");
            if let Some(len) = i.song.as_ref().map(|s| s.duration()).filter(|_| p.traits.ends_unseen)
                && i.clock.running() && i.clock.now() + Duration::from_millis(1500) > len
            {
                i.clock.set(len, true);
            }
        }
        "GetPositionInfo" => out = format!("<TrackURI>{}</TrackURI><RelTime>{}</RelTime>", i.uri, clock(i.clock.now())),
        "GetVolume" | "GetGroupVolume" => out = format!("<CurrentVolume>{}</CurrentVolume>", i.volume),
        "SetVolume" | "SetGroupVolume" => i.volume = field(&body, "DesiredVolume").parse().unwrap(),
        "GetProtocolInfo" => out = "<Sink>http-get:*:audio/x-flac:*,http-get:*:audio/x-wav:*,http-get:*:audio/mpeg:*</Sink>".into(),
        "GetZoneGroupState" => {
            let xml = format!("<ZoneGroupState><ZoneGroups><ZoneGroup Coordinator=\"RINCON_1\"><ZoneGroupMember UUID=\"RINCON_1\" ZoneName=\"Den\" Location=\"{}/desc.xml\"/></ZoneGroup></ZoneGroups></ZoneGroupState>", p.base);
            out = format!("<ZoneGroupState>{}</ZoneGroupState>", xml.replace('<', "&lt;").replace('>', "&gt;"));
        }
        _ => {}
    }
    (StatusCode::OK, format!("<s:Envelope xmlns:s=\"x\"><s:Body><u:{action}Response xmlns:u=\"y\">{out}</u:{action}Response></s:Body></s:Envelope>"))
}
