//! Podcasts: follows feeds, finds shows, and fetches each episode once to serve it to every device.

use crate::api::{ApiError, Res, S, User, bad, not_found};
use crate::feed::{self, Feed};
use crate::{App, now_ms, scan};
use anyhow::{Context, Result, anyhow, bail};
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::{Client, Url};
use rusqlite::{OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;
use tower_http::services::ServeFile;

const DIRECTORY: &str = "https://itunes.apple.com";
const DAY: i64 = 86_400_000;
const MAX_FEED: usize = 60 << 20;
const MAX_EPISODE: u64 = 4 << 30;

pub struct Podcasts {
    http: Client,
    /// Whether feeds on the home network are allowed.
    home: Arc<AtomicBool>,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    searches: Mutex<HashMap<String, (i64, Value)>>,
}

/// One episode on its way to this server. Listeners read the part that has arrived.
struct Job {
    state: watch::Sender<Arrived>,
}

#[derive(Clone, Default)]
struct Arrived {
    bytes: u64,
    total: Option<u64>,
    /// The address after all redirects, for reading a far part early.
    from: Option<Url>,
    done: bool,
    error: Option<String>,
}

// ---- Safe requests ----

/// Users choose the addresses, so by default they must not lead into the home network.
fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_multicast() || o[0] == 0 || o[0] >= 240
                || (o[0] == 100 && o[1] & 0xc0 == 64) || (o[0] == 198 && o[1] & 0xfe == 18) || (o[0] == 192 && o[1] == 0 && o[2] == 0))
        }
        IpAddr::V6(v) => v.segments()[0] & 0xe000 == 0x2000,
    }
}

fn check_url(url: &Url, home: bool) -> Result<()> {
    if !["http", "https"].contains(&url.scheme()) {
        bail!("Only web addresses can be used.");
    }
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    if !home && host.parse::<IpAddr>().is_ok_and(|ip| !is_public(ip)) {
        bail!("Addresses on the home network are switched off for podcasts.");
    }
    Ok(())
}

struct PublicDns(Arc<AtomicBool>);

impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let home = self.0.load(Ordering::Relaxed);
        Box::pin(async move {
            let all = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let ok: Vec<_> = all.filter(|a| home || is_public(a.ip())).collect();
            if ok.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(ok.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

impl Podcasts {
    #[allow(deprecated)] // the ring provider builds on every system we target
    pub fn new(dir: &std::path::Path, db: &crate::db::Db) -> Result<Self> {
        let folder = dir.join("podcasts");
        std::fs::create_dir_all(&folder)?;
        for f in std::fs::read_dir(&folder)?.flatten().filter(|f| f.path().extension().is_some_and(|e| e == "part")) {
            let _ = std::fs::remove_file(f.path()); // left by a server that was stopped
        }
        let home = Arc::new(AtomicBool::new(db.setting("podcast_home").as_deref() == Some("1")));
        let on_redirect = home.clone();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        let http = Client::builder()
            .tls_backend_preconfigured(tls)
            .user_agent(concat!("Sonora/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(30))
            .dns_resolver(Arc::new(PublicDns(home.clone())))
            .redirect(reqwest::redirect::Policy::custom(move |a| {
                if a.previous().len() > 10 {
                    return a.error("too many redirects");
                }
                match check_url(a.url(), on_redirect.load(Ordering::Relaxed)) {
                    Ok(()) => a.follow(),
                    Err(e) => a.error(e.to_string()),
                }
            }))
            .build()?;
        Ok(Self { http, home, jobs: Default::default(), searches: Default::default() })
    }

    fn get(&self, url: &str) -> Result<reqwest::RequestBuilder> {
        let url = Url::parse(url).map_err(|_| anyhow!("This is not a web address."))?;
        check_url(&url, self.home.load(Ordering::Relaxed))?;
        Ok(self.http.get(url))
    }

    /// Fetches something small enough to keep in memory.
    async fn small(&self, r: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
        let mut body = r.error_for_status()?.bytes_stream();
        let mut out = vec![];
        while let Some(b) = body.next().await {
            out.extend_from_slice(&b?);
            if out.len() > limit {
                bail!("the answer is too large");
            }
        }
        Ok(out)
    }
}

fn hashed(prefix: &str, text: &str) -> String {
    format!("{prefix}-{}", hex::encode(&Sha256::digest(text.as_bytes())[..12]))
}

/// Episode ids look like "ep-…", so they never meet the ids of tracks.
/// They come from the feed, so the same episode has the same id on every server.
pub fn is_episode(id: &str) -> bool {
    id.starts_with("ep-")
}

fn failed(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, msg.into())
}

// ---- Feeds ----

/// Makes an address from what a person pastes: a feed, or a page in the Apple directory.
async fn feed_address(app: &App, text: &str) -> Result<String, ApiError> {
    let t = text.trim();
    let t = ["feed://", "itpc://", "pcast://", "podcast://"].iter().find_map(|p| t.strip_prefix(p).map(|r| format!("https://{r}"))).unwrap_or(t.into());
    let t = if t.contains("://") { t } else { format!("https://{t}") };
    let url = Url::parse(&t).map_err(|_| failed("This is not a web address."))?;
    if !["podcasts.apple.com", "itunes.apple.com"].contains(&url.host_str().unwrap_or_default()) {
        return Ok(url.to_string());
    }
    let id = url.path().rsplit_once("/id").map(|(_, id)| id).filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    let id = id.ok_or_else(|| failed("This link does not lead to a podcast."))?;
    let v = ask_directory(app, "lookup", &[("id", id)]).await?;
    let feed = v["results"][0]["feedUrl"].as_str().map(str::to_owned);
    feed.ok_or_else(|| failed("This podcast has no public feed."))
}

async fn ask_directory(app: &App, what: &str, query: &[(&str, &str)]) -> Result<Value, ApiError> {
    let base = match app.db.setting("podcast_directory").as_deref() {
        None | Some("off") => return Err(failed("Searching for podcasts is off. An administrator can allow it on the server's page. You can still add a feed by its address.")),
        Some("") => DIRECTORY.to_owned(),
        Some(other) => other.to_owned(),
    };
    let key = format!("{what} {query:?}");
    if let Some((at, v)) = app.podcasts.searches.lock().unwrap().get(&key)
        && now_ms() - at < DAY / 24 {
            return Ok(v.clone());
        }
    let r = async {
        let r = app.podcasts.get(&format!("{base}/{what}"))?.query(query).send().await?;
        anyhow::Ok(serde_json::from_slice::<Value>(&app.podcasts.small(r, 8 << 20).await?)?)
    };
    let v = r.await.map_err(|e| {
        tracing::warn!("podcast directory: {e:#}");
        failed("The podcast directory did not answer. Try again in a minute.")
    })?;
    let mut s = app.podcasts.searches.lock().unwrap();
    s.retain(|_, (at, _)| now_ms() - *at < DAY / 24);
    if s.len() < 500 {
        s.insert(key, (now_ms(), v.clone()));
    }
    Ok(v)
}

/// Reads a feed if it changed, and stores it. Returns true when something is new.
async fn refresh(app: &Arc<App>, url: &str, force: bool) -> Result<bool> {
    let id = hashed("show", url);
    let old: Option<(String, String, String, String)> = app
        .db
        .lock()
        .query_row("SELECT etag,modified,image,art FROM podcasts WHERE id=?", [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let mut req = app.podcasts.get(url)?;
    if let Some((etag, modified, ..)) = old.as_ref().filter(|_| !force) {
        if !etag.is_empty() {
            req = req.header(header::IF_NONE_MATCH, etag);
        }
        if !modified.is_empty() {
            req = req.header(header::IF_MODIFIED_SINCE, modified);
        }
    }
    let r = req.send().await?;
    if r.status() == StatusCode::NOT_MODIFIED {
        app.db.lock().execute("UPDATE podcasts SET checked=?, error='' WHERE id=?", params![now_ms(), id])?;
        return Ok(false);
    }
    let text = |k| r.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    let (etag, modified) = (text(header::ETAG), text(header::LAST_MODIFIED));
    let bytes = app.podcasts.small(r, MAX_FEED).await?;
    let feed = tokio::task::spawn_blocking(move || feed::parse(&bytes)).await??;
    let art = match old {
        Some((_, _, image, art)) if image == feed.image && !art.is_empty() => art,
        _ if feed.image.is_empty() => String::new(),
        _ => picture(app, &feed.image).await.unwrap_or_else(|e| {
            tracing::warn!("podcast artwork: {e:#}");
            String::new()
        }),
    };
    let app = app.clone();
    let url = url.to_owned();
    tokio::task::spawn_blocking(move || store(&app, &id, &url, &feed, &art, &etag, &modified)).await?
}

async fn picture(app: &Arc<App>, url: &str) -> Result<String> {
    let r = app.podcasts.get(url)?.send().await?;
    let bytes = app.podcasts.small(r, 20 << 20).await?;
    let app = app.clone();
    Ok(tokio::task::spawn_blocking(move || scan::save_art(&app, &bytes)).await?)
}

fn store(app: &App, id: &str, url: &str, f: &Feed, art: &str, etag: &str, modified: &str) -> Result<bool> {
    let mut c = app.db.lock();
    let tx = c.transaction()?;
    let title = if f.title.is_empty() { url } else { &f.title };
    let categories = f.categories.join("\n");
    let mut changed = tx.execute(
        "INSERT INTO podcasts(id,url,title,author,description,link,image,art,categories,explicit,rev) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET title=?3,author=?4,description=?5,link=?6,image=?7,art=?8,categories=?9,explicit=?10
         WHERE (title,author,description,link,image,art,categories,explicit) IS NOT (?3,?4,?5,?6,?7,?8,?9,?10)",
        params![id, url, title, f.author, f.description, f.link, f.image, art, categories, f.explicit, now_ms()],
    )?;
    {
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS in_feed(id TEXT PRIMARY KEY); DELETE FROM in_feed;")?;
        // The real length of a file that is already here is better than what the feed says.
        let mut put = tx.prepare(
            "INSERT INTO episodes(id,podcast_id,title,description,published,duration_ms,url,ext,season,number,kind,explicit)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(id) DO UPDATE SET title=?3,description=?4,published=?5,duration_ms=CASE WHEN size>0 OR ?6=0 THEN duration_ms ELSE ?6 END,
               url=?7,ext=CASE WHEN size>0 THEN ext ELSE ?8 END,season=?9,number=?10,kind=?11,explicit=?12,gone=0
             WHERE gone=1 OR (title,description,published,url,season,number,kind,explicit) IS NOT (?3,?4,?5,?7,?9,?10,?11,?12)
               OR (size=0 AND ?6>0 AND duration_ms<>?6)",
        )?;
        let mut seen = tx.prepare("INSERT OR IGNORE INTO in_feed VALUES(?)")?;
        for i in &f.items {
            let e = hashed("ep", &format!("{url}\n{}", i.guid));
            if seen.execute([&e])? == 0 {
                continue; // the same id twice in one feed
            }
            changed += put.execute(params![
                e, id, i.title, i.description, i.published, i.duration_ms, i.url, i.ext, i.season, i.number, i.kind, i.explicit
            ])?;
        }
    }
    // Many feeds list only the newest episodes, so older ones stay. One missing from the middle was withdrawn.
    if !f.items.is_empty() {
        changed += tx.execute(
            "UPDATE episodes SET gone=1 WHERE podcast_id=?1 AND gone=0 AND id NOT IN (SELECT id FROM in_feed)
               AND published>=(SELECT MIN(published) FROM episodes WHERE id IN (SELECT id FROM in_feed))",
            [id],
        )?;
    }
    tx.execute("UPDATE podcasts SET etag=?, modified=?, checked=?, error='' WHERE id=?", params![etag, modified, now_ms(), id])?;
    if changed > 0 {
        tx.execute("UPDATE podcasts SET rev=MAX(rev+1,?) WHERE id=?", params![now_ms(), id])?;
    }
    tx.commit()?;
    Ok(changed > 0)
}

/// Checks followed feeds, and removes episodes that nobody played for a while.
pub async fn run(app: Arc<App>) {
    loop {
        if let Err(e) = round(&app).await {
            tracing::warn!("podcasts: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

async fn round(app: &Arc<App>) -> Result<()> {
    let every = number(app, "podcast_refresh_minutes", 60).max(5) * 60_000;
    let due: Vec<String> = app
        .db
        .lock()
        .prepare("SELECT url FROM podcasts p WHERE checked<? AND EXISTS(SELECT 1 FROM podcast_users u WHERE u.podcast_id=p.id AND followed>0) ORDER BY checked")?
        .query_map([now_ms() - every], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = false;
    for url in due {
        match refresh(app, &url, false).await {
            Ok(c) => changed |= c,
            Err(e) => {
                tracing::warn!("podcast {url}: {e:#}");
                app.db.lock().execute(
                    "UPDATE podcasts SET checked=?, error='The feed could not be read.' WHERE url=?",
                    params![now_ms(), url],
                )?;
            }
        }
    }
    if changed {
        app.hub.library_changed();
    }
    tidy(app)
}

fn tidy(app: &App) -> Result<()> {
    let keep = number(app, "podcast_keep_days", 14).max(1) * DAY;
    let old: Vec<(String, String)> = {
        let c = app.db.lock();
        // Shows that were only looked at.
        c.execute("DELETE FROM podcast_users WHERE followed=0 AND opened<? AND NOT EXISTS(
              SELECT 1 FROM episodes e JOIN episode_likes l ON l.episode_id=e.id WHERE e.podcast_id=podcast_users.podcast_id AND l.user_id=podcast_users.user_id)",
            [now_ms() - 7 * DAY])?;
        c.execute("DELETE FROM podcasts WHERE checked<? AND id NOT IN (SELECT podcast_id FROM podcast_users)", [now_ms() - DAY])?;
        c.prepare("SELECT id,ext FROM episodes WHERE size>0 AND used<?")?
            .query_map([now_ms() - keep], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, ext) in old {
        app.db.lock().execute("UPDATE episodes SET size=0 WHERE id=?", [&id])?;
        for ext in [&ext, "wave"] {
            let _ = std::fs::remove_file(file(app, &id, ext));
        }
    }
    // Files of shows that are gone from the database.
    for f in std::fs::read_dir(app.dir.join("podcasts"))?.flatten() {
        let id = f.path().file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let known = app.podcasts.jobs.lock().unwrap().contains_key(&id)
            || app.db.lock().query_row("SELECT EXISTS(SELECT 1 FROM episodes WHERE id=? AND size>0)", [&id], |r| r.get(0))?;
        if is_episode(&id) && !known {
            let _ = std::fs::remove_file(f.path());
        }
    }
    Ok(())
}

fn number(app: &App, key: &str, default: i64) -> i64 {
    app.db.setting(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

// ---- Episode files ----

fn file(app: &App, id: &str, ext: &str) -> PathBuf {
    app.dir.join("podcasts").join(format!("{id}.{ext}"))
}

/// The complete file of an episode, if this server has it.
fn ready(app: &App, id: &str) -> Result<Option<(PathBuf, i64)>> {
    let row: Option<(String, i64, i64)> =
        app.db.lock().query_row("SELECT ext,size,used FROM episodes WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((ext, size, used)) = row else { bail!("unknown episode") };
    let path = file(app, id, &ext);
    if size == 0 || !path.exists() {
        return Ok(None);
    }
    if now_ms() - used > DAY / 24 {
        app.db.lock().execute("UPDATE episodes SET used=? WHERE id=?", params![now_ms(), id])?;
    }
    Ok(Some((path, size)))
}

/// Joins the running download of an episode, or starts it.
fn job(app: &Arc<App>, id: &str) -> Arc<Job> {
    let mut jobs = app.podcasts.jobs.lock().unwrap();
    if let Some(j) = jobs.get(id) {
        return j.clone();
    }
    let j = Arc::new(Job { state: watch::channel(Arrived::default()).0 });
    jobs.insert(id.to_owned(), j.clone());
    let (app, id, job) = (app.clone(), id.to_owned(), j.clone());
    tokio::spawn(async move {
        let r = fetch(&app, &id, &job).await;
        let part = file(&app, &id, "part");
        app.podcasts.jobs.lock().unwrap().remove(&id);
        if let Err(e) = &r {
            tracing::warn!("episode {id}: {e:#}");
            let _ = std::fs::remove_file(part);
        }
        job.state.send_modify(|s| {
            s.done = true;
            s.error = r.err().map(|_| "The podcast's own server did not deliver this episode.".into());
        });
    });
    j
}

async fn fetch(app: &Arc<App>, id: &str, job: &Job) -> Result<()> {
    let (url, ext): (String, String) =
        app.db.lock().query_row("SELECT url,ext FROM episodes WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let part = file(app, id, "part");
    let mut out = tokio::fs::File::create(&part).await?;
    let (mut got, mut total, mut failures) = (0u64, None::<u64>, 0);
    loop {
        let mut skip = 0;
        let step = async {
            // The final address again after a break, because it leads to the same version of the file.
            let from = job.state.borrow().from.clone();
            let mut req = app.podcasts.get(from.as_ref().map_or(url.as_str(), Url::as_str))?;
            if got > 0 {
                req = req.header(header::RANGE, format!("bytes={got}-"));
            }
            let r = req.send().await?.error_for_status()?;
            let len = if r.status() == StatusCode::PARTIAL_CONTENT { range_total(r.headers()) } else { r.content_length().filter(|n| *n > 0) };
            if got > 0 && (len != total || total.is_none()) {
                bail!("the file changed on its server");
            }
            if got > 0 && r.status() != StatusCode::PARTIAL_CONTENT {
                skip = got;
            }
            total = len;
            if len.unwrap_or(0) > MAX_EPISODE {
                bail!("too large");
            }
            let from = Some(r.url().clone());
            job.state.send_modify(|s| (s.total, s.from) = (len, from));
            let mut body = r.bytes_stream();
            while let Some(b) = body.next().await {
                let mut b = b?;
                let cut = skip.min(b.len() as u64);
                skip -= cut;
                let b = b.split_off(cut as usize);
                out.write_all(&b).await?;
                out.flush().await?;
                got += b.len() as u64;
                if got > MAX_EPISODE {
                    bail!("too large");
                }
                job.state.send_modify(|s| s.bytes = got);
            }
            if total.is_some_and(|t| t != got) {
                bail!("the connection ended early");
            }
            anyhow::Ok(())
        };
        let Err(e) = step.await else { break };
        failures += 1;
        let refused = e.downcast_ref::<reqwest::Error>().and_then(|e| e.status()).is_some_and(|s| s.is_client_error());
        // An address behind a redirect can expire, so go through the first one again.
        let expired = refused && job.state.borrow().from.is_some();
        job.state.send_modify(|s| s.from = s.from.take().filter(|_| !refused));
        if failures > 4 || (refused && !expired) || total.is_some_and(|t| got > t) {
            return Err(e);
        }
        tokio::time::sleep(Duration::from_secs(1 << failures)).await;
    }
    if got == 0 {
        bail!("the file is empty");
    }
    out.sync_all().await?;
    drop(out);
    let path = file(app, id, &ext);
    tokio::fs::rename(&part, &path).await?;
    let ms = tokio::task::spawn_blocking(move || length(&path)).await?;
    let c = app.db.lock();
    let known: i64 = c.query_row("SELECT duration_ms FROM episodes WHERE id=?", [id], |r| r.get(0))?;
    c.execute("UPDATE episodes SET size=?, used=?, duration_ms=CASE WHEN ?3>0 THEN ?3 ELSE duration_ms END WHERE id=?4", params![got as i64, now_ms(), ms, id])?;
    if ms > 0 && (ms - known).abs() > 1000 {
        c.execute("UPDATE podcasts SET rev=MAX(rev+1,?) WHERE id=(SELECT podcast_id FROM episodes WHERE id=?)", params![now_ms(), id])?;
    }
    Ok(())
}

fn length(path: &std::path::Path) -> i64 {
    use lofty::file::AudioFile;
    lofty::probe::Probe::open(path)
        .and_then(|p| p.guess_file_type().map_err(Into::into))
        .and_then(|p| p.read())
        .map_or(0, |f| f.properties().duration().as_millis() as i64)
}

fn range_total(h: &HeaderMap) -> Option<u64> {
    h.get(header::CONTENT_RANGE)?.to_str().ok()?.rsplit('/').next()?.parse().ok()
}

/// The size of an episode's file, fetching the start of it when needed.
async fn size(app: &Arc<App>, id: &str) -> Result<u64, ApiError> {
    if let Some((_, n)) = ready(app, id)? {
        return Ok(n as u64);
    }
    let mut rx = job(app, id).state.subscribe();
    let s = rx.wait_for(|s| s.done || s.total.is_some()).await?.clone();
    match (s.error, s.total) {
        (Some(e), _) => Err(failed(e)),
        (_, Some(t)) => Ok(t),
        _ => Ok(s.bytes),
    }
}

/// Sends an episode, also while it is still arriving.
pub async fn stream(app: &Arc<App>, id: &str, req: Request) -> Res<Response> {
    if let Some((path, _)) = ready(app, id)? {
        return Ok(ServeFile::new(path).try_call(req).await?.into_response());
    }
    let total = size(app, id).await?;
    let (partial, from, to) = match range(req.headers(), total) {
        Ok(r) => r,
        Err(refusal) => return Ok(*refusal),
    };
    let j = job(app, id);
    let now = j.state.borrow().clone();
    let mut body = None;
    // Players look at the end of a file first. Get such a part directly instead of waiting for all before it.
    if !now.done && from > now.bytes + (1 << 20)
        && let Some(url) = now.from
        && let Ok(r) = app.podcasts.get(url.as_str())?.header(header::RANGE, format!("bytes={from}-{to}")).send().await
        && r.status() == StatusCode::PARTIAL_CONTENT && range_total(r.headers()) == Some(total)
    {
        body = Some(Body::from_stream(r.bytes_stream()));
    }
    let body = match body {
        Some(b) => b,
        None => arriving(app, id, &j, from, to).await?,
    };
    let mime = mime_guess::from_path(format!("x.{}", ext(app, id)?)).first_or_octet_stream().to_string();
    part(&mime, body, partial, from, to, total)
}

/// Which bytes a request asks for: whether it named them, and the first and the last one. Or the answer that says no.
pub fn range(h: &HeaderMap, total: u64) -> Result<(bool, u64, u64), Box<Response>> {
    match h.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| wanted(v, total)) {
        Some(Some((from, to))) => Ok((true, from, to)),
        Some(None) => Err(Box::new((StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{total}"))]).into_response())),
        None => Ok((false, 0, total - 1)),
    }
}

pub fn part(mime: &str, body: Body, partial: bool, from: u64, to: u64, total: u64) -> Res<Response> {
    let mut res = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, to - from + 1);
    if partial {
        res = res.status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_RANGE, format!("bytes {from}-{to}/{total}"));
    }
    Ok(res.body(body)?)
}

fn ext(app: &App, id: &str) -> Result<String> {
    Ok(app.db.lock().query_row("SELECT ext FROM episodes WHERE id=?", [id], |r| r.get(0))?)
}

/// Reads one byte range. The outer value is empty when the header should be ignored, the inner one when it cannot be met.
#[allow(clippy::option_option)]
fn wanted(v: &str, total: u64) -> Option<Option<(u64, u64)>> {
    let (a, b) = v.strip_prefix("bytes=")?.split_once('-')?;
    let r = match (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
        (Ok(a), Ok(b)) if a <= b => (a, b.min(total.saturating_sub(1))),
        (Ok(a), Err(_)) if b.is_empty() => (a, total.saturating_sub(1)),
        (Err(_), Ok(n)) if a.is_empty() && n > 0 => (total.saturating_sub(n), total.saturating_sub(1)),
        _ => return None,
    };
    Some((r.0 < total).then_some(r))
}

async fn arriving(app: &Arc<App>, id: &str, j: &Job, from: u64, to: u64) -> Res<Body> {
    let mut f = match tokio::fs::File::open(file(app, id, "part")).await {
        Ok(f) => f,
        // It was completed a moment ago.
        Err(_) => tokio::fs::File::open(ready(app, id)?.ok_or_else(|| failed("This episode could not be read."))?.0).await?,
    };
    f.seek(std::io::SeekFrom::Start(from)).await?;
    let rx = j.state.subscribe();
    let parts = futures_util::stream::unfold((f, rx, from), move |(mut f, mut rx, at)| async move {
        if at > to {
            return None;
        }
        let r = async {
            let have = {
                let s = rx.wait_for(|s| s.bytes > at || s.done).await.map_err(std::io::Error::other)?;
                if s.bytes <= at {
                    return Err(std::io::Error::other("the episode did not arrive"));
                }
                s.bytes
            };
            let mut b = vec![0; (have.min(to + 1) - at).min(256 << 10) as usize];
            f.read_exact(&mut b).await?;
            Ok(Bytes::from(b))
        };
        match r.await {
            Ok(b) => {
                let next = at + b.len() as u64;
                Some((Ok(b), (f, rx, next)))
            }
            Err(e) => Some((Err(e), (f, rx, to + 1))),
        }
    });
    Ok(Body::from_stream(parts.fuse()))
}

/// The waveform, once the whole episode is here. Asks the app to try again when that takes long.
pub async fn waveform(app: &Arc<App>, id: &str) -> Res<Vec<u8>> {
    let wave = file(app, id, "wave");
    if let Ok(b) = tokio::fs::read(&wave).await {
        return Ok(b);
    }
    if ready(app, id)?.is_none() {
        let mut rx = job(app, id).state.subscribe();
        let _ = tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|s| s.done)).await;
    }
    let Some((path, _)) = ready(app, id)? else {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "This episode is still arriving.".into()));
    };
    let ms: i64 = app.db.lock().query_row("SELECT duration_ms FROM episodes WHERE id=?", [id], |r| r.get(0))?;
    let app = app.clone();
    let peaks = tokio::task::spawn_blocking(move || {
        let _one_at_a_time = app.wave_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(b) = std::fs::read(&wave) {
            return Ok(b);
        }
        let p = scan::measure(&path, ms)?.0;
        scan::write_atomic(&wave, &p)?;
        anyhow::Ok(p)
    });
    peaks.await?.map_err(|e| {
        tracing::warn!("waveform: {e:#}");
        failed("This file could not be read.")
    })
}

// ---- What the apps ask ----

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/podcasts", get(shows))
        .route("/podcasts/search", get(search))
        .route("/podcasts/open", post(open))
        .route("/podcasts/{id}", get(show))
        .route("/podcasts/{id}/follow", put(follow).delete(unfollow))
        .route("/podcasts/{id}/refresh", post(refresh_now))
        .route("/episodes/{id}", get(episode))
        .route("/episodes/{id}/size", get(episode_size))
        .route("/admin/podcasts", get(admin).put(admin_save))
}

/// A show's address can hold a personal key, so an episode is only for people who opened its show.
pub fn can_see(app: &App, u: &User, id: &str) -> Res<()> {
    let ok: bool = app.db.lock().query_row(
        "SELECT EXISTS(SELECT 1 FROM episodes e JOIN podcast_users p ON p.podcast_id=e.podcast_id WHERE e.id=? AND p.user_id=?)",
        params![id, u.id],
        |r| r.get(0),
    )?;
    if ok { Ok(()) } else { not_found() }
}

const SHOW: &str = "SELECT p.id,p.url,p.title,p.author,p.description,p.link,p.art,p.categories,p.explicit,p.rev,p.error,u.followed
   FROM podcasts p JOIN podcast_users u ON u.podcast_id=p.id AND u.user_id=?1";

fn show_json(r: &Row) -> rusqlite::Result<Value> {
    let s = |i| r.get::<_, String>(i);
    Ok(json!({"id": s(0)?, "url": s(1)?, "title": s(2)?, "author": s(3)?, "description": s(4)?, "link": s(5)?, "art": s(6)?,
        "categories": s(7)?.lines().collect::<Vec<_>>(), "explicit": r.get::<_, bool>(8)?, "rev": r.get::<_, i64>(9)?, "error": s(10)?,
        "followed": r.get::<_, i64>(11)?}))
}

/// Followed shows, and shows with a saved episode.
async fn shows(State(app): S, u: User) -> Res {
    let c = app.db.lock();
    let sql = format!(
        "{SHOW} WHERE u.followed>0 OR EXISTS(SELECT 1 FROM episodes e JOIN episode_likes l ON l.episode_id=e.id WHERE e.podcast_id=p.id AND l.user_id=?1)"
    );
    let v = c.prepare(&sql)?.query_map([u.id], show_json)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!(v)))
}

async fn show(State(app): S, u: User, Path(id): Path<String>) -> Res {
    let v = tokio::task::spawn_blocking(move || -> Result<Option<Value>> {
        let c = app.db.lock();
        let Some(mut show) = c.query_row(&format!("{SHOW} WHERE p.id=?2"), params![u.id, id], show_json).optional()? else { return Ok(None) };
        // The start of the notes is enough for lists. The rest comes with one episode.
        let episodes = c
            .prepare("SELECT id,title,description,published,duration_ms,ext,season,number,kind,explicit FROM episodes
                WHERE podcast_id=? AND gone=0 ORDER BY published DESC, rowid")?
            .query_map([&id], |r| {
                let notes: String = r.get(2)?;
                let chapters: Vec<_> = feed::chapters(&notes, r.get(4)?).into_iter().map(|(at, t)| json!({"startMs": at, "title": t})).collect();
                Ok(json!({"id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "chapters": chapters,
                    "summary": notes.chars().take(240).map(|c| if c == '\n' { ' ' } else { c }).collect::<String>(),
                    "published": r.get::<_, i64>(3)?, "durationMs": r.get::<_, i64>(4)?, "ext": r.get::<_, String>(5)?, "season": r.get::<_, i64>(6)?,
                    "number": r.get::<_, i64>(7)?, "kind": r.get::<_, String>(8)?, "explicit": r.get::<_, bool>(9)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        show["episodes"] = json!(episodes);
        Ok(Some(show))
    })
    .await??;
    v.map_or_else(not_found, |v| Ok(Json(v)))
}

async fn episode(State(app): S, u: User, Path(id): Path<String>) -> Res {
    can_see(&app, &u, &id)?;
    let d: String = app.db.lock().query_row("SELECT description FROM episodes WHERE id=?", [&id], |r| r.get(0))?;
    Ok(Json(json!({"description": d})))
}

/// Apps ask this before they play, because feeds often give a wrong size.
async fn episode_size(State(app): S, u: User, Path(id): Path<String>) -> Res {
    can_see(&app, &u, &id)?;
    Ok(Json(json!({"size": size(&app, &id).await?})))
}

#[derive(Deserialize)]
struct Search {
    q: String,
    #[serde(default)]
    country: String,
}

async fn search(State(app): S, _u: User, Query(q): Query<Search>) -> Res {
    if q.q.trim().is_empty() {
        return Ok(Json(json!([])));
    }
    let country = if q.country.len() == 2 && q.country.bytes().all(|b| b.is_ascii_alphabetic()) { q.country.to_uppercase() } else { "US".into() };
    let query = [("media", "podcast"), ("entity", "podcast"), ("limit", "50"), ("country", &country), ("term", q.q.trim())];
    let v = ask_directory(&app, "search", &query).await?;
    let text = |r: &Value, k: &str| r[k].as_str().unwrap_or_default().to_owned();
    let found: Vec<Value> = v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["feedUrl"].is_string())
        .map(|r| {
            let url = text(r, "feedUrl");
            json!({"id": hashed("show", &url), "url": url, "title": text(r, "collectionName"), "author": text(r, "artistName"), "image": text(r, "artworkUrl600"),
                "category": text(r, "primaryGenreName")})
        })
        .collect();
    Ok(Json(json!(found)))
}

#[derive(Deserialize)]
struct Open {
    url: String,
}

/// Reads a show so that its episodes can be seen before following it.
async fn open(State(app): S, u: User, Json(b): Json<Open>) -> Res {
    let url = feed_address(&app, &b.url).await?;
    let id = hashed("show", &url);
    let checked: Option<i64> = app.db.lock().query_row("SELECT checked FROM podcasts WHERE id=?", [&id], |r| r.get(0)).optional()?;
    if checked.is_none_or(|t| now_ms() - t > DAY / 24)
        && let Err(e) = refresh(&app, &url, false).await {
            tracing::warn!("podcast {url}: {e:#}");
            if checked.is_none() {
                return Err(failed("No podcast could be read at this address."));
            }
        }
    app.db.lock().execute(
        "INSERT INTO podcast_users VALUES(?1,?2,0,?3) ON CONFLICT(user_id,podcast_id) DO UPDATE SET opened=?3",
        params![u.id, id, now_ms()],
    )?;
    Ok(Json(json!({"id": id})))
}

fn set_followed(app: &App, u: &User, id: &str, at: i64) -> Res<StatusCode> {
    let n = app.db.lock().execute(
        "UPDATE podcast_users SET followed=?1, opened=?2 WHERE user_id=?3 AND podcast_id=?4",
        params![at, now_ms(), u.id, id],
    )?;
    if n == 0 {
        return not_found();
    }
    app.hub.user_changed(u.id);
    Ok(StatusCode::NO_CONTENT)
}

async fn follow(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    set_followed(&app, &u, &id, now_ms())
}

async fn unfollow(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    set_followed(&app, &u, &id, 0)
}

async fn refresh_now(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    let row: Option<(String, i64)> = app
        .db
        .lock()
        .query_row(
            "SELECT url,checked FROM podcasts p JOIN podcast_users u ON u.podcast_id=p.id WHERE u.user_id=? AND p.id=?",
            params![u.id, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((url, checked)) = row else { return not_found() };
    if now_ms() - checked < 5000 {
        return Ok(StatusCode::NO_CONTENT);
    }
    match refresh(&app, &url, true).await {
        Ok(true) => app.hub.library_changed(),
        Ok(false) => {}
        Err(e) => {
            tracing::warn!("podcast {url}: {e:#}");
            return Err(failed("The feed could not be read."));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Saves or removes an episode in "Your Episodes".
pub fn set_liked(app: &App, u: &User, id: &str, on: bool) -> Res<()> {
    let n = if on {
        can_see(app, u, id)?;
        app.db.lock().execute("INSERT OR IGNORE INTO episode_likes VALUES(?,?,?)", params![u.id, id, now_ms()])?
    } else {
        app.db.lock().execute("DELETE FROM episode_likes WHERE user_id=? AND episode_id=?", params![u.id, id])?
    };
    if n > 0 {
        app.hub.user_changed(u.id);
    }
    Ok(())
}

/// Shows by listening time, for the statistics.
pub fn stats(app: &App, user: i64, from: i64) -> Result<Value> {
    let c = app.db.lock();
    let shows = c
        .prepare("SELECT s.id,s.title,s.art,COUNT(CASE WHEN p.ms>=30000 THEN 1 END),SUM(p.ms) t FROM episode_plays p
            JOIN episodes e ON e.id=p.episode_id JOIN podcasts s ON s.id=e.podcast_id
            WHERE p.user_id=? AND p.at>=? GROUP BY s.id ORDER BY t DESC LIMIT 50")?
        .query_map(params![user, from], |r| {
            Ok(json!({"key": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "art": r.get::<_, String>(2)?,
                "plays": r.get::<_, i64>(3)?, "ms": r.get::<_, i64>(4)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(shows))
}

async fn admin(State(app): S, u: User) -> Res {
    u.must_be_admin()?;
    let (shows, episodes, bytes): (i64, i64, i64) = app.db.lock().query_row(
        "SELECT (SELECT COUNT(DISTINCT podcast_id) FROM podcast_users WHERE followed>0), COUNT(*), COALESCE(SUM(size),0) FROM episodes WHERE size>0",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(Json(json!({"shows": shows, "episodes": episodes, "bytes": bytes, "directory": app.db.setting("podcast_directory").is_some_and(|d| d != "off"),
        "refreshMinutes": number(&app, "podcast_refresh_minutes", 60), "keepDays": number(&app, "podcast_keep_days", 14),
        "homeNetwork": app.podcasts.home.load(Ordering::Relaxed)})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    directory: Option<bool>,
    /// Another service that answers like the Apple directory.
    directory_url: Option<String>,
    refresh_minutes: Option<i64>,
    keep_days: Option<i64>,
    home_network: Option<bool>,
}

async fn admin_save(State(app): S, u: User, Json(b): Json<Settings>) -> Res<StatusCode> {
    u.must_be_admin()?;
    if b.refresh_minutes.is_some_and(|m| !(5..=10_080).contains(&m)) || b.keep_days.is_some_and(|d| !(1..=3650).contains(&d)) {
        return bad("Choose at least 5 minutes between checks, and at least one day to keep episodes.");
    }
    let mut set = vec![];
    set.extend(b.directory.map(|on| ("podcast_directory", if on { String::new() } else { "off".into() })));
    set.extend(b.directory_url.map(|u| ("podcast_directory", u.trim_end_matches('/').to_owned())));
    set.extend(b.refresh_minutes.map(|m| ("podcast_refresh_minutes", m.to_string())));
    set.extend(b.keep_days.map(|d| ("podcast_keep_days", d.to_string())));
    if let Some(on) = b.home_network {
        set.push(("podcast_home", if on { "1".into() } else { "0".into() }));
        app.podcasts.home.store(on, Ordering::Relaxed);
    }
    for (k, v) in set {
        app.db.set_setting(k, &v).context("save settings")?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_addresses_are_not_public() {
        for ip in ["127.0.0.1", "10.0.0.8", "192.168.1.1", "169.254.169.254", "100.100.1.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:10.0.0.1", "64:ff9b::a00:1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("93.184.216.34".parse().unwrap()) && is_public("2606:4700::1111".parse().unwrap()));
        for url in ["http://127.0.0.1/", "http://[::1]:80/", "http://2130706433/", "file:///etc/passwd"] {
            assert!(check_url(&Url::parse(url).unwrap(), false).is_err(), "{url}");
        }
    }

    #[test]
    fn ranges() {
        assert_eq!(wanted("bytes=0-9", 100), Some(Some((0, 9))));
        assert_eq!(wanted("bytes=90-", 100), Some(Some((90, 99))));
        assert_eq!(wanted("bytes=-10", 100), Some(Some((90, 99))));
        assert_eq!(wanted("bytes=5-1000", 100), Some(Some((5, 99))));
        assert_eq!(wanted("bytes=100-", 100), Some(None));
        assert_eq!(wanted("bytes=0-1,5-6", 100), None);
    }
}
