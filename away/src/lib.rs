//! Reaches a server away from home without a server in the middle and without open ports.
//!
//! Both sides leave short encrypted notes in the public network that BitTorrent uses to find peers (the
//! "mainline DHT"). The server leaves a note for each device, which says where the server is now. The app's note
//! says where the app is, and the server looks for it every few seconds. Then both send to each other at once, so that each router takes what arrives
//! as an answer, and a QUIC connection runs straight between them. The app checks the server's certificate.

mod crypto;
mod note;
mod pace;
mod socket;

pub use crypto::Door;
use anyhow::{Context, Result, bail, ensure};
use mainline::{Dht, async_dht::AsyncDht};
use note::Spot;
pub use quinn;
use quinn::{Connection, Endpoint, EndpointConfig};
use futures_util::StreamExt;
use socket::Socket;
use sonora_trust::{Identity, Pin};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(3);
/// The network forgets notes after about two hours.
const REPEAT: Duration = Duration::from_secs(30 * 60);

fn public(a: SocketAddr) -> bool {
    matches!(a.ip(), std::net::IpAddr::V4(v) if !v.is_private())
}

fn outside(s: &Spot) -> Option<std::net::Ipv4Addr> {
    s.at.iter().find(|a| public(**a)).and_then(|a| match a.ip() {
        std::net::IpAddr::V4(v) => Some(v),
        _ => None,
    })
}

/// This device's outside address, from what each node says, and whether its router uses a new port for each of them.
/// One node that lies changes nothing when others agree.
fn agreed(seen: &[SocketAddrV4]) -> (Option<SocketAddrV4>, bool) {
    let votes = |same: &dyn Fn(&SocketAddrV4) -> bool| seen.iter().filter(|s| same(s)).count();
    let Some(best) = seen.iter().max_by_key(|a| (votes(&|b| b == *a), votes(&|b| b.ip() == a.ip()))) else { return (None, false) };
    (Some(*best), votes(&|b| b == best) == 1 && votes(&|b| b.ip() == best.ip()) > 1)
}

pub struct Peer {
    pub endpoint: Endpoint,
    socket: Arc<Socket>,
    dht: AsyncDht,
}

/// Who may find the server.
#[derive(Clone, PartialEq, Eq)]
pub struct Guests {
    pub doors: Vec<Door>,
    /// Shared by all of them, and replaced when one of them has to go.
    pub knock: Door,
}

/// What [`Peer::connect`] is doing, for people.
pub const JOINING: &str = "Joining BitTorrent's network";
pub const LOOKING: &str = "Looking for your server";
pub const ASKING: &str = "Asking your server to connect";
pub const OPENING: &str = "Opening a direct connection";

/// How long to look for the server's note. A new invitation's note takes a few seconds to arrive everywhere.
const FIND: Duration = Duration::from_secs(40);
/// How long both sides try to get through to each other.
const OPEN: Duration = Duration::from_secs(45);

/// How long each step took, for the log.
#[derive(Debug, Default, Clone)]
pub struct Steps {
    pub found_server: Duration,
    pub left_note: Duration,
    pub connected: Duration,
    pub from: Vec<SocketAddr>,
    pub to: Vec<SocketAddr>,
}

fn quic(server: Option<&Identity>, socket: &Arc<Socket>) -> Result<Endpoint> {
    let config = server.map(crypto::server_config).transpose()?;
    Ok(Endpoint::new_with_abstract_socket(EndpointConfig::default(), config, socket.clone(), Arc::new(quinn::TokioRuntime))?)
}

impl Peer {
    /// `bootstrap` holds nodes of the network to start from, or is empty for the well-known ones.
    pub fn new(server: Option<&Identity>, bootstrap: &[String]) -> Result<Self> {
        let socket = Socket::bind()?;
        let endpoint = quic(server, &socket)?;
        let mut b = Dht::builder();
        if bootstrap.is_empty() {
            b.bootstrap(&["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "dht.libtorrent.org:25401"]);
        } else {
            b.bootstrap(bootstrap);
        }
        Ok(Self { endpoint, socket, dht: b.build()?.as_async() })
    }

    /// Reads the secret that a new connection shows, and answers with whether it is good.
    pub async fn greet<T>(c: &Connection, known: impl FnOnce(Door) -> Option<T>) -> Result<T> {
        let (mut tx, mut rx) = c.accept_bi().await?;
        let shown = rx.read_to_end(32).await?.try_into().ok().map(Door);
        let who = shown.and_then(known);
        tx.write_all(if who.is_some() { b"y" } else { b"n" }).await?;
        tx.finish()?;
        let _ = tx.stopped().await;
        who.context("an unknown device")
    }

    /// Nodes that answer notes about `target`, closest first.
    async fn nodes(&self, target: mainline::Id) -> Vec<SocketAddrV4> {
        self.dht.get_closest_nodes(target).await.iter().map(|n| n.address()).take(16).collect()
    }

    /// Every address this device may be reached at. The outside one is what several nodes say they see.
    fn spot(&self, seen: &[SocketAddrV4]) -> Spot {
        let port = self.socket.port();
        let (mine, strict) = agreed(seen);
        let mut out: Vec<SocketAddr> = mine.into_iter().map(Into::into).collect();
        for i in if_addrs::get_if_addrs().unwrap_or_default() {
            let ip = i.ip();
            let useful = match ip {
                std::net::IpAddr::V4(v) => v.is_private(),
                std::net::IpAddr::V6(v) => v.segments()[0] & 0xe000 == 0x2000,
            };
            if useful && !out.iter().any(|a| a.ip() == ip) {
                out.push((ip, port).into());
            }
        }
        out.truncate(12);
        Spot { at: out, strict, knock: String::new() }
    }

    /// Lets apps find this server. Runs until dropped. `guests` is asked again and again who may, and `status` hears
    /// whether the notes are out. Connections arrive at `endpoint`.
    pub async fn serve(&self, mut guests: impl FnMut() -> Guests, status: impl Fn(bool)) {
        let (mut nodes, mut nodes_at) = (vec![], None::<Instant>);
        // What each device was told, and when.
        let mut told: HashMap<Door, (Spot, Instant)> = HashMap::new();
        // Notes from apps that were answered. Every note is different, even with the same content.
        let mut answered = VecDeque::new();
        let mut place = None;
        let mut strict = None;
        let mut old = None::<Spot>;
        loop {
            let g = guests();
            if place != Some(g.knock) {
                (place, nodes_at) = (Some(g.knock), None);
            }
            let knock = g.knock.knock(&g.knock);
            if nodes.is_empty() || nodes_at.is_none_or(|t| t.elapsed() > REPEAT) {
                nodes = self.nodes(knock.target()).await;
                nodes_at = Some(Instant::now());
            }
            let r = note::ask(&self.socket, &nodes, &knock, Duration::from_millis(1200)).await;
            if r.seen.is_empty() {
                nodes_at = None; // offline, or these nodes are gone
                status(false);
                tokio::time::sleep(POLL).await;
                continue;
            }
            let mut here = Spot { knock: hex::encode(g.knock.0), ..self.spot(&r.seen) };
            // The port of a strict router is a different one each time and of no use, so it is no reason for new notes.
            if here.strict && let Some(old) = &old && old.strict && old.at.first().map(|a| a.ip()) == here.at.first().map(|a| a.ip()) {
                here.at[0] = old.at[0];
            }
            old = Some(here.clone());
            if strict.replace(here.strict) != Some(here.strict) {
                tracing::info!("This router uses {} outside port for every destination", if here.strict { "a new" } else { "the same" });
            }
            told.retain(|d, _| g.doors.contains(d));
            let due: Vec<Door> = g.doors.iter().filter(|d| told.get(d).is_none_or(|(s, at)| *s != here || at.elapsed() > REPEAT)).copied().collect();
            let left = futures_util::stream::iter(due).map(|d| {
                let here = &here;
                async move { (d, note::leave(&self.dht, &d.home(), here, 0).await) }
            });
            for (d, r) in left.buffer_unordered(8).collect::<Vec<_>>().await {
                match r {
                    Ok(()) => drop(told.insert(d, (here.clone(), Instant::now()))),
                    Err(e) => tracing::warn!("cannot leave the server's address: {e:#}"),
                }
            }
            status(told.len() == g.doors.len());
            for n in r.notes {
                if answered.contains(&n) {
                    continue;
                }
                let app = g.doors.iter().find_map(|d| note::read(&g.knock.knock(d), &n));
                answered.push_back(n);
                if answered.len() > 200 {
                    answered.pop_front();
                }
                let Some(app) = app else { continue };
                tracing::info!("An app elsewhere is asking for a connection. Its router uses {} outside port for every destination", if app.strict { "a new" } else { "the same" });
                let socket = self.socket.clone();
                tokio::spawn(async move {
                    if app.strict && let Some(ip) = outside(&app) {
                        socket.guess(ip).await;
                    } else {
                        socket.punch(&app.at, 40).await;
                    }
                });
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Connects to the server with this door, however long it has been elsewhere. `step` hears what is going on.
    pub async fn connect(&self, door: &Door, pin: Pin, step: impl Fn(&str)) -> Result<(Connection, Steps)> {
        let start = Instant::now();
        let mut steps = Steps::default();
        // The public network is much slower than the one on this computer that tests use.
        if let Some(ms) = std::env::var("SONORA_DHT_DELAY").ok().filter(|_| cfg!(debug_assertions)).and_then(|d| d.parse().ok()) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        step(JOINING);
        if !matches!(tokio::time::timeout(Duration::from_secs(20), self.dht.bootstrapped()).await, Ok(true)) {
            bail!("BitTorrent's network does not answer. The network that this device uses may block it.");
        }
        step(LOOKING);
        let find = async {
            loop {
                if let Some((_, to)) = note::find(&self.dht, &door.home()).await {
                    return to;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let to = tokio::time::timeout(FIND, find).await.ok().context("The server left no address in BitTorrent's network. Check that it runs, and that listening away from home is on.")?;
        let knock = Door::parse(&to.knock).context("The server's note cannot be read.")?.knock(door);
        let nodes = self.nodes(knock.target()).await;
        let (to, strict_server) = (to.at, to.strict);
        steps.found_server = start.elapsed();
        step(ASKING);
        let mut r = note::Asked::default();
        for _ in 0..4 {
            r = note::ask(&self.socket, &nodes, &knock, Duration::from_millis(1500)).await;
            if !r.seen.is_empty() {
                break;
            }
        }
        if r.seen.is_empty() {
            bail!("BitTorrent's network stopped answering. Try again.");
        }
        let here = self.spot(&r.seen);
        tracing::debug!("this device is at {here:?}, the server at {to:?}");
        (steps.from, steps.to) = (here.at.clone(), to.clone());
        let socket = self.socket.clone();
        let targets = to.clone();
        let punch = tokio::spawn(async move { socket.punch(&targets, 200).await });
        let config = crypto::client_config(pin)?;
        let mut tries = tokio::task::JoinSet::new();
        for a in to.iter().copied().collect::<HashSet<_>>() {
            let (ep, config, to) = (self.endpoint.clone(), config.clone(), self.socket.mapped(a));
            tries.spawn(async move {
                loop {
                    if let Ok(c) = ep.connect_with(config.clone(), to, "sonora") {
                        let r = c.await;
                        tracing::debug!("{to}: {:?}", r.as_ref().map(|_| ()));
                        match r {
                            Ok(c) => return c,
                            // Someone else answers at this address, for example another device with the same home address.
                            Err(quinn::ConnectionError::TransportError(_)) => std::future::pending().await,
                            Err(_) => {}
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            });
        }
        // The usual way cannot work from behind a strict router, so give the server many ports to find.
        let door_in = to.iter().copied().find(|a| public(*a));
        if here.strict && !strict_server && let Some(a) = door_in {
            let config = config.clone();
            tries.spawn(async move {
                loop {
                    let r = async {
                        let ep = quic(None, &Socket::over(socket::open_many(a).await?)?)?;
                        anyhow::Ok(ep.connect_with(config.clone(), a, "sonora")?.await?)
                    };
                    match r.await {
                        Ok(c) => return c,
                        Err(e) => tracing::debug!("many ports: {e:#}"),
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
        let last = r.last;
        let left = async {
            // Another app can overwrite the note, so leave it again when nothing happens.
            let (mut version, mut first) = (last, true);
            loop {
                if let Err(e) = note::leave(&self.dht, &knock, &here, version).await {
                    tracing::debug!("cannot leave a note: {e:#}");
                }
                if first {
                    first = false;
                    steps.left_note = start.elapsed();
                    step(OPENING);
                }
                tokio::time::sleep(Duration::from_secs(8)).await;
                version = note::ask(&self.socket, &nodes, &knock, Duration::from_millis(1500)).await.last.max(version) + 1;
            }
        };
        let done = async { tries.join_next().await };
        let c = tokio::select! {
            c = done => c,
            _ = left => None,
            _ = tokio::time::sleep(OPEN) => None,
        };
        punch.abort();
        let Some(Ok(c)) = c else { 
            let kind = |strict| if strict { "a new port for every connection" } else { "one port" };
            bail!("The server was found, but no direct connection got through. This device's router uses {}, and the server's uses {}.", kind(here.strict), kind(strict_server))
        };
        // The server ends the connection of anyone who cannot show the secret of a device it knows.
        let (mut tx, mut rx) = c.open_bi().await?;
        tx.write_all(&door.0).await?;
        tx.finish()?;
        let ok = tokio::time::timeout(Duration::from_secs(10), rx.read_to_end(1)).await??;
        ensure!(ok == b"y", "The server does not know this device any more. Sign in again.");
        steps.connected = start.elapsed();
        Ok((c, steps))
    }
}

#[cfg(test)]
mod tests {
    use super::agreed;

    #[test]
    fn one_liar_changes_nothing() {
        let a = |s: &str| s.parse().unwrap();
        let me = a("192.0.2.1:5000");
        assert_eq!(agreed(&[a("198.51.100.9:1"), me, a("192.0.2.1:7"), me]), (Some(me), false));
        assert_eq!(agreed(&[me]), (Some(me), false));
        assert_eq!(agreed(&[]), (None, false));
        let (at, strict) = agreed(&[me, a("192.0.2.1:5001"), a("192.0.2.1:5002"), a("198.51.100.9:1")]);
        assert!(strict && *at.unwrap().ip() == *me.ip());
    }
}
