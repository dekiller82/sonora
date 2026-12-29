//! Reaches a server by its code instead of its address, so no port forwarding is needed.
//!
//! The app talks plain HTTP to a port on this device. Each connection to that port becomes one
//! stream inside an encrypted iroh connection to the server.

use anyhow::{Context, Result};
use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, OnceCell};

const ALPN: &[u8] = b"sonora/http/1";

async fn endpoint() -> Result<Endpoint> {
    static ENDPOINT: OnceCell<Endpoint> = OnceCell::const_new();
    Ok(ENDPOINT.get_or_try_init(|| async { Endpoint::builder(presets::N0).bind().await }).await?.clone())
}

struct Peer {
    addr: EndpointAddr,
    conn: Mutex<Option<Connection>>,
}

impl Peer {
    async fn connection(&self) -> Result<Connection> {
        let mut slot = self.conn.lock().await;
        if let Some(c) = slot.as_ref().filter(|c| c.close_reason().is_none()) {
            return Ok(c.clone());
        }
        let ep = endpoint().await?;
        let c = tokio::time::timeout(Duration::from_secs(20), ep.connect(self.addr.clone(), ALPN))
            .await
            .context("the server did not answer")??;
        *slot = Some(c.clone());
        Ok(c)
    }
}

/// Opens a local port that leads to the server with this code. Returns its base address.
pub async fn open(code: &str) -> Result<String> {
    let id: EndpointId = code.trim().trim_start_matches("sonora:").parse().context("this server code is not valid")?;
    open_addr(id.into()).await
}

pub async fn open_addr(addr: EndpointAddr) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let peer = Arc::new(Peer { addr, conn: Mutex::new(None) });
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            let peer = peer.clone();
            tokio::spawn(async move {
                let conn = match peer.connection().await {
                    Ok(c) => c,
                    Err(e) => return tracing::warn!("cannot reach the server: {e:#}"),
                };
                if let Ok((send, recv)) = conn.open_bi().await {
                    let mut far = tokio::io::join(recv, send);
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut far).await;
                }
            });
        }
    });
    Ok(base)
}
