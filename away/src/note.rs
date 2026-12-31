//! Short encrypted notes in the public network: a list of addresses under a key.

use crate::crypto::Place;
use crate::socket::Socket;
use anyhow::{Result, ensure};
use mainline::{MutableItem, async_dht::AsyncDht};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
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
}

pub fn read(place: &Place, value: &[u8]) -> Option<Spot> {
    let mut s: Spot = serde_json::from_slice(&place.open(value)?).ok()?;
    // A device that is let in must not be able to aim this one at just anything.
    s.at.retain(|a| a.port() != 0 && (cfg!(debug_assertions) || !a.ip().to_canonical().is_loopback()) && !a.ip().is_multicast() && !a.ip().is_unspecified() && a.ip() != Ipv4Addr::BROADCAST);
    s.at.truncate(12);
    Some(s)
}

pub async fn leave(dht: &AsyncDht, place: &Place, here: &Spot, after: i64) -> Result<()> {
    let value = place.seal(&serde_json::to_vec(here)?);
    ensure!(value.len() <= 1000, "too many addresses");
    // The clocks of two devices can differ, and the network only takes a higher number. Any node can claim to have
    // seen a number, so it must not lead far into the future.
    let now = now_ms();
    let item = MutableItem::new(place.sign.clone(), &value, now.max(after.min(now + 24 * 3_600_000) + 1), None);
    dht.put_mutable(item, None).await?;
    Ok(())
}

pub async fn find(dht: &AsyncDht, place: &Place) -> Option<(i64, Spot)> {
    let item = dht.get_mutable_most_recent(&place.key(), None).await?;
    Some((item.seq(), read(place, item.value())?))
}

#[derive(Default, Debug)]
pub struct Asked {
    /// This device's outside address, as each node saw it.
    pub seen: Vec<SocketAddrV4>,
    /// The highest number that a node claims to have for the note.
    pub last: i64,
    /// What the nodes hold. Nothing is known about it until it can be decrypted.
    pub notes: Vec<Vec<u8>>,
}

/// Asks a few nodes for a note with small direct packets, and learns at which address they see this device.
pub async fn ask(socket: &Socket, nodes: &[SocketAddrV4], place: &Place, wait: Duration) -> Asked {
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
    let end = tokio::time::Instant::now() + wait;
    while left > 0 {
        let Ok(Ok((from, b))) = tokio::time::timeout_at(end, answers.recv()).await else { break };
        if !nodes.iter().any(|n| SocketAddr::from(*n) == from) || field(&b, &[b"t"]) != Some(&tag) {
            continue;
        }
        left -= 1;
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
