//! The control connection of AirPlay.

use super::crypto::Channel;
use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct Response {
    pub code: u16,
    head: String,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.head, name)
    }

    pub fn ok(self, what: &str) -> Result<Self> {
        if self.code != 200 {
            bail!("{what} was refused ({})", self.code);
        }
        Ok(self)
    }
}

pub fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// Takes one complete message off the front of `buf`.
pub fn take_message(buf: &mut Vec<u8>) -> Option<(String, Vec<u8>)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let len = header(&head, "content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
    let body = buf.get(end + 4..end + 4 + len)?.to_vec();
    buf.drain(..end + 4 + len);
    Some((head, body))
}

pub struct Rtsp {
    tcp: TcpStream,
    buf: Vec<u8>,
    pub secure: Option<Channel>,
    cseq: u32,
    pub url: String,
    pub session: Option<String>,
    remote: String,
    password: Option<String>,
    /// Realm and nonce, once the device asked for the password.
    digest: Option<(String, String)>,
}

fn md5(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

impl Rtsp {
    pub async fn open(addr: SocketAddr, stream_id: u32, password: Option<&str>) -> Result<Self> {
        let tcp = TcpStream::connect(addr).await?;
        tcp.set_nodelay(true)?;
        let url = format!("rtsp://{}/{stream_id}", tcp.local_addr()?.ip());
        let id: u64 = rand::random();
        let remote = format!("DACP-ID: {id:016X}\r\nActive-Remote: {}\r\nClient-Instance: {id:016X}\r\n", rand::random::<u32>());
        Ok(Self { tcp, buf: vec![], secure: None, cseq: 0, url, session: None, remote, password: password.map(Into::into), digest: None })
    }

    pub fn local(&self) -> Result<SocketAddr> {
        Ok(self.tcp.local_addr()?)
    }

    /// Sends a request and waits for the answer. An empty `path` means the stream itself.
    pub async fn send(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<Response> {
        let r = self.once(method, path, headers, body).await?;
        let Some(ask) = r.header("www-authenticate").filter(|_| r.code == 401 && self.password.is_some() && self.digest.is_none()) else { return Ok(r) };
        let field = |k: &str| ask.split_once(&format!("{k}=\"")).and_then(|(_, r)| r.split('"').next()).unwrap_or("").to_owned();
        self.digest = Some((field("realm"), field("nonce")));
        self.once(method, path, headers, body).await
    }

    async fn once(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<Response> {
        let uri = if path.is_empty() { self.url.clone() } else { path.to_owned() };
        self.cseq += 1;
        let mut head = format!("{method} {uri} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: AirPlay/550.10\r\n{}", self.cseq, self.remote);
        if let Some(s) = &self.session {
            head += &format!("Session: {s}\r\n");
        }
        if let (Some((realm, nonce)), Some(pw)) = (&self.digest, &self.password) {
            let answer = md5(&format!("{}:{nonce}:{}", md5(&format!("sonora:{realm}:{pw}")), md5(&format!("{method}:{uri}"))));
            head += &format!("Authorization: Digest username=\"sonora\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{answer}\"\r\n");
        }
        for (k, v) in headers {
            head += &format!("{k}: {v}\r\n");
        }
        if !body.is_empty() {
            head += &format!("Content-Length: {}\r\n", body.len());
        }
        head += "\r\n";
        let mut data = head.into_bytes();
        data.extend(body);
        if let Some(c) = &mut self.secure {
            data = c.seal(&data);
        }
        tokio::time::timeout(Duration::from_secs(6), async {
            self.tcp.write_all(&data).await?;
            loop {
                if let Some((head, body)) = take_message(&mut self.buf) {
                    let code = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).context("not an answer")?;
                    // An answer to an earlier request that timed out is of no use.
                    if header(&head, "cseq").and_then(|c| c.parse::<u32>().ok()).is_some_and(|c| c != self.cseq) {
                        continue;
                    }
                    return Ok(Response { code, head, body });
                }
                let mut b = [0; 4096];
                let n = self.tcp.read(&mut b).await?;
                if n == 0 {
                    bail!("the connection was closed");
                }
                match &mut self.secure {
                    Some(c) => c.open(&b[..n], &mut self.buf)?,
                    None => self.buf.extend(&b[..n]),
                }
            }
        })
        .await
        .with_context(|| format!("no answer to {method}"))?
    }
}
