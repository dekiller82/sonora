//! Short encrypted notes in the public network: a list of addresses under a key.

use crate::crypto::{Place, sha};
use crate::public;
use crate::socket::Socket;
use anyhow::{Result, ensure};
use mainline::{MutableItem, async_dht::AsyncDht};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use tokio::sync::broadcast::error::RecvError;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Where a device is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spot {
    pub at: Vec<SocketAddr>,
    /// Its router uses a new outside port for every destination, so the port in `at` is of no use to others.
    pub strict: bool,
    /// Where apps leave their own notes, in the server's. It changes when a device is removed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub knock: String,
    /// In an app's note, the [`Spot::id`] of what it remembered about the server.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub used: String,
    /// In the server's, the nodes that it asks for notes from apps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<SocketAddrV4>,
}

impl Spot {
    /// The same for as long as an app that remembers this can still find the server with it.
    pub fn id(&self) -> String {
        // Home and IPv6 addresses change often, and do not matter while the usual way in stays the same.
        let usual = self.at.iter().find(|a| public(**a)).filter(|_| !self.strict);
        let way_in = usual.map_or_else(|| format!("{:?}", self.at), |a| a.to_string());
        sha(&[b"sonora spot", self.knock.as_bytes(), way_in.as_bytes()]).iter().take(8).map(|b| format!("{b:02x}")).collect()
    }
}

pub fn read(place: &Place, value: &[u8]) -> Option<Spot> {
    let mut s: Spot = serde_json::from_slice(&place.open(value)?).ok()?;
    // A device that is let in must not be able to aim this one at just anything.
    s.at.retain(|a| a.port() != 0 && (cfg!(debug_assertions) || !a.ip().to_canonical().is_loopback()) && !a.ip().is_multicast() && !a.ip().is_unspecified() && a.ip() != Ipv4Addr::BROADCAST);
    s.at.truncate(12);
    s.nodes.retain(|a| usable(*a));
    s.nodes.truncate(ASK);
    Some(s)
}

fn sealed(place: &Place, here: &Spot, after: i64) -> Result<MutableItem> {
    let mut value = place.seal(&serde_json::to_vec(here)?);
    if value.len() > 1000 {
        value = place.seal(&serde_json::to_vec(&Spot { nodes: vec![], ..here.clone() })?);
    }
    ensure!(value.len() <= 1000, "too many addresses");
    // The clocks of two devices can differ, and the network only takes a higher number. Any node can claim to have
    // seen a number, so it must not lead far into the future.
    let now = now_ms();
    Ok(MutableItem::new(place.sign.clone(), &value, now.max(after.min(now + 24 * 3_600_000) + 1), None))
}

pub async fn leave(dht: &AsyncDht, place: &Place, here: &Spot, after: i64) -> Result<()> {
    dht.put_mutable(sealed(place, here, after)?, None).await?;
    Ok(())
}

pub async fn find(dht: &AsyncDht, place: &Place) -> Option<(i64, Spot)> {
    let item = dht.get_mutable_most_recent(&place.key(), None).await?;
    Some((item.seq(), read(place, item.value())?))
}

#[derive(Default)]
pub struct Asked {
    /// This device's outside address, as each node saw it.
    pub seen: Vec<SocketAddrV4>,
    /// The highest number that a node claims to have for the note.
    pub last: i64,
    /// What the nodes hold. Nothing is known about it until it can be decrypted.
    pub notes: Vec<Vec<u8>>,
    /// The nodes that answered.
    pub from: Vec<Node>,
    /// Nodes that these know near the note.
    pub near: Vec<(NodeId, SocketAddrV4)>,
}

pub type NodeId = [u8; 20];

/// A node that answered. The token lets this device leave a note with it for a few minutes.
pub struct Node {
    id: NodeId,
    pub at: SocketAddrV4,
    token: Vec<u8>,
}

/// How many nodes the server asks for notes from apps. Apps leave them with the 20 closest.
pub const ASK: usize = 16;

/// The nodes closest to a note, found by asking `start` and then only nodes that are closer. The same start leads to the
/// same nodes, so repeating this shows this device's address to hardly anyone new, unlike joining the network again.
/// `late` is how long to wait for slow nodes when half of them answered.
pub async fn walk(socket: &Socket, start: &[SocketAddrV4], place: &Place, late: Duration) -> Vec<Node> {
    let target: NodeId = *place.target().as_bytes();
    let far = |id: &NodeId| -> NodeId { std::array::from_fn(|i| id[i] ^ target[i]) };
    let (mut found, mut asked, mut next) = (Vec::<Node>::new(), HashSet::new(), start.to_vec());
    for _ in 0..12 {
        asked.extend(next.iter().copied());
        let r = ask(socket, &next, place, Duration::from_millis(1500), late).await;
        found.extend(r.from);
        found.sort_by_key(|n| far(&n.id));
        found.truncate(ASK);
        let last = found.get(ASK - 1).map(|n| far(&n.id));
        let mut near = r.near;
        near.retain(|(id, a)| !asked.contains(a) && last.is_none_or(|l| far(id) < l) && usable(*a));
        near.sort_by_key(|n| far(&n.0));
        near.dedup_by_key(|n| n.1);
        next = near.into_iter().map(|n| n.1).take(ASK).collect();
        if next.is_empty() {
            break;
        }
    }
    found
}

/// Leaves a note like [`leave`], but starts from known nodes and does not join the network. Fails when few take it,
/// and otherwise returns who did: a good start for the next time.
pub async fn leave_from(socket: &Socket, start: &[SocketAddrV4], place: &Place, here: &Spot) -> Result<Vec<SocketAddrV4>> {
    let item = sealed(place, here, 0)?;
    let took = put(socket, &walk(socket, start, place, Duration::from_millis(400)).await, &item).await;
    ensure!(took.len() >= ASK / 2, "only {} nodes took the note", took.len());
    Ok(took)
}

/// Gives a note to nodes that answered a moment ago, and returns which of them took it.
async fn put(socket: &Socket, nodes: &[Node], item: &MutableItem) -> Vec<SocketAddrV4> {
    let (id, tag): ([u8; 20], [u8; 4]) = (rand::random(), rand::random());
    let mut answers = socket.answers();
    for n in nodes.iter().filter(|n| !n.token.is_empty()) {
        let text = |q: &mut Vec<u8>, key: &str, v: &[u8]| {
            q.extend(format!("{}:{key}{}:", key.len(), v.len()).bytes());
            q.extend(v);
        };
        let mut q = b"d1:ad".to_vec();
        text(&mut q, "id", &id);
        text(&mut q, "k", item.key());
        q.extend(format!("3:seqi{}e", item.seq()).bytes());
        text(&mut q, "sig", item.signature());
        text(&mut q, "target", item.target().as_bytes()); // not in the standard, but some nodes want it
        text(&mut q, "token", &n.token);
        text(&mut q, "v", item.value());
        q.extend(b"e1:q3:put1:t4:");
        q.extend(tag);
        q.extend(b"1:y1:qe");
        socket.send(&q, n.at.into());
    }
    let (mut took, end) = (HashSet::new(), tokio::time::Instant::now() + Duration::from_millis(1500));
    while took.len() < nodes.len() {
        match tokio::time::timeout_at(end, answers.recv()).await {
            Ok(Ok((from, b))) => {
                if nodes.iter().any(|n| SocketAddr::from(n.at) == from) && field(&b, &[b"t"]) == Some(&tag) && field(&b, &[b"y"]) == Some(b"r") {
                    took.insert(from);
                }
            }
            Ok(Err(RecvError::Lagged(_))) => {}
            _ => break,
        }
    }
    nodes.iter().map(|n| n.at).filter(|a| took.contains(&SocketAddr::from(*a))).collect()
}

/// Leaves an app's note with the nodes that the server asks. `from` are their answers of a moment ago.
pub async fn leave_with(socket: &Socket, from: &Asked, place: &Place, here: &Spot) -> Result<usize> {
    Ok(put(socket, &from.from, &sealed(place, here, from.last)?).await.len())
}

fn usable(n: SocketAddrV4) -> bool {
    let a = n.ip();
    n.port() != 0 && (cfg!(debug_assertions) || !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_multicast() || a.is_unspecified() || a.is_broadcast()))
}

/// Asks a few nodes for a note with small direct packets, and learns at which address they see this device.
/// `late` is how long to wait for the others when half of them answered.
pub async fn ask(socket: &Socket, nodes: &[SocketAddrV4], place: &Place, wait: Duration, late: Duration) -> Asked {
    let mut out = Asked::default();
    let mut answers = socket.answers();
    let id: [u8; 20] = rand::random();
    let tag: [u8; 4] = rand::random();
    let mut q = b"d1:ad2:id20:".to_vec();
    q.extend(id);
    q.extend(b"6:target20:");
    q.extend(place.target().as_bytes());
    q.extend(b"e1:q3:get2:roi1e1:t4:");
    q.extend(tag);
    q.extend(b"1:y1:qe");
    nodes.iter().for_each(|n| socket.send(&q, (*n).into()));
    let mut left = nodes.len();
    let mut end = tokio::time::Instant::now() + wait;
    while left > 0 {
        let (from, b) = match tokio::time::timeout_at(end, answers.recv()).await {
            Ok(Ok(a)) => a,
            Ok(Err(RecvError::Lagged(_))) => continue,
            _ => break,
        };
        if !nodes.iter().any(|n| SocketAddr::from(*n) == from) || field(&b, &[b"t"]) != Some(&tag) {
            continue;
        }
        left -= 1;
        if left == nodes.len() / 2 {
            end = end.min(tokio::time::Instant::now() + late);
        }
        if let (Some(id), SocketAddr::V4(a)) = (field(&b, &[b"r", b"id"]).and_then(|i| i.try_into().ok()), from) {
            out.from.push(Node { id, at: a, token: field(&b, &[b"r", b"token"]).filter(|t| t.len() < 100).unwrap_or_default().to_vec() });
        }
        for n in field(&b, &[b"r", b"nodes"]).unwrap_or_default().as_chunks::<26>().0.iter().take(20) {
            let at = SocketAddrV4::new(Ipv4Addr::new(n[20], n[21], n[22], n[23]), u16::from_be_bytes([n[24], n[25]]));
            out.near.push((n[..20].try_into().expect("20 bytes"), at));
        }
        if let Some([a, b, c, d, p, q]) = field(&b, &[b"ip"]) {
            let me = SocketAddrV4::new(Ipv4Addr::new(*a, *b, *c, *d), u16::from_be_bytes([*p, *q]));
            out.seen.push(me);
        }
        if let Some(v) = field(&b, &[b"r", b"v"]).filter(|v| v.len() <= 1000) {
            out.last = out.last.max(field(&b, &[b"r", b"seq"]).and_then(|s| std::str::from_utf8(s).ok()?.parse().ok()).unwrap_or(0));
            if !out.notes.iter().any(|n| n == v) {
                out.notes.push(v.to_vec());
            }
        }
    }
    out
}

/// The length of the value at the start of `b`, and what it holds.
fn value(b: &[u8], depth: u8) -> Option<(usize, &[u8])> {
    match *b.first()? {
        b'i' => {
            let e = b.iter().position(|c| *c == b'e')?;
            Some((e + 1, &b[1..e]))
        }
        b'l' | b'd' if depth < 8 => {
            let mut at = 1;
            while *b.get(at)? != b'e' {
                at += value(&b[at..], depth + 1)?.0;
            }
            Some((at + 1, &b[..=at]))
        }
        b'0'..=b'9' => {
            let colon = b.iter().take(8).position(|c| *c == b':')?;
            let n: usize = std::str::from_utf8(&b[..colon]).ok()?.parse().ok()?;
            Some((colon + 1 + n, b.get(colon + 1..colon.checked_add(1 + n)?)?))
        }
        _ => None,
    }
}

/// Follows keys through nested dictionaries.
fn field<'a>(b: &'a [u8], path: &[&[u8]]) -> Option<&'a [u8]> {
    let Some((first, rest)) = path.split_first() else { return Some(b) };
    if b.first() != Some(&b'd') {
        return None;
    }
    let mut at = 1;
    while *b.get(at)? != b'e' {
        let (n, k) = value(&b[at..], 0)?;
        at += n;
        let (n, v) = value(&b[at..], 0)?;
        if k == *first {
            return field(v, rest);
        }
        at += n;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::field;

    #[test]
    fn reads_answers() {
        let b = b"d2:ip6:abcdef1:rd2:id3:xyz5:nodesl1:ae3:seqi42e1:v5:hello e1:t4:tttt1:y1:re";
        let b: Vec<u8> = b.iter().copied().filter(|c| *c != b' ').collect();
        assert_eq!(field(&b, &[b"ip"]), Some(&b"abcdef"[..]));
        assert_eq!(field(&b, &[b"r", b"v"]), Some(&b"hello"[..]));
        assert_eq!(field(&b, &[b"r", b"seq"]), Some(&b"42"[..]));
        assert_eq!(field(b"d1:", &[b"x"]), None);
        assert_eq!(field(b"d9999999:", &[b"x"]), None);
    }
}
