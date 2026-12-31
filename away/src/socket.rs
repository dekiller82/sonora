//! One UDP socket for everything, because routers give each socket its own outside address.
//! Answers from the public network are sorted out before QUIC sees them.

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime, TokioRuntime, UdpPoller};
use std::io::{self, IoSliceMut};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::sync::broadcast;

#[derive(Debug)]
pub struct Socket {
    quic: Arc<dyn AsyncUdpSocket>,
    raw: UdpSocket,
    v6: bool,
    answers: broadcast::Sender<(SocketAddr, Vec<u8>)>,
}

impl Socket {
    /// Takes `port` when it is free, and another one otherwise.
    pub fn bind(port: u16) -> io::Result<Arc<Self>> {
        use socket2::{Domain, Protocol, Type};
        let open = |domain, any: SocketAddr| {
            let s = socket2::Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
            if domain == Domain::IPV6 {
                s.set_only_v6(false)?;
            }
            s.set_nonblocking(true)?;
            s.bind(&any.into())?;
            io::Result::Ok(UdpSocket::from(s))
        };
        // An IPv6 socket carries IPv4 too. Some systems have no IPv6 at all.
        let either = |port| open(Domain::IPV6, (Ipv6Addr::UNSPECIFIED, port).into()).or_else(|_| open(Domain::IPV4, (Ipv4Addr::UNSPECIFIED, port).into()));
        let raw = either(port).or_else(|_| either(0))?;
        Self::over(raw)
    }

    pub fn over(raw: UdpSocket) -> io::Result<Arc<Self>> {
        let v6 = raw.local_addr()?.is_ipv6();
        Ok(Arc::new(Self { quic: TokioRuntime.wrap_udp_socket(raw.try_clone()?)?, raw, v6, answers: broadcast::channel(512).0 }))
    }

    /// The address in the form that this socket takes.
    pub fn mapped(&self, a: SocketAddr) -> SocketAddr {
        match a {
            SocketAddr::V4(v) if self.v6 => SocketAddrV6::new(v.ip().to_ipv6_mapped(), v.port(), 0, 0).into(),
            other => other,
        }
    }

    pub fn port(&self) -> u16 {
        self.raw.local_addr().map_or(0, |a| a.port())
    }

    pub fn answers(&self) -> broadcast::Receiver<(SocketAddr, Vec<u8>)> {
        self.answers.subscribe()
    }

    pub fn send(&self, b: &[u8], to: SocketAddr) {
        let _ = self.raw.send_to(b, self.mapped(to));
    }

    /// Makes the router expect packets from these addresses.
    pub async fn punch(&self, to: &[SocketAddr], times: usize) {
        for _ in 0..times {
            to.iter().for_each(|a| self.send(&[0], *a));
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// What the other side sends when it has to guess the port.
const GUESS: &[u8] = &[1];

impl Socket {
    /// Sends to random ports of a device whose router picks a new port each time, while that device has many ports open.
    pub async fn guess(&self, ip: Ipv4Addr) {
        for i in 0..3000 {
            self.send(GUESS, (ip, rand::random_range(1024..=u16::MAX)).into());
            if i % 4 == 0 {
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
        }
    }
}

/// The other half of [`Socket::guess`]: opens many ports towards `to` and returns the one that a guess came in on.
pub async fn open_many(to: SocketAddr) -> io::Result<UdpSocket> {
    let mut waiting = tokio::task::JoinSet::new();
    for _ in 0..256 {
        let s = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        waiting.spawn(async move {
            let mut b = [0; 1500];
            loop {
                let _ = s.send_to(&[0], to).await;
                let until = tokio::time::Instant::now() + Duration::from_secs(5);
                while let Ok(r) = tokio::time::timeout_at(until, s.recv_from(&mut b)).await {
                    if r.is_ok_and(|(n, from)| from == to && &b[..n] == GUESS) {
                        return s;
                    }
                }
            }
        });
    }
    waiting.join_next().await.expect("they are waiting").map_err(io::Error::other)?.into_std()
}

/// Messages of the public network are dictionaries: `d`, a length, and `e` at the end.
fn is_answer(b: &[u8]) -> bool {
    b.len() > 20 && b[0] == b'd' && b[1].is_ascii_digit() && b[2] == b':' && b[b.len() - 1] == b'e'
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.quic.clone().create_io_poller()
    }
    fn try_send(&self, t: &Transmit) -> io::Result<()> {
        self.quic.try_send(t)
    }
    fn poll_recv(&self, cx: &mut Context, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta]) -> Poll<io::Result<usize>> {
        let n = ready!(self.quic.poll_recv(cx, bufs, meta))?;
        for (b, m) in bufs.iter().zip(meta.iter_mut()).take(n) {
            if m.len > 0 && m.len <= m.stride && is_answer(&b[..m.len]) {
                let from = match m.addr {
                    SocketAddr::V6(v) => v.ip().to_ipv4_mapped().map_or(m.addr, |ip| (ip, v.port()).into()),
                    v4 => v4,
                };
                let _ = self.answers.send((from, b[..m.len].to_vec()));
                m.len = 0;
            }
        }
        Poll::Ready(Ok(n))
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.quic.local_addr()
    }
    fn max_transmit_segments(&self) -> usize {
        self.quic.max_transmit_segments()
    }
    fn max_receive_segments(&self) -> usize {
        self.quic.max_receive_segments()
    }
    fn may_fragment(&self) -> bool {
        self.quic.may_fragment()
    }
}
