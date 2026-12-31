//! The server's port. Apps and browsers use it encrypted. Without encryption it only serves this computer itself,
//! song links for speakers, which cannot do better, and a pointer to the encrypted page.

use crate::api::hash_token;
use crate::{App, away};
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Request};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::serve::{IncomingStream, Listener};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

#[derive(Clone, Debug)]
pub struct Peer {
    pub addr: SocketAddr,
    pub encrypted: bool,
    /// Who it is, on a connection from elsewhere. At home this is not known before the request.
    pub away: Option<Guest>,
}

#[derive(Clone, Debug)]
pub enum Guest {
    /// A signed-in device, by the hash of its token.
    Device(Arc<str>),
    /// Someone with an invitation or a recovery code, who can only use that.
    Invited,
}

pub enum Io {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
    Away(Box<TlsStream<crate::away::Stream>>),
}

pub struct Door {
    ready: mpsc::Receiver<(Io, Peer)>,
    at: SocketAddr,
}

impl Door {
    pub fn new(listener: TcpListener, tls: rustls::ServerConfig, app: Arc<App>) -> io::Result<Self> {
        let at = listener.local_addr()?;
        let (tx, ready) = mpsc::channel(64);
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        tokio::spawn(away::run(app, acceptor.clone(), tx.clone()));
        // Greeting happens outside the queue, so a slow or silent visitor holds up nobody else.
        let turns = Arc::new(Semaphore::new(256));
        tokio::spawn(async move {
            loop {
                let Ok(turn) = turns.clone().acquire_owned().await else { return };
                let (s, addr) = tokio::select! {
                    r = listener.accept() => match r {
                        Ok(r) => r,
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(100)).await; // out of file handles
                            continue;
                        }
                    },
                    _ = tx.closed() => return,
                };
                let (tx, acceptor) = (tx.clone(), acceptor.clone());
                tokio::spawn(async move {
                    let _ = s.set_nodelay(true);
                    let greeted = tokio::time::timeout(Duration::from_secs(10), async {
                        let mut first = [0];
                        let n = s.peek(&mut first).await?;
                        // Every TLS connection starts with this byte, and no HTTP request does.
                        io::Result::Ok(if n == 1 && first[0] == 0x16 { Io::Tls(Box::new(acceptor.accept(s).await?)) } else { Io::Plain(s) })
                    });
                    if let Ok(Ok(io)) = greeted.await {
                        let encrypted = matches!(io, Io::Tls(_));
                        let _ = tx.send((io, Peer { addr, encrypted, away: None })).await;
                    }
                    drop(turn);
                });
            }
        });
        Ok(Self { ready, at })
    }
}

impl Listener for Door {
    type Io = Io;
    type Addr = Peer;

    async fn accept(&mut self) -> (Io, Peer) {
        match self.ready.recv().await {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Peer> {
        Ok(Peer { addr: self.at, encrypted: true, away: None })
    }
}

impl Connected<IncomingStream<'_, Door>> for Peer {
    fn connect_info(s: IncomingStream<'_, Door>) -> Self {
        s.remote_addr().clone()
    }
}

/// Keeps passwords, tokens and everything else off unencrypted connections from other devices.
pub async fn guard(ConnectInfo(peer): ConnectInfo<Peer>, req: Request, next: Next) -> Response {
    if let Some(who) = &peer.away {
        // From elsewhere, a password is never enough: signing in takes a device that is known, or an invitation.
        let ok = match (who, req.uri().path()) {
            (_, "/api/v1/server") => true,
            (Guest::Invited, path) => path == "/api/v1/join",
            (Guest::Device(own), path) => {
                let token = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
                path.starts_with("/api/v1/") && token.is_some_and(|t| *hash_token(t) == **own)
            }
        };
        if !ok {
            return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({"error": "Please sign in again."}))).into_response();
        }
        return next.run(req).await;
    }
    if peer.encrypted || peer.addr.ip().to_canonical().is_loopback() {
        return next.run(req).await;
    }
    let path = req.uri().path();
    let read = matches!(*req.method(), Method::GET | Method::HEAD);
    let signed = req.uri().query().is_some_and(|q| q.split('&').any(|p| p.starts_with("sig=")));
    if read && signed && path.starts_with("/api/v1/tracks/") && path.ends_with("/stream") && !req.headers().contains_key(header::AUTHORIZATION) {
        return next.run(req).await;
    }
    if read && path == "/" && let Some(host) = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()) {
        return Redirect::temporary(&format!("https://{host}/")).into_response();
    }
    (StatusCode::UPGRADE_REQUIRED, axum::Json(serde_json::json!({"error": "This server only accepts encrypted connections. Update the Sonora app on this device."}))).into_response()
}

macro_rules! each {
    ($s:expr, $io:ident => $e:expr) => {
        match $s.get_mut() {
            Io::Plain(s) => { let $io = Pin::new(s); $e }
            Io::Tls(s) => { let $io = Pin::new(s.as_mut()); $e }
            Io::Away(s) => { let $io = Pin::new(s.as_mut()); $e }
        }
    };
}

impl AsyncRead for Io {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, b: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        each!(self, s => s.poll_read(cx, b))
    }
}

impl AsyncWrite for Io {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        each!(self, s => s.poll_write(cx, b))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        each!(self, s => s.poll_flush(cx))
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        each!(self, s => s.poll_shutdown(cx))
    }
}
