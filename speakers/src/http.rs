//! The plain web requests that speakers understand.

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::net::TcpStream;

/// Sends one request and returns the status and text.
pub async fn request(method: &str, url: &str, headers: &[(&str, &str)], body: String) -> Result<(u16, String)> {
    tokio::time::timeout(Duration::from_secs(6), async {
        let uri: Uri = url.parse()?;
        ensure!(uri.scheme_str() == Some("http"), "not a plain web address");
        let host = uri.host().context("no host")?.trim_matches(['[', ']']).to_owned();
        let port = uri.port_u16().unwrap_or(80);
        let tcp = TcpStream::connect((host.as_str(), port)).await?;
        let (mut send, conn) = hyper::client::conn::http1::Builder::new().title_case_headers(true).handshake(TokioIo::new(tcp)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(uri.path_and_query().map_or("/", |p| p.as_str()))
            .header("host", uri.authority().context("no host")?.as_str())
            .header("connection", "close");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = send.send_request(req.body(Full::new(Bytes::from(body)))?).await?;
        let status = res.status().as_u16();
        let body = http_body_util::Limited::new(res.into_body(), 4 << 20).collect().await.map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok((status, String::from_utf8_lossy(&body.to_bytes()).into_owned()))
    })
    .await
    .context("no answer")?
}

pub async fn get(url: &str) -> Result<String> {
    let (status, body) = request("GET", url, &[], String::new()).await?;
    ensure!(status == 200, "status {status}");
    Ok(body)
}
