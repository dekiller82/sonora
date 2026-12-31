//! Prototype programs for tools/try/nat.sh: `dht <ip> <count>`, `server <file> <bootstrap>`, `phone <file> <bootstrap>`.
use sonora_away::{Door, Guests, Peer};
use sonora_trust::{Identity, Pin};
use std::time::Instant;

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
                let [x, y, z, w] = net.octets();
                let mut b = mainline::Dht::builder();
                b.server_mode().port(6881).bind_address([x, y, z, w + i].into());
                if i == 0 { b.no_bootstrap() } else { b.bootstrap(&[format!("{net}:6881")]) };
                nodes.push(b.build()?);
            }
            println!("{net}:6881");
            std::future::pending::<()>().await;
        }
        "server" => {
            let id = Identity::new()?;
            let door = Door(rand::random());
            std::fs::write(&a[1], [door.0, id.pin().0].concat())?;
            let p = Peer::new(Some(&id), &[a[2].clone()])?;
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
            let knock = Door(rand::random());
            p.serve(|| Guests { doors: vec![door], knock }, |ok| println!("{:.1}s told={ok}", start.elapsed().as_secs_f32())).await;
        }
        _ => {
            let b = std::fs::read(&a[1])?;
            let (door, pin) = (Door(b[..32].try_into()?), Pin(b[32..].try_into()?));
            let p = Peer::new(None, &[a[2].clone()])?;
            let start = Instant::now();
            match p.connect(&door, pin, |s| println!("{s}")).await {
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
