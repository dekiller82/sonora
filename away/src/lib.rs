//! Reaches a server away from home without a server in the middle and without open ports.
//!
//! Both sides leave short encrypted notes in the public network that BitTorrent uses to find peers (the
//! "mainline DHT"). The server leaves a note for each device, which says where the server is now. The app's note
//! says where the app is, and the server looks for it every few seconds. Then both send to each other at once, so that each router takes what arrives
//! as an answer, and a QUIC connection runs straight between them. The app checks the server's certificate.
//!
//! Every computer in that network that the server talks to sees its address, so it talks to few. An app remembers where
//! the server is and says so, and the server leaves notes only for devices that do not know its present address. Without
//! notes to leave, it only asks the same few computers for notes from apps.

mod crypto;
mod note;
mod pace;
mod socket;

pub use crypto::Door;
use anyhow::{Context, Result, anyhow, bail, ensure};
use mainline::{Dht, async_dht::AsyncDht};
pub use note::Spot;
pub use quinn;
use quinn::{Connection, Endpoint, EndpointConfig};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use socket::Socket;
use sonora_trust::{Identity, Pin};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OnceCell, mpsc};
use tokio::task::JoinSet;

/// How often the server looks for notes from apps. Always with the same nodes, so a pause would hide it from nobody.
const POLL: Duration = Duration::from_secs(2);
/// The network forgets notes after about two hours.
const REPEAT: Duration = Duration::from_secs(30 * 60);
/// How often to look for nodes that came closer to the notes from apps, and how soon when some stopped answering. An app
/// leaves its note with 20 nodes, and one that both know is enough.
const FOLLOW: Duration = Duration::from_secs(2 * 60 * 60);
const REPLACE: Duration = Duration::from_secs(2 * 60);
/// So many of the nodes have to answer.
const ENOUGH: usize = 8;
/// How often to search for those nodes all over again, in case the known ones lost touch with the rest.
const SEARCH: Duration = Duration::from_secs(6 * 60 * 60);
/// How long an app tries what it remembers before it joins the public network and looks for a note as well.
const REMEMBERED: Duration = Duration::from_secs(3);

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

/// What a server keeps, so that apps find it at the same place after it starts again.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Last {
    port: u16,
    here: Spot,
}

pub struct Peer {
    pub endpoint: Endpoint,
    last: Option<Last>,
    socket: Arc<Socket>,
    bootstrap: Vec<String>,
}

/// Who may find the server.
#[derive(Clone)]
pub struct Guests {
    pub doors: Vec<Door>,
    /// Shared by all of them, and replaced when one of them has to go.
    pub knock: Door,
    /// The [`Spot::id`] that a device said it remembers. It needs no note while that is right.
    pub know: HashMap<Door, String>,
}

/// The server's side of [`Peer::serve`].
pub trait Host: Send {
    /// Who may find the server at this moment.
    fn guests(&mut self) -> Guests;
    /// Whether everyone can find the server, and where it is, for the apps to remember.
    fn status(&mut self, ready: bool, here: Option<&Spot>);
    /// What to give to [`Peer::new`] the next time.
    fn keep(&mut self, last: Last);
    /// A device came with something else than it said it remembers.
    fn forgot(&mut self, door: Door);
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
    let own = server.map_or_else(EndpointConfig::default, crypto::same_after_restart);
    Ok(Endpoint::new_with_abstract_socket(own, config, socket.clone(), Arc::new(quinn::TokioRuntime))?)
}

/// Joins the public network until dropped. `start` holds nodes to begin with, or is empty for the well-known ones.
async fn join(start: Vec<String>) -> Result<AsyncDht> {
    let start = if start.is_empty() { ["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "dht.libtorrent.org:25401"].map(str::to_owned).to_vec() } else { start };
    // This looks up names, which can take a while.
    let dht = tokio::task::spawn_blocking(move || Dht::builder().bootstrap(&start).build()).await??.as_async();
    if !matches!(tokio::time::timeout(Duration::from_secs(20), dht.bootstrapped()).await, Ok(true)) {
        bail!("BitTorrent's network does not answer. The network that this device uses may block it.");
    }
    Ok(dht)
}

/// Nodes that answer notes about `target`, closest first.
async fn closest(dht: &AsyncDht, target: mainline::Id) -> Vec<SocketAddrV4> {
    dht.get_closest_nodes(target).await.iter().map(|n| n.address()).take(note::ASK).collect()
}

/// What a device was told, when, and which nodes keep the note.
struct Told {
    here: Spot,
    at: Instant,
    nodes: Vec<SocketAddrV4>,
}

/// Tells each of these devices where the server is, starting from nodes that may know who keeps its note. Returns who was told.
async fn tell(socket: Arc<Socket>, bootstrap: Vec<String>, doors: Vec<(Door, Vec<SocketAddrV4>)>, here: Spot, asks: Vec<SocketAddrV4>) -> Vec<(Door, Told)> {
    let told = |nodes| Told { here: here.clone(), at: Instant::now(), nodes };
    let note = Spot { nodes: asks, ..here.clone() };
    let left = futures_util::stream::iter(doors).map(|(d, nodes)| {
        let (note, socket) = (&note, &socket);
        async move { (d, note::leave_from(socket, &nodes, &d.home(), note).await) }
    });
    let (mut done, mut failed) = (vec![], vec![]);
    for (d, r) in left.buffer_unordered(4).collect::<Vec<_>>().await {
        match r {
            Ok(nodes) => done.push((d, told(nodes))),
            Err(e) => {
                tracing::debug!("cannot leave the server's address the quiet way: {e:#}");
                failed.push(d);
            }
        }
    }
    if !failed.is_empty() {
        let r = async {
            let dht = join(bootstrap).await?;
            for d in failed {
                note::leave(&dht, &d.home(), &note, 0).await?;
                done.push((d, told(vec![])));
            }
            anyhow::Ok(())
        };
        if let Err(e) = r.await {
            tracing::warn!("cannot leave the server's address: {e:#}");
        }
    }
    done
}

impl Peer {
    /// `bootstrap` holds nodes of the network to start from, or is empty for the well-known ones.
    /// `last` is what the server kept from [`Host::status`].
    pub fn new(server: Option<&Identity>, bootstrap: &[String], last: Option<Last>) -> Result<Self> {
        let socket = Socket::bind(last.as_ref().map_or(0, |l| l.port))?;
        let endpoint = quic(server, &socket)?;
        Ok(Self { endpoint, last, socket, bootstrap: bootstrap.to_vec() })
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
        Spot { at: out, strict, ..Default::default() }
    }

    /// Lets apps find this server. Runs until dropped. Connections arrive at `endpoint`.
    pub async fn serve(&self, host: &mut impl Host) {
        // Where apps leave their notes, when that was last looked at, and when it was searched for from the start.
        let (mut nodes, mut followed, mut searched) = (Vec::<SocketAddrV4>::new(), Instant::now(), None::<Instant>);
        // Both run beside the questions, so that an app that asks meanwhile does not have to wait.
        let (mut search, mut telling) = (JoinSet::new(), JoinSet::new());
        // How often in a row nobody answered, and too few did.
        let (mut silent, mut few) = (0, 0);
        let mut told: HashMap<Door, Told> = HashMap::new();
        // Notes from apps that were answered. Every note is different, even with the same content.
        let mut answered = VecDeque::new();
        let mut place = None;
        let mut strict = None;
        let mut old = None::<Spot>;
        let mut kept = self.last.clone();
        loop {
            let g = host.guests();
            let knock = g.knock.knock(&g.knock);
            if let Some(l) = kept.as_ref().filter(|l| place.is_none() && l.here.knock == hex::encode(g.knock.0) && !l.here.nodes.is_empty()) {
                // The nodes from before the restart, so that nobody new sees this server.
                (nodes, searched, place) = (l.here.nodes.clone(), Some(Instant::now()), Some(g.knock));
            }
            if place.replace(g.knock) != Some(g.knock) {
                nodes.clear();
                search.abort_all();
                search = JoinSet::new();
                searched = None;
            }
            // When these nodes are silent, this device is offline, or they are gone.
            if search.is_empty() && (nodes.is_empty() || silent >= if old.is_none() { 1 } else { 3 } || searched.is_none_or(|t| t.elapsed() > SEARCH)) {
                let (start, target) = (self.bootstrap.clone(), knock.target());
                searched = Some(Instant::now());
                search.spawn(async move { anyhow::Ok(closest(&join(start).await?, target).await) });
            }
            let found = if nodes.is_empty() { search.join_next().await } else { search.try_join_next() };
            if let Some(Ok(r)) = found {
                match r {
                    Ok(n) if !n.is_empty() => (nodes, followed) = (n, Instant::now()),
                    r => tracing::debug!("found no nodes: {:?}", r.err()),
                }
            }
            if silent == 0 && (followed.elapsed() > FOLLOW || few >= 5 && followed.elapsed() > REPLACE) {
                followed = Instant::now();
                match note::walk(&self.socket, &nodes, &knock, Duration::from_millis(1500)).await {
                    n if n.len() < note::ASK / 2 => searched = None,
                    n => nodes = n.iter().map(|n| n.at).collect(),
                }
            }
            let r = note::ask(&self.socket, &nodes, &knock, Duration::from_millis(1200), Duration::from_millis(300)).await;
            if r.seen.is_empty() {
                silent += 1;
                // A moment without answers is common.
                if silent >= 3 || nodes.is_empty() {
                    host.status(false, old.clone().map(|o| Spot { nodes: nodes.clone(), ..o }).as_ref());
                }
                tokio::time::sleep(POLL).await;
                continue;
            }
            silent = 0;
            few = if r.from.len() < ENOUGH.min(nodes.len()) { few + 1 } else { 0 };
            let mut here = Spot { knock: hex::encode(g.knock.0), ..self.spot(&r.seen) };
            // The port of a strict router is a different one each time and of no use, so it is no reason for new notes.
            if here.strict && let Some(old) = &old && old.strict && old.at.first().map(|a| a.ip()) == here.at.first().map(|a| a.ip()) {
                here.at[0] = old.at[0];
            }
            old = Some(here.clone());
            if strict.replace(here.strict) != Some(here.strict) {
                tracing::info!("This router uses {} outside port for every destination", if here.strict { "a new" } else { "the same" });
            }
            let id = here.id();
            told.retain(|d, _| g.doors.contains(d));
            let unaware = || g.doors.iter().filter(|d| g.know.get(d) != Some(&id));
            let due: Vec<Door> = unaware().filter(|d| told.get(d).is_none_or(|t| t.here != here || t.at.elapsed() > REPEAT)).copied().collect();
            if !due.is_empty() && telling.is_empty() {
                let start = |d| told.get(d).map(|t| &t.nodes).filter(|n| n.len() >= note::ASK / 2).unwrap_or(&nodes).clone();
                telling.spawn(tell(self.socket.clone(), self.bootstrap.clone(), due.iter().map(|d| (*d, start(d))).collect(), here.clone(), nodes.clone()));
            }
            // On a quick network this takes less than a second.
            if let Ok(Some(Ok(done))) = tokio::time::timeout(Duration::from_millis(200), telling.join_next()).await {
                told.extend(done);
            }
            let full = Spot { nodes: nodes.clone(), ..here.clone() };
            host.status(unaware().all(|d| told.get(d).is_some_and(|t| t.here == here)), Some(&full));
            let last = Last { port: self.socket.port(), here: full };
            if kept.as_ref() != Some(&last) {
                host.keep(last.clone());
                kept = Some(last);
            }
            for n in r.notes {
                if answered.contains(&n) {
                    continue;
                }
                let app = g.doors.iter().find_map(|d| Some((*d, note::read(&g.knock.knock(d), &n)?)));
                answered.push_back(n);
                if answered.len() > 200 {
                    answered.pop_front();
                }
                let Some((door, app)) = app else { continue };
                if !app.used.is_empty() && app.used != id {
                    host.forgot(door);
                }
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

    /// Connects to the server with this door, however long it has been elsewhere. `known` is where the server said it
    /// is, when it could be reached. `step` hears what is going on.
    ///
    /// It dials that address at once, and leaves a note with the nodes that the server asks. Only when that fails it
    /// joins the public network, to look for a note from the server and to leave its own the long way.
    pub async fn connect(&self, door: &Door, pin: Pin, known: Option<Spot>, step: impl Fn(&str) + Sync) -> Result<(Connection, Steps)> {
        let start = Instant::now();
        // The public network is much slower than the one on this computer that tests use.
        if let Some(ms) = std::env::var("SONORA_DHT_DELAY").ok().filter(|_| cfg!(debug_assertions)).and_then(|d| d.parse().ok()) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        let (dht, home) = (&OnceCell::new(), &door.home());
        // The next note that says something new. Notes from before stay in the network for about two hours.
        let find = |tried: Vec<String>, pause| async move {
            loop {
                if let Ok(dht) = self.joined(dht).await && let Some((_, to)) = note::find(dht, home).await && !tried.contains(&to.id()) {
                    return to;
                }
                tokio::time::sleep(Duration::from_secs(pause)).await;
            }
        };
        let remembered = known.is_some();
        let first = match known {
            Some(k) => k,
            None => {
                step(JOINING);
                self.joined(dht).await?;
                step(LOOKING);
                tokio::time::timeout(FIND, find(vec![], 1)).await.ok().context("The server left no address in BitTorrent's network. Check that it runs, and that listening away from home is on.")?
            }
        };
        let (dial, mut to_dial) = mpsc::unbounded_channel();
        let config = crypto::client_config(pin)?;
        let steps = Mutex::new(Steps { found_server: start.elapsed(), ..Default::default() });
        let approach = |to, remembered| self.approach(dht, door, to, remembered, start, &dial, &steps, &step);
        let mut tried = vec![first.id()];
        let mut tries = FuturesUnordered::new();
        tries.push(approach(first, remembered));
        // Both end with this function.
        let (mut calls, mut dialled) = (JoinSet::new(), HashSet::new());
        // What is remembered may be out of date, and so may a note. Any of them may work, so an older try goes on.
        let c = loop {
            let more = async {
                tokio::time::sleep(REMEMBERED).await;
                find(tried.clone(), 3).await
            };
            tokio::select! {
                Some(Ok(c)) = calls.join_next() => break c,
                Some(new) = to_dial.recv() => for d in new {
                    if dialled.insert(d) {
                        calls.spawn(call(self.endpoint.clone(), self.socket.clone(), config.clone(), d));
                    }
                },
                Some(e) = tries.next() => if tries.is_empty() { return Err(e) },
                to = more, if tried.len() < 4 => {
                    tried.push(to.id());
                    tries.push(approach(to, false));
                }
            }
        };
        // The server ends the connection of anyone who cannot show the secret of a device it knows.
        let (mut tx, mut rx) = c.open_bi().await?;
        tx.write_all(&door.0).await?;
        tx.finish()?;
        let ok = tokio::time::timeout(Duration::from_secs(10), rx.read_to_end(1)).await??;
        ensure!(ok == b"y", "The server does not know this device any more. Sign in again.");
        let mut steps = steps.lock().unwrap().clone();
        steps.connected = start.elapsed();
        Ok((c, steps))
    }

    async fn joined<'a>(&self, dht: &'a OnceCell<AsyncDht>) -> Result<&'a AsyncDht> {
        dht.get_or_try_init(|| join(self.bootstrap.clone())).await
    }

    /// Asks the server to connect, and says what to dial. Returns why it did not work.
    #[allow(clippy::too_many_arguments)]
    async fn approach(&self, dht: &OnceCell<AsyncDht>, door: &Door, to: Spot, remembered: bool, start: Instant, dial: &mpsc::UnboundedSender<Vec<Dial>>, steps: &Mutex<Steps>, step: &(impl Fn(&str) + Sync)) -> anyhow::Error {
        let end = tokio::time::Instant::now() + OPEN;
        let _ = dial.send(to.at.iter().map(|a| Dial::Usual(*a)).collect());
        let Some(knock) = Door::parse(&to.knock).map(|k| k.knock(door)) else { return anyhow!("The server's note cannot be read.") };
        step(ASKING);
        let tenths = |t: u64| Duration::from_millis(t * 100);
        let mut nodes = to.nodes.clone();
        let mut r = note::Asked::default();
        if !nodes.is_empty() {
            r = note::ask(&self.socket, &nodes, &knock, tenths(15), tenths(2)).await;
        }
        if r.from.len() < 3 {
            let dht = match self.joined(dht).await {
                Ok(d) => d,
                Err(e) => return e,
            };
            nodes = closest(dht, knock.target()).await;
            for _ in 0..4 {
                r = note::ask(&self.socket, &nodes, &knock, tenths(15), tenths(4)).await;
                if !r.seen.is_empty() {
                    break;
                }
            }
        }
        if r.seen.is_empty() {
            return anyhow!("BitTorrent's network stopped answering. Try again.");
        }
        let here = Spot { used: to.id(), ..self.spot(&r.seen) };
        tracing::debug!("this device is at {here:?}, the server at {to:?}");
        {
            let mut s = steps.lock().unwrap();
            (s.from, s.to) = (here.at.clone(), to.at.clone());
        }
        // The usual way cannot work from behind a strict router, so give the server many ports to find.
        if here.strict && !to.strict && let Some(a) = to.at.iter().copied().find(|a| public(*a)) {
            let _ = dial.send(vec![Dial::Many(a)]);
        }
        let leave = async {
            let mut long = false;
            loop {
                match note::leave_with(&self.socket, &r, &knock, &here).await {
                    Ok(n) if n > 0 => {}
                    _ => long = true,
                }
                {
                    let mut s = steps.lock().unwrap();
                    if s.left_note.is_zero() {
                        s.left_note = start.elapsed();
                    }
                }
                step(OPENING);
                // The server may ask other nodes than it said, which a search finds.
                if long && let Ok(dht) = self.joined(dht).await && let Err(e) = note::leave(dht, &knock, &here, r.last + 1).await {
                    tracing::debug!("cannot leave a note: {e:#}");
                }
                tokio::time::sleep(Duration::from_secs(if long { 8 } else { 5 })).await;
                long = true;
                // Another app can overwrite the note, so leave it again when nothing happens.
                let last = r.last;
                r = note::ask(&self.socket, &nodes, &knock, tenths(15), tenths(4)).await;
                r.last = r.last.max(last) + 1;
            }
        };
        let _: Result<(), _> = tokio::time::timeout_at(end, leave).await;
        let kind = |strict| if strict { "a new port for every connection" } else { "one port" };
        let found = if remembered { "The server left no new address, and does not answer at the last one. Check that it runs, and that listening away from home is on. If it does," } else { "The server was found, but" };
        anyhow!("{found} no direct connection got through. This device's router uses {}, and the server's uses {}.", kind(here.strict), kind(to.strict))
    }
}

/// An address to try, for as long as it takes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Dial {
    Usual(SocketAddr),
    /// Opens many ports towards it, of which the server finds one.
    Many(SocketAddr),
}

async fn call(endpoint: Endpoint, socket: Arc<Socket>, config: quinn::ClientConfig, to: Dial) -> Connection {
    match to {
        Dial::Usual(a) => {
            let open = async {
                loop {
                    socket.punch(&[a], 40).await;
                }
            };
            // The server's router lets nothing in until the server has sent something, at a moment that is not known
            // here. One attempt repeats its packets less and less often, so start another one every second.
            let (mut tries, mut tick) = (FuturesUnordered::new(), tokio::time::interval(Duration::from_secs(1)));
            let answer = async {
                loop {
                    tokio::select! {
                        _ = tick.tick(), if tries.len() < 8 => {
                            tries.extend(endpoint.connect_with(config.clone(), socket.mapped(a), "sonora"));
                        }
                        Some(r) = tries.next() => {
                            tracing::debug!("{a}: {:?}", r.as_ref().map(|_: &Connection| ()));
                            match r {
                                Ok(c) => return c,
                                // Someone else answers at this address, for example another device with the same home address.
                                Err(quinn::ConnectionError::TransportError(_)) => std::future::pending().await,
                                Err(_) => {}
                            }
                        }
                    }
                }
            };
            tokio::select! {
                c = answer => c,
                () = open => unreachable!(),
            }
        }
        Dial::Many(a) => loop {
            let r = async {
                let ep = quic(None, &Socket::over(socket::open_many(a).await?)?)?;
                anyhow::Ok(ep.connect_with(config.clone(), a, "sonora")?.await?)
            };
            match r.await {
                Ok(c) => return c,
                Err(e) => tracing::debug!("many ports: {e:#}"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        },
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
