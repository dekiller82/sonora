//! A pretend AirPlay speaker of the first version, with a password if wanted.

use super::Log;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

#[derive(Default)]
pub struct Speaker {
    pub port: u16,
    pub log: Log,
    /// Samples by packet number.
    packets: Mutex<BTreeMap<u16, Vec<i32>>>,
    pub resent: Mutex<usize>,
}

impl Speaker {
    /// Everything received, without the silence before the first sound.
    pub fn heard(&self) -> Vec<i32> {
        let p = self.packets.lock().unwrap();
        // Numbers wrap around, so begin after the largest hole.
        let keys: Vec<u16> = p.keys().copied().collect();
        let start = (0..keys.len()).max_by_key(|i| keys[*i].wrapping_sub(keys[(i + keys.len() - 1) % keys.len()])).unwrap_or(0);
        let all: Vec<i32> = (0..keys.len()).flat_map(|i| p[&keys[(start + i) % keys.len()]].clone()).collect();
        let first = all.iter().position(|s| *s != 0).unwrap_or(0) / 2 * 2;
        all[first..].to_vec()
    }
}

/// Undoes an uncompressed Apple Lossless frame, bit by bit.
fn unpack(f: &[u8]) -> Vec<i32> {
    let bit = |i: usize| f[i / 8] >> (7 - i % 8) & 1;
    let bits = |at: usize, n: usize| (0..n).fold(0u32, |v, i| v << 1 | bit(at + i) as u32);
    assert_eq!((bits(0, 3), bits(3, 16), bits(19, 1), bits(20, 2), bits(22, 1)), (1, 0, 0, 0, 1));
    assert_eq!(bits(23 + 704 * 16, 3), 7);
    (0..704).map(|i| bits(23 + i * 16, 16) as u16 as i16 as i32).collect()
}

pub async fn start(password: bool, lose: usize) -> Arc<Speaker> {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s = Arc::new(Speaker { port: l.local_addr().unwrap().port(), ..Default::default() });
    let me = s.clone();
    tokio::spawn(async move {
        let (mut tcp, _) = l.accept().await.unwrap();
        let data = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let control = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let ports = (data.local_addr().unwrap().port(), control.local_addr().unwrap().port());
        let theirs = Arc::new(Mutex::new(0u16));
        let (a, c, t) = (me.clone(), control.clone(), theirs.clone());
        tokio::spawn(async move {
            let mut b = [0; 2048];
            let mut n = 0;
            while let Ok(len) = data.recv(&mut b).await {
                n += 1;
                let seq = u16::from_be_bytes([b[2], b[3]]);
                if n == lose {
                    // Ask for it again, as if it had been lost on the way.
                    let ask = [&[0x80, 0xD5, 0, 1], &seq.to_be_bytes()[..], &[0, 1]].concat();
                    let to = *t.lock().unwrap();
                    c.send_to(&ask, ("127.0.0.1", to)).await.unwrap();
                    continue;
                }
                a.packets.lock().unwrap().insert(seq, unpack(&b[12..len]));
            }
        });
        let a = me.clone();
        tokio::spawn(async move {
            let mut b = [0; 2048];
            while let Ok(len) = control.recv(&mut b).await {
                if b[1] == 0xD6 {
                    *a.resent.lock().unwrap() += 1;
                    a.packets.lock().unwrap().insert(u16::from_be_bytes([b[6], b[7]]), unpack(&b[16..len]));
                }
            }
        });
        let mut buf = vec![];
        loop {
            let mut b = [0; 4096];
            let n = tcp.read(&mut b).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend(&b[..n]);
            while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let get = |k: &str| head.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").trim().to_owned();
                let len: usize = get("Content-Length:").parse().unwrap_or(0);
                if buf.len() < end + 4 + len {
                    break;
                }
                let body = String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).into_owned();
                buf.drain(..end + 4 + len);
                let method = head.split(' ').next().unwrap().to_owned();
                let entry = if method == "SET_PARAMETER" { format!("{method} {}", body.trim()) } else { method.clone() };
                me.log.lock().unwrap().push(entry);
                let mut status = "200 OK";
                let mut more = String::new();
                if password && get("Authorization:").is_empty() {
                    status = "401 Unauthorized";
                    more = "WWW-Authenticate: Digest realm=\"raop\", nonce=\"abc\"\r\n".into();
                } else if password {
                    // Worked out separately for the user "sonora" and the password "geheim".
                    assert!(get("Authorization:").contains("username=\"sonora\", realm=\"raop\", nonce=\"abc\""));
                }
                match method.as_str() {
                    "ANNOUNCE" if status == "200 OK" => assert!(body.contains("a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100")),
                    "SETUP" => {
                        *theirs.lock().unwrap() = get("Transport:").split("control_port=").nth(1).unwrap().split(';').next().unwrap().parse().unwrap();
                        more = format!("Session: 1\r\nTransport: RTP/AVP/UDP;unicast;server_port={};control_port={};timing_port=1\r\n", ports.0, ports.1);
                    }
                    "FLUSH" => me.packets.lock().unwrap().clear(),
                    "POST" => status = "404 Not Found",
                    _ => {}
                }
                let cseq = get("CSeq:");
                tcp.write_all(format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{more}\r\n").as_bytes()).await.unwrap();
            }
        }
    });
    s
}
