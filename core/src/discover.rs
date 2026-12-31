//! Finds servers on the home network, by asking everyone on it.

use anyhow::Result;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{Instant, timeout_at};

const PORT: u16 = 4747;

#[derive(Clone, Debug)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub address: String,
}

#[derive(Deserialize)]
struct Answer {
    id: String,
    name: String,
    port: u16,
}

/// Takes two seconds, because a phone's Wi-Fi often loses the first question.
pub async fn servers() -> Result<Vec<Found>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    let mut to = HashSet::from([Ipv4Addr::BROADCAST, Ipv4Addr::LOCALHOST]);
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v) = i.addr {
            to.extend(v.broadcast);
        }
    }
    let mut found: HashMap<String, Found> = HashMap::new();
    let mut buf = [0; 1024];
    for _ in 0..4 {
        for ip in &to {
            let _ = socket.send_to(b"sonora?", (*ip, PORT)).await;
        }
        let end = Instant::now() + Duration::from_millis(500);
        while let Ok(r) = timeout_at(end, socket.recv_from(&mut buf)).await {
            let Ok((n, SocketAddr::V4(from))) = r else {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            };
            let Ok(a) = serde_json::from_slice::<Answer>(&buf[..n]) else { continue };
            let address = SocketAddr::new(IpAddr::V4(*from.ip()), a.port).to_string();
            let known = found.get(&a.id).is_some_and(|f| !f.address.starts_with("127."));
            if !known {
                found.insert(a.id.clone(), Found { id: a.id, name: a.name.chars().take(100).collect(), address });
            }
        }
    }
    let mut all: Vec<_> = found.into_values().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}
