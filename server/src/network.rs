//! Where this server is on the home network, and an answer for apps that look for it there.
//! Nothing here talks to the router or to anything outside.

use crate::{App, api};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

/// Apps ask here, whatever port the server itself uses.
const PORT: u16 = 4747;
const QUESTION: &[u8] = b"sonora?";

pub fn status(app: &App) -> serde_json::Value {
    json!({
        "home": home(app),
        "code": app.identity.pin().code(),
        "tailscale": tailscale(app),
    })
}

/// The address on the Tailscale network of this computer's owner.
pub fn tailscale(app: &App) -> Option<String> {
    tailscale_ip().map(|ip| if app.port == 4747 { ip.to_string() } else { format!("{ip}:{}", app.port) })
}

/// The address that apps on the same network use.
pub fn home(app: &App) -> Option<String> {
    home_ip().map(|ip| if app.port == 4747 { ip.to_string() } else { format!("{ip}:{}", app.port) })
}

/// Answers apps on the same network that look for a server.
pub async fn answer(app: Arc<App>) {
    let socket = match tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).await {
        Ok(s) => s,
        Err(e) => return tracing::warn!("apps cannot find this server by themselves: {e}"),
    };
    let mut buf = [0; 64];
    loop {
        // Windows reports here when an app that asked is already gone.
        let Ok((n, from)) = socket.recv_from(&mut buf).await else {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        };
        if &buf[..n] == QUESTION && api::on_home_network(from.ip()) {
            let me = json!({"id": app.db.setting("server_id"), "name": api::server_name(&app), "port": app.port});
            let _ = socket.send_to(me.to_string().as_bytes(), from).await;
        }
    }
}

/// This computer's own address on the way to another one. Asking the system for a route sends no traffic.
fn own_ip(to: &str) -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect((to, 53)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        _ => None,
    }
}

fn home_ip() -> Option<Ipv4Addr> {
    own_ip("192.0.2.1").filter(|ip| ip.is_private())
}

fn tailscale_ip() -> Option<Ipv4Addr> {
    own_ip("100.100.100.100").filter(|ip| ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
}
