//! Prototype programs for tools/try/nat.sh: `dht <ip> <count>`, `server <file> <bootstrap>`, `phone <file> <bootstrap> [what it remembers]`.
use sonora_away::{Door, Guests, Host, Last, Peer, Spot};
use std::collections::HashMap;
use sonora_trust::{Identity, Pin};
use std::time::Instant;

/// The first KNOW devices always remember where the server is.
struct Home {
    start: Instant,
    guests: Guests,
    ready: bool,
    file: String,
    asked: bool,
}

impl Host for Home {
    fn guests(&mut self) -> Guests {
        // Devices that remember the server were never without its address, so no note of theirs is left behind.
        let doors = if std::env::var_os("KNOW").is_some() && self.guests.know.is_empty() && !self.asked { vec![] } else { self.guests.doors.clone() };
        Guests { doors, ..self.guests.clone() }
    }
    fn status(&mut self, ready: bool, here: Option<&Spot>) {
        if self.ready != ready {
            println!("{:.1}s told={ready}", self.start.elapsed().as_secs_f32());
        }
        self.ready = ready;
        if let Some(h) = here && let Some(who) = std::env::var("KNOW").ok().and_then(|k| k.parse::<usize>().ok()) {
            let id = h.id();
            if self.guests.know.values().next() != Some(&id) {
                std::fs::write(format!("{}.spot", self.file), serde_json::to_vec(h).expect("json")).expect("write");
                self.guests.know = self.guests.doors.iter().take(who).map(|d| (*d, id.clone())).collect();
            }
        }
    }
    fn keep(&mut self, last: Last) {
        std::fs::write(format!("{}.last", self.file), serde_json::to_vec(&last).expect("json")).expect("write");
    }
    fn forgot(&mut self, door: Door) {
        println!("a device remembers something else");
        self.guests.know.remove(&door);
        self.asked = true;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use tracing_subscriber::prelude::*;
    let only = tracing_subscriber::filter::Targets::new().with_target("sonora_away", tracing::Level::DEBUG);
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_ansi(false)).with(only).init();
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a[0].as_str() {
        "dht" => {
            let net: std::net::Ipv4Addr = a[1].parse()?;
            let mut nodes: Vec<mainline::Dht> = vec![];
            for i in 0..a[2].parse()? {
                let mut b = mainline::Dht::builder();
                b.server_mode().port(6881).bind_address((u32::from(net) + i).into());
                if i == 0 { b.no_bootstrap() } else { b.bootstrap(&[format!("{net}:6881")]) };
                nodes.push(b.build()?);
            }
            println!("{net}:6881");
            std::future::pending::<()>().await;
        }
        "server" => {
            // A second start uses the same keys.
            let id = Identity::load(format!("{}.key", a[1]).as_ref())?;
            let secrets = std::fs::read(&a[1]).ok().unwrap_or_else(|| [rand::random::<[u8; 32]>(), id.pin().0, rand::random()].concat());
            std::fs::write(&a[1], &secrets)?;
            let (door, knock) = (Door(secrets[..32].try_into()?), Door(secrets[64..].try_into()?));
            let p = Peer::new(Some(&id), &[a[2].clone()], std::fs::read(format!("{}.last", a[1])).ok().map(|b| serde_json::from_slice(&b)).transpose()?)?;
            let ep = p.endpoint.clone();
            tokio::spawn(async move {
                while let Some(c) = ep.accept().await {
                    tokio::spawn(async move {
                        let c = c.await?;
                        Peer::greet(&c, |d| (d == door).then_some(())).await?;
                        while let Ok((mut tx, mut rx)) = c.accept_bi().await {
                            let n: u64 = String::from_utf8(rx.read_to_end(64).await?)?.parse()?;
                            tx.write_all(&vec![7; n as usize]).await?;
                            tx.finish()?;
                        }
                        anyhow::Ok(())
                    });
                }
            });
            let start = Instant::now();
            // More devices, which never come.
            let doors: Vec<Door> = std::iter::once(door).chain((1..std::env::var("DOORS").ok().and_then(|d| d.parse().ok()).unwrap_or(1)).map(|_| Door(rand::random()))).collect();
            p.serve(&mut Home { start, guests: Guests { doors, knock, know: HashMap::new() }, ready: false, file: a[1].clone(), asked: false }).await;
        }
        _ => {
            let b = std::fs::read(&a[1])?;
            let (door, pin) = (Door(b[..32].try_into()?), Pin(b[32..64].try_into()?));
            let p = Peer::new(None, &[a[2].clone()], None)?;
            let start = Instant::now();
            match p.connect(&door, pin, a.get(3).map(|f| anyhow::Ok(serde_json::from_slice(&std::fs::read(f)?)?)).transpose()?, |s| println!("{s}")).await {
                Ok((c, s)) => {
                    println!("CONNECTED {:.1}s to {} rtt {:?} {s:?}", start.elapsed().as_secs_f32(), c.remote_address(), c.rtt());
                    let t = Instant::now();
                    let (mut tx, mut rx) = c.open_bi().await?;
                    tx.write_all(b"20000000").await?;
                    tx.finish()?;
                    let got = rx.read_to_end(30_000_000).await?;
                    println!("20 MB check={} in {:.1}s", got.len() == 20_000_000 && got.iter().all(|b| *b == 7), t.elapsed().as_secs_f32());
                }
                Err(e) => println!("FAILED {:.1}s {e:#}", start.elapsed().as_secs_f32()),
            }
        }
    }
    Ok(())
}
