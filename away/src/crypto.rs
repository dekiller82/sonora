//! Keys. Each device has a door: a secret that it got from the server when it signed in. The places of the notes
//! and their encryption are made from such secrets: without them, nobody can tell which notes belong to a server
//! or read them.

use anyhow::{Result, anyhow};
use mainline::{Id, MutableItem, SigningKey};
use quinn::{ClientConfig, ServerConfig, TransportConfig};
use ring::{aead, digest, rand::SecureRandom};
use sonora_trust::{Identity, Pin};
use std::sync::Arc;
use std::time::Duration;

const ALPN: &[u8] = b"sonora/1";

fn sha(parts: &[&[u8]]) -> [u8; 32] {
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
    pub(crate) fn knock(&self) -> Place {
        self.place(b"knock")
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
    Arc::new(t)
}

pub(crate) fn server_config(me: &Identity) -> Result<ServerConfig> {
    let mut tls = me.server()?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut c = ServerConfig::with_crypto(Arc::new(quic(quinn::crypto::rustls::QuicServerConfig::try_from(tls))?));
    c.transport_config(transport());
    Ok(c)
}

pub(crate) fn client_config(pin: Pin) -> Result<ClientConfig> {
    let mut tls = sonora_trust::only(pin)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut c = ClientConfig::new(Arc::new(quic(quinn::crypto::rustls::QuicClientConfig::try_from(tls))?));
    c.transport_config(transport());
    Ok(c)
}
