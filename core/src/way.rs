//! The way to one server: straight over the home network, or through a direct connection from elsewhere.
//! Everything in the app talks to one port on this device that stays the same, so music plays on when the way changes.

use crate::discover;
use crate::server::{self, resolve};
use anyhow::{Result, anyhow, bail, ensure};
use sonora_away::{Door, Peer, Spot, quinn};
use sonora_trust::Pin;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

pub struct Way {
    inner: Arc<Inner>,
    port: u16,
    task: JoinHandle<()>,
}

struct Inner {
    id: Option<String>,
    http: reqwest::Client,
    pin: Pin,
    door: Option<Door>,
    /// Whether this person and the server both agreed to the public network.
    allowed: AtomicBool,
    address: RwLock<String>,
    /// The server's address on the owner's Tailscale network, if they chose that.
    other: RwLock<Option<String>>,
    /// Where the server said it can be reached from elsewhere.
    spot: RwLock<Option<Spot>>,
    state: Mutex<State>,
    /// What it is doing now to reach the server, for people. Empty when it does nothing.
    progress: Arc<RwLock<String>>,
    /// Why the last try from elsewhere failed.
    problem: RwLock<Option<String>>,
    /// Goes up when this device changed networks, which ends every connection at once.
    network: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
    home_seen: Option<Instant>,
    home_tried: Option<Instant>,
    tunnel: Option<quinn::Connection>,
    failed: Option<(Instant, String)>,
    /// The network that all this is about.
    network: u64,
}

impl Drop for Way {
    fn drop(&mut self) {
        self.task.abort();
        self.inner.network.send_modify(|n| *n += 1);
    }
}

impl Way {
    /// `id` is the server's, when it is known.
    pub fn new(address: String, id: Option<String>, http: reqwest::Client, pin: Pin, door: Option<Door>, allowed: bool) -> Result<Self> {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.set_nonblocking(true)?;
        let port = l.local_addr()?.port();
        let l = TcpListener::from_std(l)?;
        let inner = Arc::new(Inner {
            id, http, pin, door,
            allowed: allowed.into(),
            address: RwLock::new(address),
            other: Default::default(),
            spot: Default::default(),
            state: Default::default(),
            progress: Default::default(),
            problem: Default::default(),
            network: watch::channel(0).0,
        });
        let me = inner.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((s, _)) = l.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                tokio::spawn(me.clone().carry(s));
            }
        });
        Ok(Self { inner, port, task })
    }

    pub fn base(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    pub fn address(&self) -> String {
        self.inner.address.read().unwrap().clone()
    }

    pub fn set_other(&self, address: Option<String>) {
        *self.inner.other.write().unwrap() = address;
    }

    pub fn set_spot(&self, spot: Option<Spot>) {
        *self.inner.spot.write().unwrap() = spot;
    }

    pub fn allow(&self, on: bool) {
        if self.inner.allowed.swap(on, Relaxed) != on {
            self.network_changed();
        }
    }

    pub fn network_changed(&self) {
        self.inner.network.send_modify(|n| *n += 1);
    }

    /// Ends a connection from elsewhere that does not answer any more, for example after this device slept. The way is
    /// free for a new one then, long before the old one is given up.
    pub fn check(&self) {
        let me = self.inner.clone();
        tokio::spawn(async move {
            let Some(t) = me.state.lock().await.tunnel.clone() else { return };
            let before = t.stats().udp_rx.datagrams;
            // The server has to acknowledge even a stream that ends at once.
            let _ = tokio::time::timeout(Duration::from_secs(1), async { t.open_bi().await?.0.finish().map_err(anyhow::Error::from) }).await;
            let end = Instant::now() + Duration::from_secs(3);
            while t.stats().udp_rx.datagrams == before {
                if Instant::now() > end {
                    tracing::info!("the connection from elsewhere is dead");
                    return t.close(0u8.into(), b"no answer");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    /// What it is doing, or else why the last try from elsewhere failed.
    pub fn problem(&self) -> Option<String> {
        let now = self.inner.progress.read().unwrap().clone();
        if now.is_empty() { self.inner.problem.read().unwrap().clone() } else { Some(now) }
    }

    pub fn progress(&self) -> Arc<RwLock<String>> {
        self.inner.progress.clone()
    }

    /// Waits until there is a way to the server, however long that takes, and says why when there is none.
    pub async fn reach(&self) -> Result<()> {
        let mut network = self.inner.network.subscribe();
        loop {
            tokio::select! {
                r = self.inner.enter() => return r.map(drop),
                _ = network.changed() => {} // what it was doing makes no sense on another network
            }
        }
    }

    pub fn is_away(&self) -> bool {
        self.inner.state.try_lock().is_ok_and(|s| s.tunnel.as_ref().is_some_and(|t| t.close_reason().is_none()))
    }
}

impl Inner {
    async fn carry(self: Arc<Self>, mut app: TcpStream) {
        let _ = app.set_nodelay(true);
        let mut network = self.network.subscribe();
        let work = async {
            match self.enter().await {
                Ok(To::Home(mut s)) => drop(copy_bidirectional(&mut app, &mut s).await),
                Ok(To::Away(tx, rx)) => drop(copy_bidirectional(&mut app, &mut tokio::io::join(rx, tx)).await),
                Err(e) => tracing::debug!("no way to the server: {e:#}"),
            }
        };
        tokio::select! {
            _ = work => {}
            _ = network.changed() => {}
        }
    }

    async fn dial(&self) -> Result<TcpStream> {
        let base = resolve(&self.address.read().unwrap());
        let at = base.trim_start_matches("https://").to_owned();
        let s = tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(at)).await??;
        s.set_nodelay(true)?;
        Ok(s)
    }

    /// Another device can have the server's address on another network, so ask for its key too.
    async fn is_home(&self, address: &str) -> Result<()> {
        let i = tokio::time::timeout(Duration::from_secs(3), server::info(&self.http, &resolve(address))).await.map_err(|_| anyhow!(server::UNREACHABLE))??;
        ensure!(self.id.as_ref().is_none_or(|id| *id == i.id), server::UNREACHABLE);
        Ok(())
    }

    async fn search(&self) -> bool {
        let other = self.other.read().unwrap().clone();
        if let Some(a) = other && self.is_home(&a).await.is_ok() {
            *self.address.write().unwrap() = a;
            return true;
        }
        let Some(id) = &self.id else { return false };
        for f in discover::servers().await.unwrap_or_default() {
            if f.id == *id && self.is_home(&f.address).await.is_ok() {
                *self.address.write().unwrap() = f.address;
                return true;
            }
        }
        false
    }

    async fn enter(&self) -> Result<To> {
        let r = self.find_way().await;
        *self.problem.write().unwrap() = r.as_ref().err().map(|e| format!("{e:#}"));
        r
    }

    async fn find_way(&self) -> Result<To> {
        let mut s = self.state.lock().await;
        let fresh = |t: Option<Instant>, secs| t.is_some_and(|t| t.elapsed() < Duration::from_secs(secs));
        let network = *self.network.borrow();
        if s.network != network {
            *s = State { network, ..Default::default() };
        }
        if s.tunnel.as_ref().is_some_and(|t| t.close_reason().is_some()) {
            s.tunnel = None;
        }
        // While connected from elsewhere, look now and then whether this device came home.
        let look = s.tunnel.is_none() || !fresh(s.home_tried, 60);
        if look && fresh(s.home_seen, 30) && let Ok(c) = self.dial().await {
            return Ok(To::Home(c));
        }
        let address = self.address.read().unwrap().clone();
        let home = self.is_home(&address);
        tokio::pin!(home);
        // On a home network this takes a moment, and elsewhere often until the time is up. So do not wait for that.
        let mut at_home = None;
        if look {
            s.home_tried = Some(Instant::now());
            at_home = tokio::time::timeout(Duration::from_millis(700), &mut home).await.ok();
            if let Some(Ok(())) = at_home {
                (s.home_seen, s.tunnel, s.failed) = (Some(Instant::now()), None, None);
                return Ok(To::Home(self.dial().await?));
            }
            s.home_seen = None;
        }
        if s.tunnel.is_none() {
            if let Some((at, why)) = &s.failed && at.elapsed() < Duration::from_secs(5) {
                bail!("{why}");
            }
            // Also cleared when this is given up halfway.
            let doing = Doing(&self.progress);
            let known = self.spot.read().unwrap().clone();
            let away = async {
                match self.door.filter(|_| self.allowed.load(Relaxed)) {
                    Some(d) => connect(&d, self.pin, known, |step| *doing.0.write().unwrap() = step.into()).await.map(Some),
                    None => Ok(None),
                }
            };
            let search = self.search();
            tokio::pin!(search, away);
            // Whichever comes first. The search takes two seconds, and a connection from elsewhere usually three to five.
            let (mut searched, mut failed) = (false, None);
            let found = loop {
                tokio::select! {
                    r = &mut home, if at_home.is_none() => {
                        if r.is_ok() { break Ok(None) }
                        at_home = Some(r);
                    }
                    home = &mut search, if !searched => {
                        searched = true;
                        if home { break Ok(None) }
                    }
                    r = &mut away, if failed.is_none() => match r {
                        Ok(Some(c)) => break Ok(Some(c)),
                        r => failed = Some(r.err()),
                    },
                }
                if searched && let Some(Err(h)) = &at_home && let Some(e) = &mut failed {
                    break Err(e.take().unwrap_or_else(|| anyhow!("{h:#}")));
                }
            };
            match found {
                Ok(None) => {
                    (s.home_seen, s.failed) = (Some(Instant::now()), None);
                    return Ok(To::Home(self.dial().await?));
                }
                Ok(Some(c)) => (s.tunnel, s.failed) = (Some(c), None),
                Err(e) => {
                    s.failed = Some((Instant::now(), format!("{e:#}")));
                    return Err(e);
                }
            }
        }
        let (tx, rx) = s.tunnel.as_ref().expect("checked above").open_bi().await?;
        Ok(To::Away(tx, rx))
    }
}

enum To {
    Home(TcpStream),
    Away(quinn::SendStream, quinn::RecvStream),
}

struct Doing<'a>(&'a RwLock<String>);

impl Drop for Doing<'_> {
    fn drop(&mut self) {
        self.0.write().unwrap().clear();
    }
}

async fn connect(door: &Door, pin: Pin, known: Option<Spot>, step: impl Fn(&str) + Sync) -> Result<quinn::Connection> {
    // Only builds for development can use another network.
    let start: Vec<String> = std::env::var("SONORA_DHT").ok().filter(|_| cfg!(debug_assertions)).into_iter().collect();
    let peer = Peer::new(None, &start, None)?;
    let (c, steps) = peer.connect(door, pin, known, step).await?;
    tracing::info!("connected from elsewhere in {:?}", steps.connected);
    Ok(c) // this device leaves the public network here, because only the search needed it
}

/// Calls `changed` when this device gets other addresses, so when it changed networks.
pub async fn watch_network(changed: impl Fn()) {
    let here = || {
        let mut all: Vec<_> = if_addrs::get_if_addrs().unwrap_or_default().into_iter().map(|i| i.ip()).filter(|i| !i.is_loopback()).collect();
        all.sort();
        all
    };
    let mut last = here();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = here();
        if now != last {
            last = now;
            changed();
        }
    }
}
