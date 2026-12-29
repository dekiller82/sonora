//! Access from outside the home network without port forwarding.
//! iroh connects two devices directly through their routers, and falls back to an encrypted relay.

use crate::{App, api, secret};
use iroh::endpoint::{Connection, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, SecretKey};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Each stream carries one plain HTTP/1.1 connection. The app has the same constant.
pub const ALPN: &[u8] = b"sonora/http/1";

#[derive(Default)]
pub struct Remote {
    router: Mutex<Option<Router>>,
    error: std::sync::Mutex<Option<String>>,
}

#[derive(Clone)]
struct Http(axum::Router);

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Http")
    }
}

impl ProtocolHandler for Http {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        while let Ok((send, recv)) = conn.accept_bi().await {
            let svc = hyper_util::service::TowerToHyperService::new(self.0.clone());
            tokio::spawn(async move {
                let io = hyper_util::rt::TokioIo::new(tokio::io::join(recv, send));
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, svc).with_upgrades().await;
            });
        }
        Ok(())
    }
}

pub async fn start(app: Arc<App>) {
    let mut slot = app.remote.router.lock().await;
    if slot.is_some() {
        return;
    }
    let result = async {
        let key = SecretKey::from_bytes(&secret(&app.dir, "remote.key")?);
        let ep = Endpoint::builder(presets::N0).secret_key(key).bind().await?;
        anyhow::Ok(Router::builder(ep).accept(ALPN, Http(api::router(app.clone()))).spawn())
    }
    .await;
    let mut error = app.remote.error.lock().unwrap();
    match result {
        Ok(r) => {
            tracing::info!("remote access is on");
            *slot = Some(r);
            *error = None;
        }
        Err(e) => {
            tracing::error!("remote access failed to start: {e:#}");
            *error = Some(format!("{e:#}"));
        }
    }
}

pub async fn stop(app: &App) {
    if let Some(r) = app.remote.router.lock().await.take() {
        let _ = r.shutdown().await;
    }
}

pub async fn status(app: &App) -> serde_json::Value {
    let slot = app.remote.router.lock().await;
    let ep = slot.as_ref().map(|r| r.endpoint());
    let relay = ep.map(|e| e.addr().relay_urls().next().is_some()).unwrap_or(false);
    serde_json::json!({
        "enabled": app.db.setting("remote").as_deref() == Some("1"),
        "running": ep.is_some(),
        "reachable": relay,
        "code": ep.map(|e| format!("sonora:{}", e.id())),
        "error": *app.remote.error.lock().unwrap(),
        "tailscale": tailscale_ip().map(|ip| format!("http://{ip}:{}", app.port)),
    })
}

/// Finds this computer's Tailscale address. Asking the system for a route sends no traffic.
fn tailscale_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("100.100.100.100:53").ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64 => Some(IpAddr::V4(ip)),
        _ => None,
    }
}
