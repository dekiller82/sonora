//! Keys. Each device has a door: a secret that it got from the server when it signed in. The places of the notes
//! and their encryption are made from such secrets: without them, nobody can tell which notes belong to a server
//! or read them.

use anyhow::{Result, anyhow};
use mainline::{Id, MutableItem, SigningKey};
use quinn::{ClientConfig, EndpointConfig, ServerConfig, TransportConfig};
use ring::{aead, digest, rand::SecureRandom};
use sonora_trust::{Identity, Pin};
use std::sync::Arc;
use std::time::Duration;

const ALPN: &[u8] = b"sonora/1";

pub(crate) fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut c = digest::Context::new(&digest::SHA256);
    parts.iter().for_each(|p| c.update(p));
    c.finish().as_ref().try_into().expect("32 bytes")
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Door(pub [u8; 32]);

impl Door {
    pub fn parse(hex: &str) -> Option<Self> {
        Some(Self(hex::decode(hex).ok()?.try_into().ok()?))
    }
}

/// Where one kind of note is kept, and the keys to write and read it.
#[derive(Clone)]
pub struct Place {
    pub sign: SigningKey,
    secret: [u8; 32],
}

impl Door {
    fn place(&self, name: &[u8]) -> Place {
        Place { sign: SigningKey::from_bytes(&sha(&[b"sonora place", name, &self.0])), secret: sha(&[b"sonora secret", name, &self.0]) }
    }
    pub(crate) fn home(&self) -> Place {
        self.place(b"home")
    }
    /// Where all apps leave their notes. This door is the shared one, and `own` belongs to the app that writes. Only
    /// the server can read the note then, and not the other people on it.
    pub(crate) fn knock(&self, own: &Door) -> Place {
        Place { sign: self.place(b"knock").sign, secret: own.place(b"app").secret }
    }
}

impl Place {
    pub fn key(&self) -> [u8; 32] {
        self.sign.verifying_key().to_bytes()
    }
    pub fn target(&self) -> Id {
        MutableItem::target_from_key(&self.key(), None)
    }
    fn aead(&self) -> aead::LessSafeKey {
        aead::LessSafeKey::new(aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &self.secret).expect("32 bytes"))
    }
    pub fn seal(&self, text: &[u8]) -> Vec<u8> {
        let mut nonce = [0; 12];
        ring::rand::SystemRandom::new().fill(&mut nonce).expect("random numbers");
        let mut b = text.to_vec();
        self.aead().seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::empty(), &mut b).expect("seal");
        [nonce.to_vec(), b].concat()
    }
    pub fn open(&self, b: &[u8]) -> Option<Vec<u8>> {
        let (nonce, rest) = b.split_at_checked(12)?;
        let mut rest = rest.to_vec();
        let n = self.aead().open_in_place(aead::Nonce::try_assume_unique_for_key(nonce).ok()?, aead::Aad::empty(), &mut rest).ok()?.len();
        rest.truncate(n);
        Some(rest)
    }
}

fn quic<T, E: std::fmt::Display>(r: Result<T, E>) -> Result<T> {
    r.map_err(|e| anyhow!("{e}"))
}

fn transport() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    // The first packets often reach a router that is not ready for them yet, so repeat them quickly.
    t.initial_rtt(Duration::from_millis(100));
    // Routers forget a quiet connection after about half a minute.
    t.keep_alive_interval(Some(Duration::from_secs(10)));
    t.max_idle_timeout(Some(Duration::from_secs(25).try_into().expect("short")));
    t.congestion_controller_factory(Arc::new(crate::pace::Pace::default()));
    Arc::new(t)
}

pub(crate) fn server_config(me: &Identity) -> Result<ServerConfig> {
    let mut tls = me.server()?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut c = ServerConfig::with_crypto(Arc::new(quic(quinn::crypto::rustls::QuicServerConfig::try_from(tls))?));
    c.transport_config(transport());
    Ok(c)
}

/// A server that started again does not know its connections any more. This lets it say so, and then the app connects
/// again at once instead of waiting for answers.
pub(crate) fn same_after_restart(me: &Identity) -> EndpointConfig {
    let mut c = EndpointConfig::new(Arc::new(ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &me.secret("stateless reset"))));
    let ids = u64::from_be_bytes(me.secret("connection ids")[..8].try_into().expect("8 bytes"));
    c.cid_generator(move || Box::new(quinn_proto::HashedConnectionIdGenerator::from_key(ids)));
    c
}

pub(crate) fn client_config(pin: Pin) -> Result<ClientConfig> {
    let mut tls = sonora_trust::only(pin)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut c = ClientConfig::new(Arc::new(quic(quinn::crypto::rustls::QuicClientConfig::try_from(tls))?));
    c.transport_config(transport());
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::time::Instant;
    use tokio::net::UdpSocket;

    /// Passes packets on like a bad mobile connection: late, one after another, and not all of them.
    async fn bad_line(server: SocketAddr, delay: Duration, loss: f64, mbit: f64) -> SocketAddr {
        let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let at = front.local_addr().unwrap();
        let way = move |out: Arc<UdpSocket>, to: SocketAddr| {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<(Instant, Vec<u8>)>(200);
            tokio::spawn(async move {
                while let Some((when, b)) = rx.recv().await {
                    tokio::time::sleep_until(when.into()).await;
                    let _ = out.send_to(&b, to).await;
                }
            });
            let mut free = Instant::now();
            move |b: &[u8]| {
                if rand::random::<f64>() < loss {
                    return;
                }
                free = free.max(Instant::now()) + Duration::from_secs_f64(b.len() as f64 * 8e-6 / mbit);
                // A router keeps about a fifth of a second of packets, and drops the rest.
                if free.duration_since(Instant::now()) < Duration::from_millis(200) {
                    let _ = tx.try_send((free + delay, b.to_vec()));
                }
            }
        };
        tokio::spawn(async move {
            let mut up = HashMap::new();
            let mut b = [0; 2000];
            loop {
                let (n, from) = front.recv_from(&mut b).await.unwrap();
                if let std::collections::hash_map::Entry::Vacant(e) = up.entry(from) {
                    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                    let mut down = way(front.clone(), from);
                    e.insert(way(back.clone(), server));
                    tokio::spawn(async move {
                        let mut b = [0; 2000];
                        while let Ok((n, _)) = back.recv_from(&mut b).await {
                            down(&b[..n]);
                        }
                    });
                }
                up.get_mut(&from).unwrap()(&b[..n]);
            }
        });
        at
    }

    /// Returns the speed in Mbit/s after the first second.
    async fn speed(delay: u64, loss: f64, mbit: f64) -> f64 {
        let me = Identity::new().unwrap();
        let server = quinn::Endpoint::server(server_config(&me).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let at = bad_line(server.local_addr().unwrap(), Duration::from_millis(delay), loss, mbit).await;
        tokio::spawn(async move {
            let c = server.accept().await.unwrap().await.unwrap();
            let (mut tx, _rx) = c.accept_bi().await.unwrap();
            while tx.write_all(&[7; 65536]).await.is_ok() {}
        });
        let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let c = client.connect_with(client_config(me.pin()).unwrap(), at, "sonora").unwrap().await.unwrap();
        let (mut tx, mut rx) = c.open_bi().await.unwrap();
        tx.write_all(b"go").await.unwrap();
        let mut b = vec![0; 65536];
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_secs(8) {
            let r = rx.read(&mut b).await.unwrap().unwrap();
            n += if start.elapsed() > Duration::from_secs(1) { r } else { 0 };
        }
        n as f64 * 8e-6 / 7.0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lossless_music_gets_through_a_bad_line() {
        let all = tokio::join!(speed(30, 0.0, 20.0), speed(30, 0.01, 20.0), speed(50, 0.03, 20.0));
        println!("{all:?}");
        // Of 20 Mbit/s: nothing lost, 1% lost, and 3% lost with a long way. Alone, Cubic gets 19.6, 2.2 and 0.8, and BBR 7, 9 and 10.
        assert!(all.0 > 14.0 && all.1 > 6.0 && all.2 > 2.0, "{all:?}");
    }
}
