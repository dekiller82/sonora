//! A pretend Cast device.

use super::{Clock, Fetched, Log, fetch};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
pub struct Device {
    pub port: u16,
    pub log: Log,
    pub played: Mutex<Vec<Fetched>>,
    /// Songs above this rate cannot be loaded.
    pub max_rate: Option<u32>,
    /// Reports as little as the protocol allows, and gives each song in the queue its own media session.
    pub terse: bool,
    /// Makes another sender play something in the same app.
    pub intrude: tokio::sync::Notify,
    /// Set to make another app take over.
    pub take_over: tokio::sync::Notify,
}

fn varint(d: &mut &[u8]) -> usize {
    let mut n = 0;
    for i in 0.. {
        let b = d[0];
        *d = &d[1..];
        n |= (b as usize & 0x7F) << (7 * i);
        if b < 0x80 {
            break;
        }
    }
    n
}

/// Returns destination, namespace and content.
fn decode(mut d: &[u8]) -> (String, String, Value) {
    let mut fields: [String; 8] = Default::default();
    while !d.is_empty() {
        let tag = varint(&mut d);
        let n = varint(&mut d);
        if tag & 7 == 2 {
            fields[tag >> 3] = String::from_utf8(d[..n].to_vec()).unwrap();
            d = &d[n..];
        }
    }
    let [_, _, _, to, namespace, _, body, _] = fields;
    (to, namespace, serde_json::from_str(&body).unwrap())
}

fn encode(from: &str, namespace: &str, body: Value) -> Vec<u8> {
    let mut m = vec![8, 0];
    for (field, s) in [(2, from), (3, "*"), (4, namespace), (6, &body.to_string())] {
        if field == 6 {
            m.extend([0x28, 0]);
        }
        m.push(field << 3 | 2);
        let mut n = s.len();
        while n >= 0x80 {
            m.push(n as u8 | 0x80);
            n >>= 7;
        }
        m.push(n as u8);
        m.extend(s.as_bytes());
    }
    [(m.len() as u32).to_be_bytes().to_vec(), m].concat()
}

pub async fn start(max_rate: Option<u32>, terse: bool) -> Arc<Device> {
    let cert = rcgen::generate_simple_self_signed(vec!["cast".into()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
    let config = config.with_no_client_auth().with_single_cert(vec![cert.cert.der().clone()], key.into()).unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let d = Arc::new(Device { port: l.local_addr().unwrap().port(), max_rate, terse, ..Default::default() });
    let device = d.clone();
    tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        while let Ok((tcp, _)) = l.accept().await {
            let Ok(tls) = acceptor.accept(tcp).await else { continue };
            tokio::spawn(serve(device.clone(), tls));
        }
    });
    d
}

const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const MEDIA: &str = "urn:x-cast:com.google.cast.media";

struct Player {
    session: i64,
    queue: Vec<(i64, Value)>,
    song: Option<Fetched>,
    clock: Clock,
    ids: i64,
}

impl Player {
    fn status(&self, state: &str, more: Value) -> Value {
        let items: Vec<Value> = self.queue.iter().map(|(id, m)| json!({"itemId": id, "media": m})).collect();
        let mut s = json!({"mediaSessionId": self.session, "playerState": state, "currentTime": self.clock.now().as_secs_f64(), "items": items});
        if let Some((id, m)) = self.queue.first() {
            s["currentItemId"] = (*id).into();
            s["media"] = m.clone();
        }
        s.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
        json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [s]})
    }

    fn now(&self) -> Value {
        self.status(if self.clock.running() { "PLAYING" } else { "PAUSED" }, json!({}))
    }

    async fn load(&mut self, d: &Device) -> bool {
        let url = self.queue[0].1["contentId"].as_str().unwrap().to_owned();
        self.song = fetch(&url).await.filter(|s| d.max_rate.is_none_or(|m| s.rate <= m));
        self.song.is_some()
    }
}

async fn serve(d: Arc<Device>, tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {
    let (mut rx, mut tx) = tokio::io::split(tls);
    let (msgs, mut inbox) = tokio::sync::mpsc::channel(16);
    tokio::spawn(async move {
        while let Ok(n) = rx.read_u32().await {
            let mut b = vec![0; n as usize];
            if rx.read_exact(&mut b).await.is_err() || msgs.send(decode(&b)).await.is_err() {
                return;
            }
        }
    });
    let mut p = Player { session: 0, queue: vec![], song: None, clock: Clock::default(), ids: 0 };
    let mut app = Value::Null;
    let mut level = 0.4;
    let mut told = (Value::Null, Value::Null);
    loop {
        let left = p.song.as_ref().filter(|_| p.clock.running()).map(|s| s.duration().saturating_sub(p.clock.now()));
        let mut out = vec![];
        let mut answers = json!(0);
        let receiver = |app: &Value, level: f64| {
            let apps = if app.is_null() { json!([]) } else { json!([app]) };
            (RECEIVER, "receiver-0", json!({"type": "RECEIVER_STATUS", "requestId": 0, "status": {"applications": apps, "volume": {"level": level}}}))
        };
        tokio::select! {
            m = inbox.recv() => {
                let Some((to, ns, b)) = m else { return };
                let kind = b["type"].as_str().unwrap().to_owned();
                answers = b["requestId"].clone();
                if kind != "PING" && !kind.starts_with("GET") {
                    d.log.lock().unwrap().push(kind.clone());
                }
                if ns == MEDIA {
                    assert_eq!(to, "web-1", "media messages go to the app");
                }
                match (kind.as_str(), ns.as_str()) {
                    ("PING", _) => out.push(("urn:x-cast:com.google.cast.tp.heartbeat", "receiver-0", json!({"type": "PONG"}))),
                    ("GET_STATUS", RECEIVER) => out.push(receiver(&app, level)),
                    ("SET_VOLUME", RECEIVER) => {
                        level = b["volume"]["level"].as_f64().unwrap();
                        out.push(receiver(&app, level));
                    }
                    ("LAUNCH", _) => {
                        app = json!({"appId": b["appId"], "sessionId": "s-1", "transportId": "web-1"});
                        out.push(receiver(&app, level));
                    }
                    ("STOP", RECEIVER) => app = Value::Null,
                    ("QUEUE_LOAD", _) => {
                        p.session += 1;
                        p.ids += 1;
                        p.queue = vec![(p.ids, b["items"][0]["media"].clone())];
                        if p.load(&d).await {
                            p.clock.set(Duration::from_secs_f64(b["currentTime"].as_f64().unwrap()), true);
                            out.push((MEDIA, "web-1", p.status("BUFFERING", json!({}))));
                            out.push((MEDIA, "web-1", p.now()));
                        } else {
                            out.push((MEDIA, "web-1", json!({"type": "LOAD_FAILED", "requestId": b["requestId"]})));
                        }
                    }
                    ("QUEUE_INSERT", _) => {
                        assert_eq!(b["mediaSessionId"], p.session);
                        p.ids += 1;
                        p.queue.push((p.ids, b["items"][0]["media"].clone()));
                        out.push((MEDIA, "web-1", p.now()));
                    }
                    ("QUEUE_REMOVE", _) => {
                        p.queue.retain(|(id, _)| *id != b["itemIds"][0].as_i64().unwrap());
                        out.push((MEDIA, "web-1", p.now()));
                    }
                    ("PAUSE" | "PLAY", _) => {
                        let at = p.clock.now();
                        p.clock.set(at, kind == "PLAY");
                        out.push((MEDIA, "web-1", p.now()));
                    }
                    ("SEEK", _) => {
                        let run = p.clock.running();
                        p.clock.set(Duration::from_secs_f64(b["currentTime"].as_f64().unwrap()), run);
                        out.push((MEDIA, "web-1", p.now()));
                    }
                    ("GET_STATUS", MEDIA) => out.push((MEDIA, "web-1", p.now())),
                    _ => {}
                }
            }
            _ = tokio::time::sleep(left.unwrap_or_default()), if left.is_some() => {
                d.played.lock().unwrap().push(p.song.take().unwrap());
                p.clock.set(Duration::ZERO, false);
                if p.queue.len() > 1 {
                    if d.terse {
                        out.push((MEDIA, "web-1", p.status("IDLE", json!({"idleReason": "FINISHED", "loadingItemId": p.queue[1].0}))));
                        p.session += 1;
                    }
                    p.queue.remove(0);
                    p.load(&d).await;
                    p.clock.set(Duration::ZERO, true);
                    out.push((MEDIA, "web-1", p.status("BUFFERING", json!({}))));
                    out.push((MEDIA, "web-1", p.now()));
                } else {
                    out.push((MEDIA, "web-1", p.status("IDLE", json!({"idleReason": "FINISHED"}))));
                }
            }
            _ = d.intrude.notified() => {
                let other = json!({"mediaSessionId": 99, "playerState": "PLAYING", "currentTime": 0, "media": {"contentId": "http://elsewhere/doorbell.mp3"}});
                out.push((MEDIA, "web-1", json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [other]})));
            }
            _ = d.take_over.notified() => {
                app = json!({"appId": "OTHER", "sessionId": "s-2", "transportId": "web-2"});
                out.push(receiver(&app, level));
            }
        }
        for (ns, from, mut body) in out {
            if body["requestId"] == 0 {
                body["requestId"] = answers.clone();
            }
            if d.terse && let Some(s) = body["status"].get_mut(0).and_then(|s| s.as_object_mut()) {
                // The song and the queue are only repeated when they changed.
                let known = (s["media"].clone(), s.get("items").cloned().unwrap_or_default());
                if known == told {
                    s.remove("media");
                    s.remove("items");
                } else {
                    told = known;
                }
            }
            if tx.write_all(&encode(from, ns, body)).await.is_err() {
                return;
            }
        }
        let _ = tx.flush().await;
    }
}
