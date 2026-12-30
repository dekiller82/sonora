//! The key exchange and encryption of AirPlay 2: HomeKit pairing without storing anything.

use anyhow::{Result, anyhow, bail};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use num_bigint::BigUint;
use sha2::{Digest, Sha512};

/// Every AirPlay 2 speaker that is open to the whole network takes this PIN.
pub const PIN: &str = "3939";

/// The 3072-bit group of RFC 5054.
const PRIME: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD\
EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F\
83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B\
E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA0510\
15728E5A8AAAC42DAD33170D04507A33A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7\
ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864D87602733EC86A64521F2B18177B200C\
BBE117577A615D6C770988C0BAD946E208E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF";

fn sha(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha512::new();
    parts.iter().for_each(|p| h.update(p));
    h.finalize().to_vec()
}

fn padded(n: &BigUint) -> Vec<u8> {
    let b = n.to_bytes_be();
    [vec![0; 384 - b.len()], b].concat()
}

/// The sender's side of the SRP password proof.
pub struct Proof {
    /// Our public value.
    pub public: Vec<u8>,
    pub proof: Vec<u8>,
    /// What both sides know now.
    pub secret: Vec<u8>,
}

pub fn prove(pin: &str, salt: &[u8], theirs: &[u8]) -> Result<Proof> {
    let n = BigUint::parse_bytes(PRIME.as_bytes(), 16).ok_or_else(|| anyhow!("prime"))?;
    let g = BigUint::from(5u32);
    let int = |b: &[u8]| BigUint::from_bytes_be(b);
    let b_pub = int(theirs) % &n;
    if b_pub == BigUint::ZERO {
        bail!("bad key");
    }
    // Implementations disagree about zeros in front of a number, so take one without them.
    let (a, a_pub) = loop {
        let a = int(&rand::random::<[u8; 32]>());
        let p = g.modpow(&a, &n);
        if p.to_bytes_be().len() == 384 {
            break (a, p);
        }
    };
    let k = int(&sha(&[&n.to_bytes_be(), &padded(&g)]));
    let u = int(&sha(&[&padded(&a_pub), &padded(&b_pub)]));
    let x = int(&sha(&[salt, &sha(&[b"Pair-Setup:", pin.as_bytes()])]));
    let gx = g.modpow(&x, &n);
    let base = (&b_pub + &n - (k * gx) % &n) % &n;
    let s = base.modpow(&(a + u * x), &n);
    let secret = sha(&[&s.to_bytes_be()]);
    let group: Vec<u8> = sha(&[&n.to_bytes_be()]).iter().zip(sha(&[&[5]])).map(|(a, b)| a ^ b).collect();
    let public = a_pub.to_bytes_be();
    let proof = sha(&[&group, &sha(&[b"Pair-Setup"]), salt, &public, theirs, &secret]);
    Ok(Proof { public, proof, secret })
}

pub fn derive(secret: &[u8], salt: &str, info: &str) -> [u8; 32] {
    let mut key = [0; 32];
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret).expand(info.as_bytes(), &mut key).expect("a short key");
    key
}

pub struct Cipher {
    aead: ChaCha20Poly1305,
    count: u64,
}

impl Cipher {
    pub fn new(key: [u8; 32]) -> Self {
        Self { aead: ChaCha20Poly1305::new(&key.into()), count: 0 }
    }

    /// Returns the encrypted data and the counter it used.
    pub fn seal(&mut self, msg: &[u8], aad: &[u8]) -> (Vec<u8>, [u8; 8]) {
        let count = self.count.to_le_bytes();
        let sealed = self.aead.encrypt(&self.nonce(), Payload { msg, aad }).expect("a short message");
        self.count += 1;
        (sealed, count)
    }

    fn open(&mut self, msg: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let plain = self.aead.decrypt(&self.nonce(), Payload { msg, aad }).map_err(|_| anyhow!("cannot decrypt"))?;
        self.count += 1;
        Ok(plain)
    }

    fn nonce(&self) -> Nonce {
        let mut n = [0; 12];
        n[4..].copy_from_slice(&self.count.to_le_bytes());
        n.into()
    }
}

/// Encrypts a connection in blocks of up to 1024 bytes.
pub struct Channel {
    pub tx: Cipher,
    pub rx: Cipher,
    waiting: Vec<u8>,
}

impl Channel {
    pub fn new(tx: [u8; 32], rx: [u8; 32]) -> Self {
        Self { tx: Cipher::new(tx), rx: Cipher::new(rx), waiting: vec![] }
    }

    pub fn seal(&mut self, data: &[u8]) -> Vec<u8> {
        let mut o = Vec::with_capacity(data.len() + 64);
        for c in data.chunks(1024) {
            let len = (c.len() as u16).to_le_bytes();
            o.extend(len);
            o.extend(self.tx.seal(c, &len).0);
        }
        o
    }

    pub fn open(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<()> {
        self.waiting.extend(data);
        while let Some(&[a, b]) = self.waiting.first_chunk::<2>() {
            let end = 2 + u16::from_le_bytes([a, b]) as usize + 16;
            if self.waiting.len() < end {
                break;
            }
            out.extend(self.rx.open(&self.waiting[2..end], &[a, b])?);
            self.waiting.drain(..end);
        }
        Ok(())
    }
}

/// Type, length and value lists. Long values are split into pieces of 255 bytes.
pub fn tlv(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut o = Vec::new();
    for (t, v) in items {
        for c in v.chunks(255) {
            o.extend([*t, c.len() as u8]);
            o.extend(c);
        }
    }
    o
}

pub fn read_tlv(mut b: &[u8], wanted: u8) -> Option<Vec<u8>> {
    let mut found: Option<Vec<u8>> = None;
    while let [t, n, rest @ ..] = b {
        let v = rest.get(..*n as usize)?;
        if *t == wanted {
            found.get_or_insert_default().extend(v);
        }
        b = &rest[*n as usize..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_and_lists() {
        let (a, b) = ([1; 32], [2; 32]);
        let (mut x, mut y) = (Channel::new(a, b), Channel::new(b, a));
        let msg = vec![7; 3000];
        let sealed = x.seal(&msg);
        let mut out = vec![];
        y.open(&sealed[..1500], &mut out).unwrap();
        y.open(&sealed[1500..], &mut out).unwrap();
        assert_eq!(out, msg);
        let t = tlv(&[(6, &[1]), (3, &[9; 384])]);
        assert_eq!(read_tlv(&t, 3).unwrap(), [9; 384]);
        assert_eq!(read_tlv(&t, 7), None);
    }

    /// The speaker's half, written from the SRP description, must arrive at the same secret.
    #[test]
    fn both_sides_agree() {
        let n = BigUint::parse_bytes(PRIME.as_bytes(), 16).unwrap();
        let g = BigUint::from(5u32);
        let int = |b: &[u8]| BigUint::from_bytes_be(b);
        let salt = [3; 16];
        let v = g.modpow(&int(&sha(&[&salt, &sha(&[b"Pair-Setup:3939"])])), &n);
        let k = int(&sha(&[&n.to_bytes_be(), &padded(&g)]));
        let b = int(&[0x42; 32]);
        let b_pub = (k * &v + g.modpow(&b, &n)) % &n;
        let p = prove(PIN, &salt, &b_pub.to_bytes_be()).unwrap();
        let u = int(&sha(&[&p.public, &padded(&b_pub)]));
        let s = (int(&p.public) * v.modpow(&u, &n)).modpow(&b, &n);
        assert_eq!(sha(&[&s.to_bytes_be()]), p.secret);
        assert_ne!(prove("0000", &salt, &b_pub.to_bytes_be()).unwrap().secret.len(), 0);
    }
}
