//! Fills in what files lack: covers, years and genres of albums, pictures of artists, and lyrics.
//!
//! Only names of albums, artists and songs leave the server, and only while the administrator allows it.
//! Tags in the files always win, and the files are never changed.

use crate::{App, db::next_rev, now_ms, scan};
use anyhow::{Context, Result};
use reqwest::{Client, StatusCode, Url};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const RETRY_AFTER_MS: i64 = 30 * 86_400_000;
const MAX_DOWNLOAD: usize = 25 << 20;
/// After this many failures in a row, a site gets no more requests until the next pass.
const GIVE_UP_AFTER: u32 = 3;
/// How often to ask a busy site. MusicBrainz can turn away four of five requests for hours, whoever asks.
const TRIES: u32 = 15;
/// Someone is waiting for lyrics.
const TRIES_FOR_LYRICS: u32 = 3;
/// How long to wait after the first, second and every later pass with failures.
const RETRIES: [(u64, &str); 3] = [(900, "15 minutes"), (3600, "an hour"), (86_400, "a day")];

const MUSICBRAINZ: &str = "MusicBrainz";
const COVERS: &str = "The Cover Art Archive";
const WIKIMEDIA: &str = "Wikimedia";
const LRCLIB: &str = "LRCLIB";

pub struct Sites {
    pub musicbrainz: String,
    pub covers: String,
    pub wikidata: String,
    pub commons: String,
    pub lyrics: String,
    /// MusicBrainz allows one request a second.
    pub pause: Duration,
}

impl Default for Sites {
    fn default() -> Self {
        Self {
            musicbrainz: "https://musicbrainz.org/ws/2".into(),
            covers: "https://coverartarchive.org".into(),
            wikidata: "https://www.wikidata.org/wiki/Special:EntityData".into(),
            commons: "https://commons.wikimedia.org/wiki/Special:FilePath".into(),
            lyrics: "https://lrclib.net/api".into(),
            pause: Duration::from_millis(1100),
        }
    }
}

#[derive(Clone, Default, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub left: usize,
    /// One problem per line, in words for the administrator.
    pub error: String,
}

/// A request that failed. The rest of the lookup goes on without it.
#[derive(Debug)]
struct Failure {
    site: &'static str,
    /// Reads on from the name of the site.
    reason: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} {}.", self.site, self.reason)
    }
}

impl std::error::Error for Failure {}

struct Trouble {
    in_a_row: u32,
    reason: String,
}

pub struct Lookup {
    http: Client,
    sites: Sites,
    /// Woken after every scan.
    pub wake: tokio::sync::Notify,
    last: tokio::sync::Mutex<Option<Instant>>,
    status: Mutex<Status>,
    /// What went wrong, by site.
    trouble: Mutex<BTreeMap<&'static str, Trouble>>,
}

impl Lookup {
    #[allow(deprecated)] // the ring provider builds on every system we target
    pub fn new(sites: Sites) -> Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = Client::builder()
            // MusicBrainz and Wikimedia ask for an address where they can reach the makers, and may refuse requests without.
            .user_agent(concat!("Sonora/", env!("CARGO_PKG_VERSION"), " ( https://github.com/dekiller82/sonora )"))
            .tls_backend_preconfigured(tls())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self { http, sites, wake: Default::default(), last: Default::default(), status: Default::default(), trouble: Default::default() })
    }

    /// `None` means that the site does not have it. An error means that it is worth asking again later.
    async fn get(&self, site: &'static str, url: Url) -> Result<Option<Vec<u8>>> {
        self.check(site)?;
        self.note(site, self.fetch(url, if site == LRCLIB { TRIES_FOR_LYRICS } else { TRIES }).await)
    }

    async fn json(&self, site: &'static str, url: Url) -> Result<Option<Value>> {
        let Some(b) = self.get(site, url).await? else { return Ok(None) };
        self.note(site, serde_json::from_slice(&b).map(Some).map_err(|_| "sent an answer that Sonora could not read".into()))
    }

    /// Fails when the site has been given up for this pass. Lyrics are asked for by listeners, so those always get a try.
    fn check(&self, site: &'static str) -> Result<(), Failure> {
        match self.trouble.lock().unwrap().get(site) {
            Some(t) if t.in_a_row >= GIVE_UP_AFTER && site != LRCLIB => Err(Failure { site, reason: t.reason.clone() }),
            _ => Ok(()),
        }
    }

    /// Remembers how a request went, for the page and for `check`.
    fn note<T>(&self, site: &'static str, r: Result<T, String>) -> Result<T> {
        let mut trouble = self.trouble.lock().unwrap();
        match r {
            Ok(v) => {
                if site == LRCLIB {
                    trouble.remove(site);
                } else if let Some(t) = trouble.get_mut(site) {
                    t.in_a_row = 0;
                }
                Ok(v)
            }
            Err(reason) => {
                let t = trouble.entry(site).or_insert(Trouble { in_a_row: 0, reason: String::new() });
                t.in_a_row += 1;
                t.reason.clone_from(&reason);
                let f = Failure { site, reason };
                tracing::warn!("lookup: {f}");
                Err(f.into())
            }
        }
    }

    async fn fetch(&self, url: Url, tries: u32) -> Result<Option<Vec<u8>>, String> {
        let mut n = 0;
        loop {
            n += 1;
            let mut r = self.http.get(url.clone()).send().await.map_err(in_words)?;
            match r.status() {
                StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST => return Ok(None),
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS if n < tries => {
                    let asked = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(0);
                    let own = self.sites.pause * if n < 6 { 2 } else { 5 };
                    tokio::time::sleep(own.max(Duration::from_secs(asked.min(30)))).await;
                    continue;
                }
                s @ (StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS) => return Err(format!("is overloaded or limits requests (error {})", s.as_u16())),
                s @ (StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) => return Err(format!("refused the request (error {})", s.as_u16())),
                s if !s.is_success() => return Err(format!("answered with error {}", s.as_u16())),
                _ => {}
            }
            let mut body = Vec::new();
            while let Some(part) = r.chunk().await.map_err(in_words)? {
                body.extend_from_slice(&part);
                if body.len() > MAX_DOWNLOAD {
                    return Ok(None);
                }
            }
            return Ok(Some(body));
        }
    }

    async fn musicbrainz(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
        let mut last = self.last.lock().await;
        self.check(MUSICBRAINZ)?;
        if let Some(t) = *last {
            tokio::time::sleep_until(t + self.sites.pause).await;
        }
        let url = Url::parse_with_params(&format!("{}/{path}", self.sites.musicbrainz), query.iter().chain(&[("fmt", "json")]))?;
        let r = self.json(MUSICBRAINZ, url).await;
        *last = Some(Instant::now());
        r
    }

    async fn find_album(&self, artist: &str, album: &str) -> Result<Option<Album>> {
        let q = format!("releasegroup:{} AND artist:{}", quoted(&bare(album)), quoted(artist));
        let found = self.musicbrainz("release-group", &[("query", &q), ("limit", "10")]).await?;
        Ok(found.and_then(|v| pick_album(&v, artist, album)))
    }

    async fn artist_picture(&self, mbid: &str) -> Result<Option<Vec<u8>>> {
        let Some(a) = self.musicbrainz(&format!("artist/{mbid}"), &[("inc", "url-rels")]).await? else { return Ok(None) };
        let item = a["relations"].as_array().into_iter().flatten().find(|r| r["type"] == "wikidata");
        let Some(q) = item.and_then(|r| r["url"]["resource"].as_str()).and_then(|u| u.rsplit('/').next()) else { return Ok(None) };
        if !q.starts_with('Q') || !q[1..].bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        let Some(e) = self.json(WIKIMEDIA, Url::parse(&format!("{}/{q}.json", self.sites.wikidata))?).await? else { return Ok(None) };
        let Some(file) = e["entities"][q]["claims"]["P18"][0]["mainsnak"]["datavalue"]["value"].as_str() else { return Ok(None) };
        let mut url = Url::parse_with_params(&self.sites.commons, [("width", "960")])?;
        url.path_segments_mut().ok().context("address")?.push(file);
        self.get(WIKIMEDIA, url).await
    }
}

/// Says why a request failed. Reads on from the name of the site.
fn in_words(e: reqwest::Error) -> String {
    let (mut all, mut cause) = (String::new(), std::error::Error::source(&e));
    let mut last = e.to_string();
    while let Some(c) = cause {
        last = c.to_string();
        all = format!("{all}{last}; ");
        cause = c.source();
    }
    if all.contains("certificate") {
        format!("could not be trusted, because its certificate did not pass the check. A virus scanner or network filter that reads secure traffic can cause this ({last})")
    } else if all.contains("dns error") {
        format!("was not found on the network. Check the internet connection, and any ad or DNS blocker ({last})")
    } else if e.is_timeout() {
        "did not answer in time".into()
    } else if e.is_connect() {
        format!("could not be reached ({last})")
    } else {
        format!("broke off the connection ({last})")
    }
}

#[allow(deprecated)] // the ring provider builds on every system we target
fn tls() -> rustls::ClientConfig {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()
}

struct Album {
    mbid: String,
    artist_mbid: String,
    year: i64,
    genre: String,
}

/// Puts text in quotes for the search language.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The album name without additions such as "(Deluxe Edition)" or "[Remastered 2011]".
fn bare(s: &str) -> String {
    let extra = ["deluxe", "remaster", "edition", "expanded", "anniversary", "bonus", "version", "explicit", "disc ", "cd"];
    let mut s = s.trim();
    while let (Some(open), true) = (s.rfind(['(', '[']), s.ends_with([')', ']'])) {
        let inside = s[open..].to_lowercase();
        if open == 0 || !extra.iter().any(|e| inside.contains(e)) {
            break;
        }
        s = s[..open].trim_end();
    }
    s.to_owned()
}

fn plain(s: &str) -> String {
    let s: String = s.to_lowercase().replace('&', "and").chars().filter(|c| c.is_alphanumeric()).collect();
    s.strip_prefix("the").filter(|r| !r.is_empty()).map(str::to_owned).unwrap_or(s)
}

/// Takes a result only when both names match, because a wrong cover is worse than none.
fn pick_album(v: &Value, artist: &str, album: &str) -> Option<Album> {
    let (want_album, want_artist) = (plain(&bare(album)), plain(artist));
    if want_album.is_empty() || want_artist.is_empty() {
        return None;
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let groups = v["release-groups"].as_array()?;
    let fits = |g: &&Value| {
        let credit = g["artist-credit"].as_array().cloned().unwrap_or_default();
        let whole: String = credit.iter().map(|c| text(&c["name"]) + &text(&c["joinphrase"])).collect();
        plain(&bare(&text(&g["title"]))) == want_album
            && (plain(&whole) == want_artist || credit.iter().any(|c| plain(&text(&c["name"])) == want_artist || plain(&text(&c["artist"]["name"])) == want_artist))
    };
    // A studio album before a single or a live record with the same name.
    let rank = |g: &&Value| (g["primary-type"] != "Album", g["secondary-types"].as_array().is_some_and(|s| !s.is_empty()));
    let g = groups.iter().filter(fits).min_by_key(rank)?;
    let credit = g["artist-credit"].as_array()?;
    let who = credit.iter().find(|c| plain(&text(&c["name"])) == want_artist || plain(&text(&c["artist"]["name"])) == want_artist);
    let tag = g["tags"].as_array().into_iter().flatten().filter(|t| t["count"].as_i64() > Some(0)).max_by_key(|t| t["count"].as_i64());
    let genre = tag.map(|t| text(&t["name"])).unwrap_or_default();
    Some(Album {
        mbid: text(&g["id"]),
        artist_mbid: who.map(|c| text(&c["artist"]["id"])).unwrap_or_default(),
        year: g["first-release-date"].as_str().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok()).unwrap_or(0),
        genre: genre.split(' ').map(capital).collect::<Vec<_>>().join(" "),
    })
}

fn capital(w: &str) -> String {
    let mut c = w.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

pub fn enabled(app: &App) -> bool {
    app.db.setting("lookup").as_deref() == Some("1")
}

pub fn status(app: &App) -> Status {
    let mut s = app.lookup.status.lock().unwrap().clone();
    let sites = app.lookup.trouble.lock().unwrap();
    let lines = sites.iter().map(|(site, t)| format!("{site} {}.", t.reason));
    s.error = lines.chain((!s.error.is_empty()).then(|| s.error.clone())).collect::<Vec<_>>().join("\n");
    Status { enabled: enabled(app), ..s }
}

/// Runs for as long as the server does.
pub async fn run(app: Arc<App>) {
    let mut failed = 0;
    loop {
        let mut wait = Duration::from_secs(86_400);
        if enabled(&app) {
            let stopped = pass(&app).await.err().map(|e| {
                tracing::warn!("lookup stopped: {e:#}");
                format!("The lookup stopped because of a problem on this server: {e:#}.\n")
            });
            let mut error = String::new();
            if stopped.is_some() || app.lookup.trouble.lock().unwrap().keys().any(|s| *s != LRCLIB) {
                let (secs, text) = RETRIES[failed.min(RETRIES.len() - 1)];
                wait = Duration::from_secs(secs);
                error = format!("{}Trying again in {text}.", stopped.unwrap_or_default());
                failed += 1;
            } else {
                failed = 0;
            }
            *app.lookup.status.lock().unwrap() = Status { error, ..Default::default() };
        }
        tokio::select! { _ = app.lookup.wake.notified() => {}, _ = tokio::time::sleep(wait) => {} }
    }
}

/// Passes over a failed request, which `Lookup::note` has kept for the page. Other errors end the lookup.
fn skip_failure<T: Default>(r: Result<T>) -> Result<T> {
    r.or_else(|e| if e.is::<Failure>() { Ok(T::default()) } else { Err(e) })
}

pub async fn pass(app: &Arc<App>) -> Result<()> {
    app.lookup.trouble.lock().unwrap().retain(|site, _| *site == LRCLIB);
    app.lookup.status.lock().unwrap().error.clear();
    apply(app)?;
    let albums: Vec<(String, String)> = {
        let c = app.db.lock();
        c.prepare(
            "SELECT DISTINCT t.album_artist,t.album FROM tracks t JOIN libraries l ON l.id=t.library_id
             WHERE l.kind='music' AND t.missing=0 AND t.album<>'' AND t.album_artist<>'Unknown artist' AND (t.art='' OR t.year=0 OR t.genre='')
             AND NOT EXISTS(SELECT 1 FROM lookups k WHERE k.kind='album' AND k.artist=t.album_artist AND k.album=t.album AND k.at<>0 AND (k.mbid<>'' OR k.at>?))",
        )?
        .query_map([now_ms() - RETRY_AFTER_MS], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?
    };
    // One album says which of several artists with the same name this is.
    let artists: Vec<(String, String)> = {
        let c = app.db.lock();
        c.prepare(
            "SELECT t.album_artist,MIN(t.album) FROM tracks t JOIN libraries l ON l.id=t.library_id
             WHERE l.kind='music' AND t.missing=0 AND t.album<>'' AND t.album_artist NOT IN ('Unknown artist','Various Artists')
             AND NOT EXISTS(SELECT 1 FROM lookups k WHERE k.kind='artist' AND k.artist=t.album_artist AND (k.art<>'' OR k.at>?))
             GROUP BY t.album_artist",
        )?
        .query_map([now_ms() - RETRY_AFTER_MS], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut left = albums.len() + artists.len();
    let mut shown = Instant::now();
    for (artist, album) in &albums {
        app.lookup.status.lock().unwrap().left = left;
        if !enabled(app) {
            return Ok(());
        }
        skip_failure(look_up_album(app, artist, album).await)?;
        left -= 1;
        // Show results as they come, but do not make apps refresh every second.
        if shown.elapsed() > Duration::from_secs(20) {
            apply(app)?;
            shown = Instant::now();
        }
    }
    apply(app)?;
    let mut pictures = 0;
    for (artist, album) in &artists {
        app.lookup.status.lock().unwrap().left = left;
        if !enabled(app) {
            break;
        }
        pictures += skip_failure(look_up_artist(app, artist, album).await)? as usize;
        left -= 1;
        if pictures > 0 && shown.elapsed() > Duration::from_secs(20) {
            announce(app)?;
            (pictures, shown) = (0, Instant::now());
        }
    }
    if pictures > 0 { announce(app) } else { Ok(()) }
}

fn announce(app: &App) -> Result<()> {
    next_rev(&app.db.lock())?;
    app.hub.library_changed();
    Ok(())
}

async fn look_up_album(app: &Arc<App>, artist: &str, album: &str) -> Result<String> {
    let found = app.lookup.find_album(artist, album).await?;
    let (mut art, mut at) = (String::new(), now_ms());
    if let Some(a) = &found {
        let url = Url::parse(&format!("{}/release-group/{}/front-1200", app.lookup.sites.covers, a.mbid))?;
        match app.lookup.get(COVERS, url).await {
            Ok(b) => art = b.map(|b| scan::save_art(app, &b)).unwrap_or_default(),
            Err(_) => at = 0, // keeps the year and genre, and asks for the cover again in the next pass
        }
    }
    let a = found.unwrap_or(Album { mbid: String::new(), artist_mbid: String::new(), year: 0, genre: String::new() });
    app.db.lock().execute(
        "INSERT OR REPLACE INTO lookups VALUES('album',?,?,?,?,?,?,?,?)",
        params![artist, album, a.mbid, a.artist_mbid, art, a.year, a.genre, at],
    )?;
    Ok(a.artist_mbid)
}

/// Returns true when there is a new picture.
async fn look_up_artist(app: &Arc<App>, artist: &str, album: &str) -> Result<bool> {
    let known: Option<String> = app
        .db
        .lock()
        .query_row("SELECT artist_mbid FROM lookups WHERE kind='album' AND artist=? ORDER BY artist_mbid='' LIMIT 1", [artist], |r| r.get(0))
        .optional()?;
    let mbid = match known {
        Some(id) => id,
        None => look_up_album(app, artist, album).await?,
    };
    let art = match mbid.is_empty() {
        true => String::new(),
        false => app.lookup.artist_picture(&mbid).await?.map(|b| scan::save_art(app, &b)).unwrap_or_default(),
    };
    app.db.lock().execute(
        "INSERT OR REPLACE INTO lookups VALUES('artist',?1,'',?2,?2,?3,0,'',?4)",
        params![artist, mbid, art, now_ms()],
    )?;
    Ok(!art.is_empty())
}

/// Copies results to tracks that lack them. Runs after every scan, because a changed file is read afresh.
fn apply(app: &App) -> Result<()> {
    let mut c = app.db.lock();
    let tx = c.transaction()?;
    let rev = next_rev(&tx)?;
    let n = tx.execute(
        "UPDATE tracks SET art=IIF(tracks.art='',k.art,tracks.art), year=IIF(tracks.year=0,k.year,tracks.year),
           genre=IIF(tracks.genre='',k.genre,tracks.genre), rev=?
         FROM lookups k WHERE k.kind='album' AND k.artist=tracks.album_artist AND k.album=tracks.album AND tracks.missing=0
           AND ((tracks.art='' AND k.art<>'') OR (tracks.year=0 AND k.year<>0) OR (tracks.genre='' AND k.genre<>''))",
        [rev],
    )?;
    if n > 0 {
        tx.commit()?;
        drop(c);
        app.hub.library_changed();
    }
    Ok(())
}

// ---- Lyrics ----

/// Lyrics of a track, or an empty text. Lines may start with a time, such as `[01:23.45]`.
pub async fn lyrics(app: &Arc<App>, id: &str) -> Result<String> {
    let row = app
        .db
        .lock()
        .query_row(
            "SELECT t.title,t.artist,t.album,t.duration_ms,t.mtime,l.kind,y.text,y.at,y.mtime FROM tracks t
             JOIN libraries l ON l.id=t.library_id LEFT JOIN lyrics y ON y.track_id=t.id WHERE t.id=?",
            [id],
            |r| {
                let stored: Option<(String, i64, i64)> = r.get::<_, Option<String>>(6)?.map(|t| Ok::<_, rusqlite::Error>((t, r.get(7)?, r.get(8)?))).transpose()?;
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?, stored))
            },
        )
        .optional()?;
    let Some((title, artist, album, ms, mtime, kind, stored)) = row else { return Ok(String::new()) };
    let Some((path, ..)) = scan::track_path(app, id)? else { return Ok(String::new()) };
    let local = tokio::task::spawn_blocking(move || local_lyrics(&path)).await?;
    if !local.is_empty() {
        return Ok(local);
    }
    if let Some((text, at, old)) = stored
        && old == mtime
        && (!text.is_empty() || at > now_ms() - RETRY_AFTER_MS)
    {
        return Ok(text);
    }
    if kind != "music" || !enabled(app) || artist == "Unknown artist" {
        return Ok(String::new());
    }
    let secs = (ms / 1000).to_string();
    let url = Url::parse_with_params(
        &format!("{}/get", app.lookup.sites.lyrics),
        [("track_name", &title), ("artist_name", &artist), ("album_name", &album), ("duration", &secs)],
    )?;
    let found = app.lookup.json(LRCLIB, url).await?.unwrap_or_default();
    let text = ["syncedLyrics", "plainLyrics"].iter().filter_map(|k| found[k].as_str()).find(|t| !t.trim().is_empty()).unwrap_or_default().to_owned();
    app.db.lock().execute("INSERT OR REPLACE INTO lyrics VALUES(?,?,?,?)", params![id, mtime, text, now_ms()])?;
    Ok(text)
}

fn local_lyrics(track: &Path) -> String {
    if let Some(t) = ["lrc", "txt"].iter().find_map(|e| std::fs::read_to_string(track.with_extension(e)).ok()).filter(|t| t.len() < 200_000) {
        return t.trim_start_matches('\u{feff}').to_owned();
    }
    scan::embedded_lyrics(track).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Query, http::StatusCode as Code, routing::get};
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn additions_are_ignored_but_real_names_are_kept() {
        assert_eq!(bare("Copper (Deluxe Edition) [2011 Remaster]"), "Copper");
        assert_eq!(bare("(What's the Story) Morning Glory?"), "(What's the Story) Morning Glory?");
        assert_eq!(bare("Live (At Home)"), "Live (At Home)");
        assert_eq!(plain("The Rhythm & Blues!"), plain("Rhythm and Blues"));
    }

    fn group(id: &str, title: &str, artist: &str, kind: &str) -> Value {
        json!({"id": id, "title": title, "primary-type": kind, "first-release-date": "1999-05-01", "tags": [{"count": 2, "name": "trip hop"}, {"count": 0, "name": "bad"}],
            "artist-credit": [{"name": artist, "artist": {"id": "a1", "name": artist}}]})
    }

    #[test]
    fn only_matching_albums_are_taken() {
        let v = json!({"release-groups": [group("x", "Copper", "Someone Else", "Album"), group("s", "Copper", "Mira Voss", "Single"), group("y", "Copper", "Mira Voss", "Album")]});
        let a = pick_album(&v, "Mira Voss", "Copper (Deluxe Edition)").unwrap();
        assert_eq!((a.mbid.as_str(), a.year, a.genre.as_str(), a.artist_mbid.as_str()), ("y", 1999, "Trip Hop", "a1"));
        assert!(pick_album(&v, "Mira Voss", "Silver").is_none());
    }

    fn png(shade: u8) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 4, image::Rgb([shade; 3])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A stand-in for the sites on the internet.
    async fn fake_sites() -> Sites {
        let r = Router::new()
            .route("/mb/release-group", get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q["fmt"], "json");
                Json(json!({"release-groups": if q["query"].contains("Copper") { vec![group("rg", "Copper", "Mira Voss", "Album")] } else { vec![] }}))
            }))
            .route("/mb/artist/a1", get(|| async { Json(json!({"relations": [{"type": "wikidata", "url": {"resource": "https://www.wikidata.org/wiki/Q42"}}]})) }))
            .route("/caa/release-group/rg/front-1200", get(|| async { png(10) }))
            .route("/wd/Q42.json", get(|| async { Json(json!({"entities": {"Q42": {"claims": {"P18": [{"mainsnak": {"datavalue": {"value": "Mira Voss live.jpg"}}}]}}}})) }))
            .route("/commons/{file}", get(|axum::extract::Path(f): axum::extract::Path<String>| async move { assert_eq!(f, "Mira Voss live.jpg"); png(200) }))
            .route("/lrc/get", get(|Query(q): Query<HashMap<String, String>>| async move {
                if q["track_name"] == "Wire" { Ok(Json(json!({"plainLyrics": "la", "syncedLyrics": "[00:01.00]la"}))) } else { Err(Code::NOT_FOUND) }
            }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, r).await });
        let at = |p: &str| format!("{base}/{p}");
        Sites { musicbrainz: at("mb"), covers: at("caa"), wikidata: at("wd"), commons: at("commons"), lyrics: at("lrc"), pause: Duration::from_millis(1) }
    }

    async fn app_with(sites: Sites, tracks: &[(&str, &str, &str, &str)]) -> (std::path::PathBuf, Arc<App>) {
        let dir = std::env::temp_dir().join(format!("sonora-lookup-{}", crate::random_hex(6)));
        std::fs::create_dir_all(dir.join("art")).unwrap();
        let (app, _rx) = App::new(dir.clone(), 0, sites).unwrap();
        let c = app.db.lock();
        c.execute("INSERT INTO libraries VALUES(1,'Music',?,'music')", [dir.to_string_lossy()]).unwrap();
        for (id, title, album, genre) in tracks {
            c.execute(
                "INSERT INTO tracks VALUES(?1,1,?1,1,1,?2,'Mira Voss',?3,'Mira Voss',1,1,0,?4,40000,'flac',44100,16,2,0,1,NULL,NULL,NULL,'[]','',0,0,1)",
                params![id, title, album, genre],
            )
            .unwrap();
        }
        drop(c);
        app.db.set_setting("lookup", "1").unwrap();
        (dir, app)
    }

    #[tokio::test]
    async fn gaps_are_filled_and_tags_are_kept() {
        let (dir, app) = app_with(fake_sites().await, &[("t1", "Wire", "Copper", ""), ("t2", "Static", "Copper", "Folk"), ("t3", "Other", "Unheard", "")]).await;
        pass(&app).await.unwrap();
        let row = |id: &str| app.db.lock().query_row("SELECT art,year,genre FROM tracks WHERE id=?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).unwrap();
        let (t1, t2) = (row("t1"), row("t2"));
        assert_eq!((t1.1, t1.2.as_str(), t2.2.as_str()), (1999, "Trip Hop", "Folk"));
        assert!(dir.join("art").join(&t1.0).is_file() && t1.0 == t2.0);
        assert_eq!(row("t3"), (String::new(), 0, String::new()));
        let face: String = app.db.lock().query_row("SELECT art FROM lookups WHERE kind='artist' AND artist='Mira Voss'", [], |r| r.get(0)).unwrap();
        assert!(!face.is_empty() && face != t1.0);
        assert_eq!(lyrics(&app, "t1").await.unwrap(), "[00:01.00]la");
        assert_eq!(lyrics(&app, "t2").await.unwrap(), "");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_busy_site_is_asked_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        // Turns away nine of ten requests.
        let r = Router::new().route("/x", get(|| async { if ASKED.fetch_add(1, Ordering::Relaxed) % 10 == 9 { Ok("ok") } else { Err(Code::SERVICE_UNAVAILABLE) } }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/x", l.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(l, r).await });
        let lookup = Lookup::new(Sites { pause: Duration::from_millis(1), ..Default::default() }).unwrap();
        assert_eq!(lookup.get(MUSICBRAINZ, url.clone()).await.unwrap().unwrap(), b"ok");
        assert_eq!(lookup.get(LRCLIB, url).await.unwrap_err().to_string(), "LRCLIB is overloaded or limits requests (error 503).");
    }

    #[tokio::test]
    async fn one_broken_site_does_not_stop_the_rest() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let broken = Router::new().route("/release-group/{id}/{size}", get(|| async { ASKED.fetch_add(1, Ordering::Relaxed); Code::FORBIDDEN }));
        let any = Router::new().route("/release-group", get(|Query(q): Query<HashMap<String, String>>| async move {
            let title = q["query"].split('"').nth(1).unwrap().to_owned();
            Json(json!({"release-groups": [group(&title, &title, "Mira Voss", "Album")]}))
        }));
        let mut sites = fake_sites().await;
        for (r, site) in [(broken, &mut sites.covers), (any, &mut sites.musicbrainz)] {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            *site = format!("http://{}", l.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(l, r).await });
        }
        let lyrics_site = std::mem::replace(&mut sites.lyrics, "http://127.0.0.1:1".into());
        let good_covers = fake_sites().await.covers;
        let (dir, mut app) = app_with(sites, &[("t1", "Wire", "A", ""), ("t2", "Wire", "B", ""), ("t3", "Wire", "C", ""), ("t4", "Wire", "D", ""), ("t5", "Wire", "rg", "")]).await;
        pass(&app).await.unwrap();
        // Every album got its year, and the broken site was left alone after three tries.
        let count = |app: &App, what: &str| app.db.lock().query_row(&format!("SELECT COUNT(*) FROM tracks WHERE {what}"), [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((count(&app, "year=1999"), count(&app, "art<>''"), ASKED.load(Ordering::Relaxed)), (5, 0, 3));
        assert_eq!(status(&app).error, "The Cover Art Archive refused the request (error 403).");
        assert!(lyrics(&app, "t1").await.is_err());
        assert!(status(&app).error.starts_with("LRCLIB could not be reached ("), "{}", status(&app).error);
        // The next pass asks for the missing covers again.
        let lookup = &mut Arc::get_mut(&mut app).unwrap().lookup;
        (lookup.sites.covers, lookup.sites.lyrics) = (good_covers, lyrics_site);
        pass(&app).await.unwrap();
        assert_eq!(count(&app, "art<>''"), 1);
        assert_eq!(lyrics(&app, "t1").await.unwrap(), "[00:01.00]la");
        assert_eq!(status(&app).error, "");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
