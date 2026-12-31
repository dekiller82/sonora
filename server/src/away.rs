//! Lets signed-in devices reach this server away from home, without open ports. Off until an administrator chooses it.

use crate::api::hash_token;
use crate::door::{Guest, Io, Peer};
use crate::{App, network, now_ms, random_hex};
use rusqlite::{Connection, OptionalExtension, params};
use sonora_away::{Door, Guests, Host, Last, Spot, quinn};
use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;

/// Enough for a family, and little enough traffic for the notes.
const MOST: i64 = 60;
/// A device that was not here for this long gets notes again, in case it lost what it remembered, for example because
/// its computer went back to a backup.
const REMEMBERS: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Default)]
pub struct Away {
    pub changed: Notify,
    /// Whether devices can find this server now.
    pub ready: AtomicBool,
    links: Mutex<Vec<(Door, quinn::Connection)>>,
    /// Where this server is, as seen from elsewhere.
    here: Mutex<Option<Spot>>,
    /// Which [`Spot::id`] each device said it keeps, and when. Not kept after a restart: then everyone is told anew.
    know: Mutex<HashMap<Door, (String, Instant)>>,
}

/// Where this server is, for a device that will need it elsewhere.
pub fn here(app: &App) -> Option<Spot> {
    app.away.here.lock().unwrap().clone().filter(|_| on(app))
}

/// A device says that it keeps where the server is. It gets no more notes in the public network until that changes.
pub fn knows(app: &App, token_hash: &str, spot: String) -> rusqlite::Result<()> {
    let door: Option<String> = app.db.lock().query_row("SELECT door FROM doors WHERE token_hash=?", [token_hash], |r| r.get(0)).optional()?;
    if let Some(d) = door.and_then(|d| Door::parse(&d)) && here(app).is_some_and(|h| h.id() == spot) {
        app.away.know.lock().unwrap().insert(d, (spot, Instant::now()));
    }
    Ok(())
}

/// The administrator's choice: `direct`, `tailscale`, `home`, or nothing yet.
pub fn choice(app: &App) -> Option<String> {
    app.db.setting("away")
}

pub fn on(app: &App) -> bool {
    choice(app).as_deref() == Some("direct")
}

/// This server's address on Tailscale, for the apps, when the administrator chose that.
pub fn tailscale(app: &App) -> Option<String> {
    network::tailscale(app).filter(|_| choice(app).as_deref() == Some("tailscale"))
}

/// Makes the secret with which a signed-in device finds and enters this server from elsewhere.
pub fn new_door(c: &Connection, token_hash: &str) -> rusqlite::Result<String> {
    let door = random_hex(32);
    c.execute("INSERT INTO doors VALUES(?,?)", params![token_hash, door])?;
    Ok(door)
}

/// Everyone who may enter, and as what.
fn known(app: &App) -> anyhow::Result<HashMap<Door, Guest>> {
    let mut all = HashMap::new();
    for (door, _) in app.invites.doors() {
        all.extend(Door::parse(&door).map(|d| (d, Guest::Invited)));
    }
    let c = app.db.lock();
    let mut q = c.prepare("SELECT door,NULL,9e18 FROM recovery UNION ALL SELECT d.door,d.token_hash,s.seen FROM doors d JOIN sessions s USING(token_hash) ORDER BY 3 DESC LIMIT ?")?;
    for r in q.query_map([MOST], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))? {
        let (door, token) = r?;
        all.extend(Door::parse(&door).map(|d| (d, token.map_or(Guest::Invited, |t| Guest::Device(t.into())))));
    }
    Ok(all)
}

/// The people and devices of this moment. When one is gone, the others get a new meeting place.
fn guests(app: &App, last: &mut Option<Guests>) -> Guests {
    let mut doors: Vec<Door> = match known(app) {
        Ok(k) => k.into_keys().collect(),
        Err(e) => {
            tracing::error!("cannot read the devices: {e:#}");
            vec![]
        }
    };
    doors.sort_by_key(|d| d.0);
    let gone = last.as_ref().is_some_and(|l| l.doors.iter().any(|d| !doors.contains(d)));
    let kept = app.db.setting("knock").and_then(|k| Door::parse(&k)).filter(|_| !gone);
    let knock = kept.unwrap_or_else(|| {
        let new = random_hex(32);
        let _ = app.db.set_setting("knock", &new);
        Door::parse(&new).expect("just made")
    });
    app.away.links.lock().unwrap().retain(|(d, c)| {
        let stays = doors.contains(d);
        if !stays {
            c.close(1u8.into(), b"signed out");
        }
        stays && c.close_reason().is_none()
    });
    let mut know = app.away.know.lock().unwrap();
    know.retain(|d, k| doors.contains(d) && k.1.elapsed() < REMEMBERS);
    let g = Guests { know: know.iter().map(|(d, k)| (*d, k.0.clone())).collect(), doors, knock };
    *last = Some(g.clone());
    g
}

struct Notes<'a> {
    app: &'a App,
    last: Option<Guests>,
}

impl Host for Notes<'_> {
    fn guests(&mut self) -> Guests {
        guests(self.app, &mut self.last)
    }

    fn status(&mut self, ready: bool, here: Option<&Spot>) {
        let away = &self.app.away;
        if away.ready.swap(ready, Relaxed) != ready {
            tracing::info!("{}", if ready { "Signed-in apps can find this server from anywhere now" } else { "Apps elsewhere cannot find this server at the moment" });
        }
        let new = {
            let mut old = away.here.lock().unwrap();
            let new = here.is_some_and(|h| old.as_ref().is_none_or(|o| o.id() != h.id()));
            *old = here.cloned();
            new
        };
        if new {
            tracing::info!("This server has a new address as seen from elsewhere");
            self.app.hub.library_changed(); // connected apps read it, and then need no note
        }
    }

    fn keep(&mut self, last: Last) {
        let kept = serde_json::to_string(&last).map_err(anyhow::Error::from).and_then(|l| self.app.db.set_setting("away_last", &l));
        if let Err(e) = kept {
            tracing::warn!("cannot keep where this server is: {e:#}");
        }
    }

    fn forgot(&mut self, door: Door) {
        self.app.away.know.lock().unwrap().remove(&door);
    }
}

/// Ends the connections from elsewhere before the server stops, so that the apps start looking for it at once.
pub fn close(app: &App) {
    for (_, c) in app.away.links.lock().unwrap().drain(..) {
        c.close(0u8.into(), b"the server stops");
    }
}

/// Waits for the administrator's choice, and follows it when it changes.
pub async fn run(app: Arc<App>, tls: TlsAcceptor, to: mpsc::Sender<(Io, Peer)>) {
    loop {
        let changed = app.away.changed.notified();
        if on(&app) {
            tokio::select! {
                _ = changed => if on(&app) { continue },
                e = open(&app, &tls, &to) => {
                    tracing::warn!("the connection from elsewhere stopped: {e:#}");
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
            app.away.ready.store(false, Relaxed);
            *app.away.here.lock().unwrap() = None;
            app.away.know.lock().unwrap().clear();
            for (_, c) in app.away.links.lock().unwrap().drain(..) {
                c.close(0u8.into(), b"switched off");
            }
        } else {
            changed.await;
        }
    }
}

async fn open(app: &Arc<App>, tls: &TlsAcceptor, to: &mpsc::Sender<(Io, Peer)>) -> anyhow::Error {
    // Only builds for development can use another network, so nobody can lead a real server astray.
    let start: Vec<String> = std::env::var("SONORA_DHT").ok().filter(|_| cfg!(debug_assertions)).into_iter().collect();
    let last = app.db.setting("away_last").and_then(|l| serde_json::from_str(&l).ok());
    let peer = match sonora_away::Peer::new(Some(&app.identity), &start, last) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let mut host = Notes { app, last: None };
    let notes = peer.serve(&mut host);
    let turns = Arc::new(Semaphore::new(32));
    let visits = async {
        while let Some(new) = peer.endpoint.accept().await {
            let Ok(turn) = turns.clone().try_acquire_owned() else {
                new.refuse();
                continue;
            };
            let (app, tls, to) = (app.clone(), tls.clone(), to.clone());
            tokio::spawn(async move {
                let entered = tokio::time::timeout(Duration::from_secs(10), async {
                    let c = new.await?;
                    let mut door = None;
                    let who = sonora_away::Peer::greet(&c, |d| {
                        door = Some(d);
                        known(&app).ok()?.remove(&d)
                    })
                    .await?;
                    anyhow::Ok((c, door.expect("it was shown"), who))
                });
                let (c, door, who) = match entered.await {
                    Ok(Ok(e)) => e,
                    Ok(Err(e)) => return tracing::info!("A connection from elsewhere was refused: {e:#}"),
                    Err(_) => return tracing::info!("A connection from elsewhere took too long"),
                };
                tracing::info!("{} connected from elsewhere", if matches!(who, Guest::Device(_)) { "A signed-in device" } else { "A device with an invitation" });
                drop(turn);
                app.away.links.lock().unwrap().push((door, c.clone()));
                while let Ok((tx, rx)) = c.accept_bi().await {
                    let peer = Peer { addr: c.remote_address(), encrypted: true, away: Some(who.clone()) };
                    let (tls, to) = (tls.clone(), to.clone());
                    tokio::spawn(async move {
                        // The app speaks to the server the same way as at home, inside the tunnel.
                        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(10), tls.accept(Stream(tx, rx))).await {
                            let _ = to.send((Io::Away(Box::new(s)), peer)).await;
                        }
                    });
                }
            });
        }
    };
    tokio::select! {
        _ = notes => {}
        _ = visits => {}
    }
    anyhow::anyhow!("the network connection closed")
}

/// One stream of a connection from elsewhere.
pub struct Stream(quinn::SendStream, quinn::RecvStream);

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.1), cx, b)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.0), cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.0), cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.0), cx)
    }
}

/// A code that lets its owner back in when no signed-in device is near. It works once.
pub fn new_recovery(app: &App, user: i64, maker: &str) -> anyhow::Result<(String, String)> {
    let (code, door) = (random_hex(16), random_hex(32));
    app.db.lock().execute("INSERT OR REPLACE INTO recovery VALUES(?,?,?,?,?)", params![user, hash_token(&code), door, now_ms(), maker])?;
    Ok((code, door))
}
