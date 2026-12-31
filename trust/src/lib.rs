//! How an app knows that it talks to the right server. A home server has no certificate from a public authority,
//! so the app remembers the key it got from a QR code, or that a person compared, and accepts no other.

use anyhow::{Result, anyhow, ensure};
use ring::digest;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error, RootCertStore, ServerConfig, SignatureScheme};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[allow(deprecated)] // the ring provider builds on every system we target
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The hash of a server's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(pub [u8; 32]);

impl Pin {
    fn of(cert: &[u8]) -> Self {
        Self(digest::digest(&digest::SHA256, cert).as_ref().try_into().expect("32 bytes"))
    }

    pub fn parse(hex: &str) -> Option<Self> {
        Some(Self(hex::decode(hex).ok()?.try_into().ok()?))
    }

    /// For people to compare: 80 bits, too many for someone to make a key that shows the same.
    pub fn code(&self) -> String {
        // No letters that look like a digit.
        const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let bits = self.0[..10].iter().fold(0u128, |n, b| n << 8 | *b as u128);
        let all: Vec<u8> = (0..16).rev().map(|i| LETTERS[(bits >> (i * 5) & 31) as usize]).collect();
        all.chunks(4).map(|c| std::str::from_utf8(c).expect("letters")).collect::<Vec<_>>().join("-")
    }
}

impl fmt::Display for Pin {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// The server's key and certificate, made on the first run and kept.
pub struct Identity {
    cert: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    pub fn new() -> Result<Self> {
        let c = rcgen::generate_simple_self_signed(vec!["sonora".into()])?;
        Ok(Self { cert: c.cert.der().to_vec(), key: c.signing_key.serialize_der() })
    }

    pub fn load(file: &Path) -> Result<Self> {
        let damaged = || anyhow!("{} is damaged", file.display());
        match std::fs::read(file) {
            Ok(b) => {
                let (n, rest) = b.split_at_checked(4).ok_or_else(damaged)?;
                let (key, cert) = rest.split_at_checked(u32::from_be_bytes(n.try_into()?) as usize).ok_or_else(damaged)?;
                ensure!(!cert.is_empty(), damaged());
                Ok(Self { cert: cert.to_vec(), key: key.to_vec() })
            }
            // Any other problem must not lead to a new key, because every app would then refuse the server.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let me = Self::new()?;
                let b = [&(me.key.len() as u32).to_be_bytes()[..], &me.key, &me.cert].concat();
                let tmp = file.with_extension("new");
                let _ = std::fs::remove_file(&tmp);
                let mut o = std::fs::OpenOptions::new();
                o.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
                let mut f = o.open(&tmp)?;
                std::io::Write::write_all(&mut f, &b)?;
                f.sync_all()?;
                drop(f);
                std::fs::rename(&tmp, file)?;
                Ok(me)
            }
            Err(e) => Err(anyhow!("cannot read {}: {e}", file.display())),
        }
    }

    /// A secret for one purpose that stays the same for as long as the key does.
    pub fn secret(&self, purpose: &str) -> [u8; 32] {
        let mut c = ring::digest::Context::new(&ring::digest::SHA256);
        [b"sonora secret for ", purpose.as_bytes(), b"\0", &self.key].iter().for_each(|p| c.update(p));
        c.finish().as_ref().try_into().expect("32 bytes")
    }

    pub fn pin(&self) -> Pin {
        Pin::of(&self.cert)
    }

    pub fn server(&self) -> Result<ServerConfig> {
        Ok(ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![self.cert.clone().into()], PrivatePkcs8KeyDer::from(self.key.clone()).into())?)
    }
}

fn roots() -> RootCertStore {
    RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

/// For servers behind a public web address, which have a certificate that browsers accept too.
pub fn public() -> Result<ClientConfig> {
    Ok(ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?.with_root_certificates(roots()).with_no_client_auth())
}

fn with(check: Check) -> Result<ClientConfig> {
    Ok(ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(check))
        .with_no_client_auth())
}

/// Accepts one server and no other.
pub fn only(pin: Pin) -> Result<ClientConfig> {
    with(Check { wants: Wants::Pin(pin), web: web()? })
}

/// What a server showed at the first contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// A public authority vouches for its address.
    Public,
    /// Nobody vouches for it, so a person has to compare its code.
    Key(Pin),
}

/// Accepts any server and tells which one it was. Never send a password or token over this.
pub fn look() -> Result<(ClientConfig, Arc<Mutex<Option<Seen>>>)> {
    let seen = Arc::new(Mutex::new(None));
    Ok((with(Check { wants: Wants::Look(seen.clone()), web: web()? })?, seen))
}

fn web() -> Result<Arc<WebPkiServerVerifier>> {
    Ok(WebPkiServerVerifier::builder_with_provider(Arc::new(roots()), provider()).build()?)
}

#[derive(Debug)]
enum Wants {
    Pin(Pin),
    Look(Arc<Mutex<Option<Seen>>>),
}

#[derive(Debug)]
struct Check {
    wants: Wants,
    web: Arc<WebPkiServerVerifier>,
}

/// What the error of a connection contains when the server has another key.
pub const OTHER: &str = "this is another server";

impl ServerCertVerifier for Check {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, more: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> Result<ServerCertVerified, Error> {
        match &self.wants {
            Wants::Pin(p) if *p != Pin::of(cert) => return Err(Error::General(OTHER.into())),
            Wants::Pin(_) => {}
            Wants::Look(seen) => {
                let public = self.web.verify_server_cert(cert, more, name, ocsp, now).is_ok();
                *seen.lock().unwrap() = Some(if public { Seen::Public } else { Seen::Key(Pin::of(cert)) });
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    // The signature proves that the server has the key of the certificate it shows.
    fn verify_tls12_signature(&self, m: &[u8], cert: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.web.verify_tls12_signature(m, cert, s)
    }

    fn verify_tls13_signature(&self, m: &[u8], cert: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(m, cert, s, &provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.web.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_kept_and_has_a_code() {
        let file = std::env::temp_dir().join(format!("sonora-trust-{}", std::process::id()));
        let a = Identity::load(&file).unwrap().pin();
        assert_eq!(Identity::load(&file).unwrap().pin(), a);
        assert_eq!(Pin::parse(&a.to_string()), Some(a));
        std::fs::write(&file, b"xx").unwrap();
        assert!(Identity::load(&file).is_err());
        std::fs::remove_file(&file).unwrap();
        assert_eq!(Pin([0; 32]).code(), "AAAA-AAAA-AAAA-AAAA");
        assert_ne!(a.code(), Pin([0; 32]).code());
        assert_eq!(a.code().len(), 19);
    }
}
