use crate::{App, away, backup, db::next_rev, door, hub::Device, lookup, now_ms, invite, network, podcasts, random_hex, scan, small, together, update};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header, request::Parts};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::services::ServeFile;

pub type S = State<Arc<App>>;
pub type Res<T = Json<Value>> = Result<T, ApiError>;

pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        tracing::error!("request failed: {:#}", e.into());
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong on the server. See its log.".into())
    }
}

pub fn bad<T>(msg: &str) -> Res<T> {
    Err(ApiError(StatusCode::BAD_REQUEST, msg.into()))
}

pub fn not_found<T>() -> Res<T> {
    Err(ApiError(StatusCode::NOT_FOUND, "Not found.".into()))
}

/// Requests with a password wait for their turn, so they must not take much memory.
fn small_body() -> DefaultBodyLimit {
    DefaultBodyLimit::max(16 << 10)
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/server", get(server_info))
        .route("/setup", post(setup).layer(small_body()))
        .route("/login", post(login).layer(small_body()))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/me/password", put(change_password).layer(small_body()))
        .route("/library", get(library))
        .route("/tracks/{id}/stream", get(stream))
        .route("/tracks/{id}/file", get(whole_file))
        .route("/tracks/{id}/small", get(small_size))
        .route("/tracks/{id}/link", post(link))
        .route("/tracks/{id}/waveform", get(waveform))
        .route("/tracks/{id}/lyrics", get(lyrics))
        .route("/tracks/{id}/like", put(like).delete(unlike))
        .route("/art/{id}", get(art))
        .route("/user-data", get(user_data))
        .route("/me/spot", post(keeps_spot))
        .route("/playlists", post(create_playlist))
        .route("/playlists/{id}", put(save_playlist).delete(delete_playlist))
        .route("/plays", post(add_plays))
        .route("/progress", put(save_progress))
        .route("/stats", get(stats))
        .route("/heard", get(heard))
        .route("/connect", get(connect))
        .route("/admin/status", get(admin_status))
        .route("/admin/settings", put(admin_settings))
        .route("/admin/scan", post(admin_scan))
        .route("/admin/browse", get(admin_browse))
        .route("/admin/libraries", get(admin_libraries).post(add_library))
        .route("/admin/libraries/{id}", delete(remove_library))
        .route("/admin/users", get(admin_users).post(add_user))
        .route("/admin/users/{id}", put(edit_user).delete(remove_user))
        .merge(update::routes())
        .merge(invite::routes())
        .merge(podcasts::routes())
        .merge(backup::routes())
        .merge(crate::unused::routes())
        .merge(together::routes())
        .layer(CompressionLayer::new().compress_when(
            // Sound is compressed already, and apps need to know the size of what they download.
            DefaultPredicate::new().and(NotForContentType::const_new("audio/")).and(NotForContentType::const_new("video/")).and(NotForContentType::const_new(backup::MIME)),
        ));
    Router::new()
        .route("/", get(|| async { ([(header::CONTENT_SECURITY_POLICY, "default-src 'self' 'unsafe-inline'; frame-ancestors 'none'")], Html(include_str!("web/index.html"))) }))
        .nest("/api/v1", api)
        .layer(axum::middleware::from_fn(door::guard))
        .with_state(app)
}

// ---- Accounts ----

pub struct User {
    pub id: i64,
    name: String,
    admin: bool,
    all: bool,
    epoch: i64,
    pub token_hash: String,
}

pub fn hash_token(t: &str) -> String {
    hex::encode(Sha256::digest(t.as_bytes()))
}

impl FromRequestParts<Arc<App>> for User {
    type Rejection = ApiError;
    async fn from_request_parts(p: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let denied = || ApiError(StatusCode::UNAUTHORIZED, "Please sign in again.".into());
        let token = p.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        let h = hash_token(token.ok_or_else(denied)?);
        let c = app.db.lock();
        let (user, seen) = c
            .query_row(
                "SELECT u.id,u.name,u.admin,u.all_libraries,u.epoch,s.seen FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=?",
                [&h],
                |r| {
                    let u = User { id: r.get(0)?, name: r.get(1)?, admin: r.get(2)?, all: r.get(3)?, epoch: r.get(4)?, token_hash: h.clone() };
                    Ok((u, r.get::<_, i64>(5)?))
                },
            )
            .optional()?
            .ok_or_else(denied)?;
        if now_ms() - seen > 3_600_000 {
            c.execute("UPDATE sessions SET seen=? WHERE token_hash=?", params![now_ms(), user.token_hash])?;
        }
        Ok(user)
    }
}

impl User {
    pub fn must_be_admin(&self) -> Res<()> {
        if self.admin { Ok(()) } else { Err(ApiError(StatusCode::FORBIDDEN, "Only an administrator can do this.".into())) }
    }
}

pub struct Admin(pub User);

impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = ApiError;
    async fn from_request_parts(p: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let u = User::from_request_parts(p, app).await?;
        u.must_be_admin()?;
        Ok(Admin(u))
    }
}

pub fn new_session(c: &Connection, user: i64, device: &str) -> rusqlite::Result<String> {
    let token = random_hex(32);
    let device: String = device.chars().take(80).collect();
    c.execute("INSERT INTO sessions VALUES(?,?,?,?,?)", params![hash_token(&token), user, device, now_ms(), now_ms()])?;
    Ok(token)
}

/// What an app gets when it signs in. Browsers only need the token.
pub fn signed_in(c: &Connection, user: i64, device: &str) -> rusqlite::Result<Value> {
    let token = new_session(c, user, device)?;
    let door = away::new_door(c, &hash_token(&token))?;
    let name: String = c.query_row("SELECT name FROM users WHERE id=?", [user], |r| r.get(0))?;
    Ok(json!({"token": token, "username": name, "door": door}))
}

fn has_users(c: &Connection) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))
}

pub fn server_name(app: &App) -> String {
    app.db.setting("name").unwrap_or_else(|| "Sonora".into())
}

async fn server_info(State(app): S) -> Res {
    let ready = has_users(&app.db.lock())?;
    Ok(Json(json!({
        "id": app.db.setting("server_id"),
        "name": server_name(&app),
        "version": env!("CARGO_PKG_VERSION"),
        "setupRequired": !ready,
    })))
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
    #[serde(default)]
    device: String,
    /// Set by apps, which can also connect from elsewhere.
    #[serde(default)]
    app: bool,
    #[serde(default)]
    server_name: String,
}

pub fn on_home_network(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local() || (v.octets()[0] == 100 && v.octets()[1] & 0xc0 == 64),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

async fn setup(State(app): S, peer: Option<Extension<ConnectInfo<door::Peer>>>, h: HeaderMap, Json(b): Json<Login>) -> Res {
    // A web page can point its own name at this computer, but cannot change what the browser calls it.
    let named = h.get(header::HOST).and_then(|h| h.to_str().ok()).is_some_and(|h| {
        let host = h.rsplit_once(':').filter(|(_, p)| p.parse::<u16>().is_ok()).map_or(h, |(h, _)| h);
        host != "localhost" && host.trim_matches(['[', ']']).parse::<IpAddr>().is_err()
    });
    if peer.as_ref().is_some_and(|p| !p.0.0.encrypted) && named {
        return Err(ApiError(StatusCode::FORBIDDEN, "Open http://localhost:4747 on the server's computer to set it up.".into()));
    }
    if !peer.is_some_and(|p| on_home_network(p.0.0.addr.ip())) {
        return Err(ApiError(StatusCode::FORBIDDEN, "Set up the server from the same network it runs on.".into()));
    }
    let name = b.username.trim().to_owned();
    if name.is_empty() {
        return bad("Choose a user name.");
    }
    let done = || ApiError(StatusCode::CONFLICT, "This server is already set up. Sign in instead.".into());
    if has_users(&app.db.lock())? {
        return Err(done());
    }
    let hash = app.logins.hash_password(b.password).await?;
    let token = {
        let mut c = app.db.lock();
        let tx = c.transaction()?;
        if has_users(&tx)? {
            return Err(done());
        }
        tx.execute("INSERT INTO users(name,pass,admin,created) VALUES(?,?,1,?)", params![name, hash, now_ms()])?;
        let id = tx.last_insert_rowid();
        let t = if b.app { signed_in(&tx, id, &b.device)? } else { json!({"token": new_session(&tx, id, &b.device)?}) };
        tx.commit()?;
        t
    };
    if !b.server_name.trim().is_empty() {
        app.db.set_setting("name", b.server_name.trim())?;
    }
    Ok(Json(token))
}

async fn login(State(app): S, ConnectInfo(peer): ConnectInfo<door::Peer>, Json(b): Json<Login>) -> Res {
    let (from, name) = (peer.addr.ip().to_canonical(), b.username.trim());
    app.logins.attempt(from, name)?;
    let row: Option<(i64, String)> =
        app.db.lock().query_row("SELECT id,pass FROM users WHERE name=?", [name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let (id, stored) = row.unzip();
    let ok = app.logins.password_ok(b.password, stored).await?;
    let Some(id) = id.filter(|_| ok) else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "Wrong user name or password.".into()));
    };
    app.logins.succeeded(from, name);
    let c = app.db.lock();
    Ok(Json(if b.app { signed_in(&c, id, &b.device)? } else { json!({"token": new_session(&c, id, &b.device)?}) }))
}

async fn logout(State(app): S, u: User) -> Res<StatusCode> {
    app.db.lock().execute("DELETE FROM sessions WHERE token_hash=?", [&u.token_hash])?;
    app.hub.drop_user(u.id); // the other devices come back by themselves
    Ok(StatusCode::NO_CONTENT)
}

async fn me(u: User) -> Json<Value> {
    Json(json!({"id": u.id, "name": u.name, "admin": u.admin}))
}

/// Asks a signed-in person for their password again.
pub async fn own_password(app: &App, u: &User, password: String) -> Res<bool> {
    let stored = app.db.lock().query_row("SELECT pass FROM users WHERE id=?", [u.id], |r| r.get(0))?;
    app.logins.attempt(&u.token_hash, &u.name)?;
    let ok = app.logins.password_ok(password, Some(stored)).await?;
    if ok {
        app.logins.succeeded(&u.token_hash, &u.name);
    }
    Ok(ok)
}

#[derive(Deserialize)]
struct NewPassword {
    old: String,
    new: String,
}

async fn change_password(State(app): S, u: User, Json(b): Json<NewPassword>) -> Res<StatusCode> {
    if !own_password(&app, &u, b.old).await? {
        return bad("The current password is not right.");
    }
    let hash = app.logins.hash_password(b.new).await?;
    let c = app.db.lock();
    c.execute("UPDATE users SET pass=? WHERE id=?", params![hash, u.id])?;
    c.execute("DELETE FROM sessions WHERE user_id=? AND token_hash<>?", params![u.id, u.token_hash])?;
    c.execute("DELETE FROM recovery WHERE user_id=?", [u.id])?;
    app.invites.drop_user(u.id);
    app.hub.drop_user(u.id);
    Ok(StatusCode::NO_CONTENT)
}

// ---- Library ----

/// SQL condition for the libraries a user may see. `?1` is the user id.
pub const VISIBLE: &str = "(t.library_id IN (SELECT id FROM libraries WHERE (SELECT all_libraries FROM users WHERE id=?1)=1)
  OR t.library_id IN (SELECT library_id FROM library_access WHERE user_id=?1))";

fn can_see(app: &App, u: &User, track: &str) -> Res<()> {
    if podcasts::is_episode(track) {
        return podcasts::can_see(app, u, track);
    }
    let ok: bool = app.db.lock().query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM tracks t WHERE t.id=?2 AND {VISIBLE})"),
        params![u.id, track],
        |r| r.get(0),
    )?;
    if ok { Ok(()) } else { not_found() }
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: i64,
    #[serde(default)]
    epoch: i64,
}

fn track_json(r: &Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?, "library": r.get::<_, i64>(1)?, "title": r.get::<_, String>(2)?,
        "artist": r.get::<_, String>(3)?, "album": r.get::<_, String>(4)?, "albumArtist": r.get::<_, String>(5)?,
        "trackNo": r.get::<_, i64>(6)?, "discNo": r.get::<_, i64>(7)?, "year": r.get::<_, i64>(8)?,
        "genre": r.get::<_, String>(9)?, "durationMs": r.get::<_, i64>(10)?, "codec": r.get::<_, String>(11)?,
        "sampleRate": r.get::<_, i64>(12)?, "bitDepth": r.get::<_, i64>(13)?, "channels": r.get::<_, i64>(14)?,
        "bitrate": r.get::<_, i64>(15)?, "lossless": r.get::<_, bool>(16)?, "gain": r.get::<_, Option<f64>>(17)?,
        "albumGain": r.get::<_, Option<f64>>(18)?, "art": r.get::<_, String>(19)?, "added": r.get::<_, i64>(20)?,
        "size": r.get::<_, i64>(21)?, "ext": ext_of(&r.get::<_, String>(22)?), "peak": r.get::<_, Option<f64>>(23)?,
        "chapters": serde_json::from_str::<Value>(&r.get::<_, String>(24)?).unwrap_or_default(),
        "bpm": r.get::<_, Option<f64>>(25)?, "musicalKey": r.get::<_, Option<String>>(26)?.unwrap_or_default(),
    }))
}

fn ext_of(p: &str) -> String {
    std::path::Path::new(p).extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

/// Everything that changed after `since`. A new `epoch` means the client must start over.
async fn library(State(app): S, u: User, Query(q): Query<Since>) -> Res {
    let body = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let full = q.epoch != u.epoch || q.since == 0;
        let since = if full { 0 } else { q.since };
        let mut c = app.db.lock();
        let c = c.transaction()?;
        let rev: i64 = c.query_row("SELECT COALESCE((SELECT CAST(v AS INTEGER) FROM settings WHERE k='rev'),0)", [], |r| r.get(0))?;
        let libs = c
            .prepare("SELECT id,name,kind FROM libraries l WHERE ?2 OR id IN (SELECT library_id FROM library_access WHERE user_id=?1)")?
            .query_map(params![u.id, u.all], |r| {
                Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let tracks = c
            .prepare(&format!(
                "SELECT id,library_id,title,artist,album,album_artist,track_no,disc_no,year,genre,duration_ms,codec,sample_rate,bit_depth,
                 channels,bitrate,lossless,gain,album_gain,art,added,size,relpath,peak,
                 COALESCE((SELECT chapters FROM tracklists WHERE track_id=t.id),chapters),
                 (SELECT bpm FROM tempos WHERE track_id=t.id),(SELECT key FROM tempos WHERE track_id=t.id) FROM tracks t WHERE rev>?2 AND missing=0 AND {VISIBLE}"
            ))?
            .query_map(params![u.id, since], track_json)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let removed = if full {
            vec![]
        } else {
            c.prepare(&format!("SELECT id FROM tracks t WHERE rev>?2 AND missing=1 AND {VISIBLE}"))?
                .query_map(params![u.id, since], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?
        };
        let artists = c
            .prepare(&format!(
                "SELECT k.artist,k.art FROM lookups k WHERE k.kind='artist' AND k.art<>''
                 AND EXISTS(SELECT 1 FROM tracks t WHERE t.album_artist=k.artist AND t.missing=0 AND {VISIBLE})"
            ))?
            .query_map([u.id], |r| Ok(json!({"name": r.get::<_, String>(0)?, "art": r.get::<_, String>(1)?})))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"full": full, "rev": rev, "epoch": u.epoch, "libraries": libs, "artists": artists, "tracks": tracks, "removed": removed}))
    })
    .await??;
    Ok(Json(body))
}

#[derive(Deserialize)]
struct Signed {
    exp: Option<i64>,
    sig: Option<String>,
    /// Asks for a small copy with this many kilobits per second.
    kbps: Option<u32>,
}

fn sign(app: &App, id: &str, exp: i64) -> String {
    // HMAC-SHA256 with a 32-byte key.
    let pad = |b: u8| {
        let mut p = [b; 64];
        p.iter_mut().zip(app.link_key).for_each(|(p, k)| *p ^= k);
        p
    };
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(format!("{id}\n{exp}")).finalize();
    hex::encode(Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize())
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// Makes a link that plays one track without signing in, for speakers that fetch audio themselves.
async fn link(State(app): S, u: User, Path(id): Path<String>) -> Res {
    can_see(&app, &u, &id)?;
    let exp = now_ms() + 12 * 3_600_000;
    Ok(Json(json!({"path": format!("/api/v1/tracks/{id}/stream?exp={exp}&sig={}", sign(&app, &id, exp))})))
}

/// Sends the original file, untouched, with support for seeking.
async fn stream(State(app): S, Path(id): Path<String>, Query(q): Query<Signed>, req: Request) -> Res<Response> {
    let (mut parts, body) = req.into_parts();
    match (q.exp, q.sig) {
        (Some(exp), Some(sig)) if exp > now_ms() && same(&sig, &sign(&app, &id, exp)) => {}
        _ => {
            let u = User::from_request_parts(&mut parts, &app).await?;
            can_see(&app, &u, &id)?;
        }
    }
    let req = Request::from_parts(parts, body);
    let mut res = if podcasts::is_episode(&id) {
        podcasts::stream(&app, &id, req).await?
    } else if let Some(kbps) = q.kbps {
        let Some(copy) = small::copy(&app, &id, kbps).await? else { return not_found() };
        let total = copy.plan.size();
        match podcasts::range(req.headers(), total) {
            Ok((partial, from, to)) => podcasts::part("audio/ogg", copy.read(from, to), partial, from, to, total)?,
            Err(refusal) => *refusal,
        }
    } else {
        let Some((path, ..)) = scan::track_path(&app, &id)? else { return not_found() };
        ServeFile::new(path).try_call(req).await?.into_response()
    };
    res.headers_mut().insert(header::CACHE_CONTROL, "private, max-age=86400, no-transform".parse()?);
    Ok(res)
}

/// Whether a person may save songs as files. Administrators always may.
fn may_save(c: &rusqlite::Connection, user: i64) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=?1 AND (u.admin OR EXISTS(SELECT 1 FROM file_savers f WHERE f.user_id=u.id)))", [user], |r| r.get(0))
}

/// The original file, for people who may keep it outside the app.
async fn whole_file(app: S, u: User, id: Path<String>, req: Request) -> Res<Response> {
    if !may_save(&app.0.db.lock(), u.id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "An administrator of this server has to allow you to save files.".into()));
    }
    stream(app, id, Query(Signed { exp: None, sig: None, kbps: None }), req).await
}

/// Tells how the small copy of a song is laid out, so that an app can start at any second of it.
async fn small_size(State(app): S, u: User, Path(id): Path<String>, Query(q): Query<Signed>) -> Res {
    can_see(&app, &u, &id)?;
    let Some(small::Copy { plan, .. }) = small::copy(&app, &id, q.kbps.unwrap_or(160)).await? else { return not_found() };
    Ok(Json(json!({"size": plan.size(), "head": hex::encode(&plan.head), "page": plan.page()})))
}

async fn waveform(State(app): S, u: User, Path(id): Path<String>) -> Res<Response> {
    can_see(&app, &u, &id)?;
    // Apps replace waveforms of an earlier version.
    let head = [(header::CONTENT_TYPE.as_str(), "application/octet-stream".to_owned()), ("x-waveform", scan::WAVE_VERSION.to_string())];
    if podcasts::is_episode(&id) {
        return Ok((head, podcasts::waveform(&app, &id).await?).into_response());
    }
    match tokio::task::spawn_blocking(move || scan::waveform(&app, &id)).await? {
        Ok(p) => Ok((head, p).into_response()),
        Err(e) => {
            tracing::warn!("waveform: {e:#}");
            Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "This file could not be read.".into()))
        }
    }
}

#[derive(Deserialize)]
struct Size {
    size: Option<u32>,
}

/// Lyrics as text. Lines may start with a time, such as `[01:23.45]`.
async fn lyrics(State(app): S, u: User, Path(id): Path<String>) -> Res {
    can_see(&app, &u, &id)?;
    Ok(Json(json!({"text": lookup::lyrics(&app, &id).await?})))
}

async fn art(State(app): S, _u: User, Path(id): Path<String>, Query(q): Query<Size>, headers: HeaderMap) -> Res<Response> {
    if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return not_found();
    }
    if headers.get(header::IF_NONE_MATCH).is_some() {
        return Ok(StatusCode::NOT_MODIFIED.into_response()); // the id is a hash of the picture
    }
    let orig = app.dir.join("art").join(&id);
    let bytes = match q.size {
        None => tokio::fs::read(&orig).await.ok(),
        Some(s) => {
            let s = [128u32, 320, 640, 1200].into_iter().find(|x| *x >= s).unwrap_or(1200);
            let small = app.dir.join("art").join(format!("{id}-{s}"));
            match tokio::fs::read(&small).await {
                Ok(b) => Some(b),
                Err(_) => tokio::task::spawn_blocking(move || shrink(&orig, &small, s)).await?.ok(),
            }
        }
    };
    let Some(bytes) = bytes else { return not_found() };
    let mime = image::guess_format(&bytes).map_or("application/octet-stream", |f| f.to_mime_type());
    Ok(([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "private, max-age=31536000, immutable"), (header::ETAG, "\"1\"")], bytes)
        .into_response())
}

fn shrink(orig: &std::path::Path, small: &std::path::Path, size: u32) -> anyhow::Result<Vec<u8>> {
    let bytes = std::fs::read(orig)?;
    let img = image::load_from_memory(&bytes)?;
    if img.width().max(img.height()) <= size {
        return Ok(bytes);
    }
    let mut out = Vec::new();
    let img = img.resize(size, size, image::imageops::FilterType::Triangle).to_rgb8();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88).encode_image(&img)?;
    scan::write_atomic(small, &out)?;
    Ok(out)
}

// ---- Likes, playlists, history ----

async fn like(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    if podcasts::is_episode(&id) {
        podcasts::set_liked(&app, &u, &id, true)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    can_see(&app, &u, &id)?;
    let n = app.db.lock().execute("INSERT OR IGNORE INTO likes VALUES(?,?,?)", params![u.id, id, now_ms()])?;
    if n > 0 {
        app.hub.user_changed(u.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn unlike(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    if podcasts::is_episode(&id) {
        podcasts::set_liked(&app, &u, &id, false)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let n = app.db.lock().execute("DELETE FROM likes WHERE user_id=? AND track_id=?", params![u.id, id])?;
    if n > 0 {
        app.hub.user_changed(u.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Likes, playlists and listening positions in one request, so an app can start quickly.
async fn user_data(State(app): S, u: User) -> Res {
    let (away, spot, other) = (away::on(&app), away::here(&app), away::tailscale(&app));
    let together = together::on(&app);
    let c = app.db.lock();
    // Only for apps. A browser has no use for it.
    let spot = spot.filter(|_| c.query_row("SELECT 1 FROM doors WHERE token_hash=?", [&u.token_hash], |_| Ok(())).is_ok());
    let likes = c
        .prepare("SELECT track_id,at FROM likes WHERE user_id=?1 UNION ALL SELECT episode_id,at FROM episode_likes WHERE user_id=?1 ORDER BY 2 DESC")?
        .query_map([u.id], |r| Ok(json!({"track": r.get::<_, String>(0)?, "at": r.get::<_, i64>(1)?})))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let progress = c
        .prepare("SELECT track_id,position_ms,at,0 FROM progress WHERE user_id=?1 UNION ALL SELECT episode_id,position_ms,at,played FROM episode_progress WHERE user_id=?1")?
        .query_map([u.id], |r| {
            Ok(json!({"track": r.get::<_, String>(0)?, "positionMs": r.get::<_, i64>(1)?, "at": r.get::<_, i64>(2)?, "played": r.get::<_, bool>(3)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items = c.prepare(&format!(
        "SELECT i.track_id,i.pos FROM playlist_items i JOIN tracks t ON t.id=i.track_id WHERE i.playlist_id=?2 AND {VISIBLE}
         UNION ALL SELECT '{ELSEWHERE}'||key,pos FROM playlist_elsewhere WHERE playlist_id=?2 ORDER BY 2"
    ))?;
    let mut playlists = vec![];
    let mut q = c.prepare(
        "SELECT p.id,p.name,p.public,p.updated,p.user_id=?1,o.name FROM playlists p JOIN users o ON o.id=p.user_id
         WHERE p.user_id=?1 OR p.public>0 ORDER BY p.updated DESC",
    )?;
    let mut rows = q.query([u.id])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let items = items.query_map(params![u.id, id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        let tracks: Vec<_> = items.iter().filter(|i| !i.starts_with(ELSEWHERE)).collect();
        playlists.push(json!({"id": id, "name": r.get::<_, String>(1)?, "sharing": r.get::<_, i64>(2)?, "updated": r.get::<_, i64>(3)?,
            "mine": r.get::<_, bool>(4)?, "owner": r.get::<_, String>(5)?, "tracks": tracks, "items": items}));
    }
    Ok(Json(json!({"mixedPlaylists": true, "together": together::for_user(&c, together, u.id)?, "saveFiles": may_save(&c, u.id)?, "away": away, "spot": spot, "other": other, "likes": likes, "playlists": playlists, "progress": progress})))
}

#[derive(Deserialize)]
struct Keeps {
    id: String,
}

/// An app says that it keeps where the server is, for when it is elsewhere.
async fn keeps_spot(State(app): S, u: User, Json(b): Json<Keeps>) -> Res<StatusCode> {
    away::knows(&app, &u.token_hash, b.id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Marks a song that is not on this server, before its key.
const ELSEWHERE: &str = "key:";

#[derive(Deserialize)]
struct PlaylistBody {
    name: Option<String>,
    /// 0 keeps it private, 1 shows it to everyone on this server, and 2 lets them change it too.
    sharing: Option<u8>,
    tracks: Option<Vec<String>>,
    /// The same with songs from other servers in between. It is used instead of `tracks`.
    items: Option<Vec<String>>,
}

fn write_playlist(app: &App, u: &User, id: &str, b: PlaylistBody) -> Res<()> {
    if b.name.as_ref().is_some_and(|n| n.trim().is_empty()) {
        return bad("Give the playlist a name.");
    }
    let mut c = app.db.lock();
    let tx = c.transaction()?;
    let found: Option<(bool, i64)> =
        tx.query_row("SELECT user_id=?1,public FROM playlists WHERE id=?2", params![u.id, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    // Others may change the songs of an open playlist, but not its name or who sees it.
    let shared = match found {
        Some((true, s)) => s > 0 || b.sharing.is_some_and(|s| s > 0),
        Some((false, 2)) if b.name.is_none() && b.sharing.is_none() => true,
        _ => return not_found(),
    };
    tx.execute(
        "UPDATE playlists SET name=COALESCE(?,name), public=COALESCE(?,public), updated=? WHERE id=?",
        params![b.name.map(|n| n.trim().to_owned()), b.sharing.map(|s| s.min(2)), now_ms(), id],
    )?;
    let items = match (b.items, b.tracks) {
        (Some(i), _) => Some(i),
        // An older app does not know about songs from elsewhere, so they are kept at the end.
        (None, Some(mut t)) => {
            let mut q = tx.prepare("SELECT ?2||key FROM playlist_elsewhere WHERE playlist_id=?1 ORDER BY pos")?;
            for k in q.query_map(params![id, ELSEWHERE], |r| r.get(0))? {
                t.push(k?);
            }
            Some(t)
        }
        _ => None,
    };
    if let Some(tracks) = items {
        // Songs that this person cannot see are not in the new list, so they are kept at the end.
        let hidden: Vec<String> = tx
            .prepare(&format!(
                "SELECT i.track_id FROM playlist_items i JOIN tracks t ON t.id=i.track_id WHERE i.playlist_id=?2 AND NOT ({VISIBLE} AND t.missing=0) ORDER BY i.pos"
            ))?
            .query_map(params![u.id, id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        tx.execute("DELETE FROM playlist_items WHERE playlist_id=?", [id])?;
        tx.execute("DELETE FROM playlist_elsewhere WHERE playlist_id=?", [id])?;
        let mut ins = tx.prepare(&format!(
            "INSERT INTO playlist_items SELECT ?2,?3,t.id FROM tracks t WHERE t.id=?4 AND {VISIBLE}"
        ))?;
        for (i, t) in tracks.iter().enumerate() {
            if let Some(key) = t.strip_prefix(ELSEWHERE) {
                if key.len() > 2000 {
                    return bad("The name of a song is too long.");
                }
                tx.execute("INSERT INTO playlist_elsewhere VALUES(?,?,?)", params![id, i as i64, key])?;
                continue;
            }
            if ins.execute(params![u.id, id, i as i64, t])? == 0 {
                return bad("The playlist has a track that is not on this server.");
            }
        }
        for (i, t) in hidden.iter().filter(|t| !tracks.contains(t)).enumerate() {
            tx.execute("INSERT INTO playlist_items VALUES(?,?,?)", params![id, (tracks.len() + i) as i64, t])?;
        }
    }
    tx.commit()?;
    if shared { app.hub.library_changed() } else { app.hub.user_changed(u.id) }
    Ok(())
}

async fn create_playlist(State(app): S, u: User, Json(b): Json<PlaylistBody>) -> Res {
    let id = random_hex(12);
    app.db.lock().execute("INSERT INTO playlists VALUES(?,?,'New playlist',0,?)", params![id, u.id, now_ms()])?;
    if let Err(e) = write_playlist(&app, &u, &id, b) {
        app.db.lock().execute("DELETE FROM playlists WHERE id=?", [&id])?;
        return Err(e);
    }
    Ok(Json(json!({"id": id})))
}

async fn save_playlist(State(app): S, u: User, Path(id): Path<String>, Json(b): Json<PlaylistBody>) -> Res<StatusCode> {
    write_playlist(&app, &u, &id, b)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_playlist(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    let shared: Option<bool> =
        app.db.lock().query_row("DELETE FROM playlists WHERE id=? AND user_id=? RETURNING public>0", params![id, u.id], |r| r.get(0)).optional()?;
    match shared {
        None => return not_found(),
        Some(true) => app.hub.library_changed(),
        Some(false) => app.hub.user_changed(u.id),
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Play {
    /// Made by the app, so a play that is sent twice counts once.
    id: String,
    track: String,
    at: i64,
    ms: i64,
    #[serde(default)]
    device: String,
}

/// Takes a batch, because apps keep plays while offline and send them later.
async fn add_plays(State(app): S, u: User, Json(plays): Json<Vec<Play>>) -> Res<StatusCode> {
    let mut c = app.db.lock();
    let tx = c.transaction()?;
    for p in plays {
        if podcasts::is_episode(&p.track) {
            tx.execute(
                "INSERT OR IGNORE INTO episode_plays SELECT ?2,?1,id,?4,?5,?6 FROM episodes WHERE id=?3",
                params![u.id, p.id, p.track, p.at.min(now_ms()), p.ms.clamp(0, 86_400_000), p.device],
            )?;
            continue;
        }
        tx.execute(
            &format!("INSERT OR IGNORE INTO plays SELECT ?2,?1,t.id,?4,?5,?6 FROM tracks t WHERE t.id=?3 AND {VISIBLE}"),
            params![u.id, p.id, p.track, p.at.min(now_ms()), p.ms.clamp(0, 86_400_000), p.device],
        )?;
    }
    tx.commit()?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    track: String,
    position_ms: i64,
    at: i64,
    #[serde(default)]
    played: bool,
}

async fn save_progress(State(app): S, u: User, Json(p): Json<Progress>) -> Res<StatusCode> {
    can_see(&app, &u, &p.track)?;
    if podcasts::is_episode(&p.track) {
        app.db.lock().execute(
            "INSERT INTO episode_progress VALUES(?1,?2,?3,?4,?5) ON CONFLICT(user_id,episode_id) DO UPDATE SET position_ms=?3, at=?4, played=?5 WHERE at<?4",
            params![u.id, p.track, p.position_ms.max(0), p.at.min(now_ms()), p.played],
        )?;
        return Ok(StatusCode::NO_CONTENT);
    }
    // The newest position wins, also when an offline device reports late.
    app.db.lock().execute(
        "INSERT INTO progress VALUES(?1,?2,?3,?4) ON CONFLICT(user_id,track_id) DO UPDATE SET position_ms=?3, at=?4 WHERE at<?4",
        params![u.id, p.track, p.position_ms.max(0), p.at.min(now_ms())],
    )?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct StatsQuery {
    #[serde(default)]
    from: i64,
    /// Minutes to add to UTC, so days match the listener's clock.
    #[serde(default)]
    offset: i64,
}

async fn stats(State(app): S, u: User, Query(q): Query<StatsQuery>) -> Res {
    let shows = podcasts::stats(&app, u.id, q.from)?;
    let c = app.db.lock();
    let total = c.query_row(
        "SELECT COALESCE(SUM(ms),0), COUNT(CASE WHEN ms>=30000 THEN 1 END), COUNT(DISTINCT track_id) FROM plays WHERE user_id=? AND at>=?",
        params![u.id, q.from],
        |r| Ok(json!({"ms": r.get::<_, i64>(0)?, "plays": r.get::<_, i64>(1)?, "tracks": r.get::<_, i64>(2)?})),
    )?;
    let list = |sql: &str| -> rusqlite::Result<Vec<Value>> {
        c.prepare(sql)?
            .query_map(params![u.id, q.from, q.offset * 60_000], |r| {
                Ok(json!({"key": r.get::<_, rusqlite::types::Value>(0).map(|v| match v {
                    rusqlite::types::Value::Integer(i) => json!(i),
                    rusqlite::types::Value::Text(s) => json!(s),
                    _ => Value::Null,
                })?, "plays": r.get::<_, i64>(1)?, "ms": r.get::<_, i64>(2)?}))
            })?
            .collect()
    };
    let top = |key: &str| {
        list(&format!(
            "SELECT {key}, COUNT(CASE WHEN p.ms>=30000 THEN 1 END) n, SUM(p.ms) FROM plays p JOIN tracks t ON t.id=p.track_id
             WHERE p.user_id=?1 AND p.at>=?2 AND ?3 IS NOT NULL GROUP BY 1 ORDER BY n DESC, 3 DESC LIMIT 50"
        ))
    };
    let by = |key: &str| {
        list(&format!(
            "SELECT {key}, COUNT(CASE WHEN ms>=30000 THEN 1 END), SUM(ms) FROM plays WHERE user_id=?1 AND at>=?2 GROUP BY 1 ORDER BY 1"
        ))
    };
    let history = c
        .prepare("SELECT track_id,at,ms,device FROM plays WHERE user_id=? AND at>=? ORDER BY at DESC LIMIT 200")?
        .query_map(params![u.id, q.from], |r| {
            Ok(json!({"track": r.get::<_, String>(0)?, "at": r.get::<_, i64>(1)?, "ms": r.get::<_, i64>(2)?, "device": r.get::<_, String>(3)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!({
        "total": total, "topTracks": top("t.id")?, "topArtists": top("t.artist")?, "topAlbums": top("t.album_artist||char(31)||t.album")?,
        "topGenres": top("t.genre")?, "days": by("(at+?3)/86400000")?, "hours": by("((at+?3)/3600000)%24")?, "history": history, "topShows": shows,
    })))
}

/// Plays per track, for the mixes that apps make.
async fn heard(State(app): S, u: User) -> Res {
    let c = app.db.lock();
    let rows = c
        .prepare(
            "SELECT track_id,COUNT(CASE WHEN ms>=30000 THEN 1 END),COUNT(CASE WHEN ms>=30000 AND at>=?2 THEN 1 END),MAX(at)
             FROM plays WHERE user_id=?1 GROUP BY track_id",
        )?
        .query_map(params![u.id, now_ms() - 30 * 86_400_000], |r| {
            Ok(json!({"track": r.get::<_, String>(0)?, "plays": r.get::<_, i64>(1)?, "recent": r.get::<_, i64>(2)?, "last": r.get::<_, i64>(3)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!(rows)))
}

// ---- Device link ----

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum FromDevice {
    Hello { device: Device },
    State { state: Value },
    Command { to: String, command: Value },
    Together { ask: Value },
}

async fn connect(State(app): S, u: User, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(256 << 10).on_upgrade(move |s| device_link(app, u, s))
}

async fn device_link(app: Arc<App>, u: User, mut ws: WebSocket) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let mut tx = Some(tx);
    let (mut key, mut its) = (None, String::new());
    let mut ping = tokio::time::interval(std::time::Duration::from_secs(25));
    let mut alive = true;
    loop {
        tokio::select! {
            m = ws.recv() => match m {
                Some(Ok(Message::Text(t))) => match (serde_json::from_str(&t), key) {
                    (Ok(FromDevice::Hello { device }), None) => {
                        its = device.id.clone();
                        key = tx.take().map(|tx| app.hub.join(u.id, device, tx));
                        key.into_iter().for_each(|k| together::came(&app, k));
                    }
                    (Ok(FromDevice::State { state }), Some(k)) => app.hub.set_state(k, state),
                    (Ok(FromDevice::Command { to, command }), Some(k)) => app.hub.command(k, &to, command),
                    (Ok(FromDevice::Together { ask }), Some(k)) => together::ask(&app, k, ask),
                    _ => break,
                },
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => alive = true,
            },
            m = rx.recv() => match m {
                Some(m) => if ws.send(Message::Text(m.into())).await.is_err() { break },
                None => break, // access was changed or removed
            },
            _ = ping.tick() => {
                if !std::mem::take(&mut alive) || ws.send(Message::Ping(Default::default())).await.is_err() { break }
                // A device can stay connected for months without asking for anything.
                let _ = crate::unused::used(&app.db.lock(), &u.token_hash);
            }
        }
    }
    if let Some(k) = key {
        app.hub.leave(k);
        together::left(&app, u.id, &its);
    }
}

// ---- Administration ----

async fn admin_status(State(app): S, _a: Admin) -> Res {
    let (tracks, ms, bytes): (i64, i64, i64) = app.db.lock().query_row(
        "SELECT COUNT(*),COALESCE(SUM(duration_ms),0),COALESCE(SUM(size),0) FROM tracks WHERE missing=0",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let scan = app.scan_status.lock().unwrap().clone();
    // Until an administrator answers, none of these go online.
    let ask: Vec<_> = ["away", "lookup", "podcast_directory", "update_check"].into_iter().filter(|k| app.db.setting(k).is_none()).collect();
    Ok(Json(json!({
        "name": server_name(&app), "version": env!("CARGO_PKG_VERSION"),
        "tracks": tracks, "durationMs": ms, "bytes": bytes, "devices": app.hub.online(), "scan": scan, "network": network::status(&app),
        "lookup": lookup::status(&app),
        "ask": ask, "together": together::on(&app),
        "away": {"choice": away::choice(&app), "ready": app.away.ready.load(std::sync::atomic::Ordering::Relaxed)},
    })))
}

#[derive(Deserialize)]
struct Settings {
    name: Option<String>,
    lookup: Option<bool>,
    away: Option<String>,
    together: Option<bool>,
}

async fn admin_settings(State(app): S, _a: Admin, Json(b): Json<Settings>) -> Res<StatusCode> {
    if let Some(n) = b.name {
        if n.trim().is_empty() {
            return bad("Give the server a name.");
        }
        app.db.set_setting("name", n.trim())?;
    }
    if let Some(way) = b.away {
        if !["direct", "tailscale", "home"].contains(&way.as_str()) {
            return bad("Choose one of the ways to connect.");
        }
        app.db.set_setting("away", &way)?;
        app.hub.library_changed(); // apps read there whether they may look for this server
        app.away.changed.notify_waiters();
        app.away.changed.notify_one();
    }
    if let Some(on) = b.together {
        together::turn(&app, on)?;
    }
    if let Some(on) = b.lookup {
        app.db.set_setting("lookup", if on { "1" } else { "0" })?;
        app.lookup.wake.notify_one();
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_scan(State(app): S, _a: Admin) -> Res<StatusCode> {
    app.scan_tx.send(scan::Msg::Scan)?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct Browse {
    #[serde(default)]
    path: String,
}

/// Lists folders on the server's own disks, for the folder picker.
async fn admin_browse(_a: Admin, Query(q): Query<Browse>) -> Res {
    if q.path.is_empty() {
        let roots: Vec<String> = if cfg!(windows) {
            (b'A'..=b'Z').map(|d| format!("{}:\\", d as char)).filter(|d| std::path::Path::new(d).exists()).collect()
        } else {
            vec!["/".into()]
        };
        return Ok(Json(json!({"path": "", "parent": null, "folders": roots.iter().map(|r| json!({"name": r, "path": r})).collect::<Vec<_>>()})));
    }
    let path = PathBuf::from(&q.path);
    let Ok(entries) = std::fs::read_dir(&path) else { return bad("This folder cannot be opened.") };
    let mut folders: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().is_dir() && !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    folders.sort_by_key(|f| f.0.to_lowercase());
    let parent = path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(Json(json!({"path": path, "parent": parent, "folders": folders.iter().map(|(n, p)| json!({"name": n, "path": p})).collect::<Vec<_>>()})))
}

async fn admin_libraries(State(app): S, _a: Admin) -> Res {
    let c = app.db.lock();
    let libs = c
        .prepare("SELECT l.id,l.name,l.path,l.kind,(SELECT COUNT(*) FROM tracks t WHERE t.library_id=l.id AND t.missing=0) FROM libraries l ORDER BY l.name")?
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "path": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?, "tracks": r.get::<_, i64>(4)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!(libs)))
}

#[derive(Deserialize)]
struct NewLibrary {
    name: String,
    path: String,
    kind: String,
}

async fn add_library(State(app): S, _a: Admin, Json(b): Json<NewLibrary>) -> Res<StatusCode> {
    if b.name.trim().is_empty() || !matches!(b.kind.as_str(), "music" | "audiobook") {
        return bad("Give the library a name and a type.");
    }
    let path = PathBuf::from(b.path.trim());
    if !path.is_absolute() || std::fs::read_dir(&path).is_err() {
        return bad("The server cannot open this folder.");
    }
    if scan::libraries(&app)?.iter().any(|l| l.path.starts_with(&path) || path.starts_with(&l.path)) {
        return bad("This folder overlaps with a library you already added.");
    }
    app.db.lock().execute("INSERT INTO libraries(name,path,kind) VALUES(?,?,?)", params![b.name.trim(), path.to_string_lossy(), b.kind])?;
    app.scan_tx.send(scan::Msg::Scan)?;
    Ok(StatusCode::CREATED)
}

/// Forgets a library and its history. The music files stay on disk.
async fn remove_library(State(app): S, _a: Admin, Path(id): Path<i64>) -> Res<StatusCode> {
    let c = app.db.lock();
    c.execute("DELETE FROM libraries WHERE id=?", [id])?;
    c.execute("UPDATE users SET epoch=epoch+1", [])?;
    next_rev(&c)?;
    drop(c);
    app.hub.library_changed();
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_users(State(app): S, _a: Admin) -> Res {
    let c = app.db.lock();
    let mut access = c.prepare("SELECT library_id FROM library_access WHERE user_id=?")?;
    let mut out = vec![];
    let mut q = c.prepare(
        "SELECT u.id,u.name,u.admin,u.all_libraries,(SELECT MAX(seen) FROM sessions s WHERE s.user_id=u.id) FROM users u ORDER BY u.name",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let libs = access.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        out.push(json!({"id": id, "name": r.get::<_, String>(1)?, "admin": r.get::<_, bool>(2)?, "allLibraries": r.get::<_, bool>(3)?,
            "saveFiles": may_save(&c, id)?, "libraries": libs, "seen": r.get::<_, Option<i64>>(4)?}));
    }
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserBody {
    name: Option<String>,
    password: Option<String>,
    admin: Option<bool>,
    all_libraries: Option<bool>,
    libraries: Option<Vec<i64>>,
    save_files: Option<bool>,
}

async fn add_user(State(app): S, a: Admin, Json(b): Json<UserBody>) -> Res<StatusCode> {
    let name = b.name.clone().unwrap_or_default().trim().to_owned();
    if name.is_empty() {
        return bad("Choose a user name.");
    }
    let hash = app.logins.hash_password(b.password.clone().unwrap_or_default()).await?;
    let id = {
        let c = app.db.lock();
        if c.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE name=?)", [&name], |r| r.get(0))? {
            return bad("This user name is taken.");
        }
        c.execute("INSERT INTO users(name,pass,created) VALUES(?,?,?)", params![name, hash, now_ms()])?;
        c.last_insert_rowid()
    };
    edit_user(State(app), a, Path(id), Json(UserBody { name: None, password: None, ..b })).await?;
    Ok(StatusCode::CREATED)
}

async fn edit_user(State(app): S, a: Admin, Path(id): Path<i64>, Json(b): Json<UserBody>) -> Res<StatusCode> {
    if a.0.id == id && b.admin == Some(false) {
        return bad("You cannot remove your own administrator access.");
    }
    let hash = match b.password {
        Some(p) => Some(app.logins.hash_password(p).await?),
        None => None,
    };
    {
        let mut c = app.db.lock();
        let tx = c.transaction()?;
        let n = tx.execute(
            "UPDATE users SET pass=COALESCE(?,pass), admin=COALESCE(?,admin), all_libraries=COALESCE(?,all_libraries), epoch=epoch+1 WHERE id=?",
            params![hash, b.admin, b.all_libraries, id],
        )?;
        if n == 0 {
            return not_found();
        }
        if hash.is_some() {
            tx.execute("DELETE FROM sessions WHERE user_id=? AND token_hash<>?", params![id, a.0.token_hash])?;
            tx.execute("DELETE FROM recovery WHERE user_id=?", [id])?;
        }
        match b.save_files {
            Some(true) => drop(tx.execute("INSERT OR IGNORE INTO file_savers VALUES(?)", [id])?),
            Some(false) => drop(tx.execute("DELETE FROM file_savers WHERE user_id=?", [id])?),
            None => {}
        }
        if let Some(libs) = b.libraries {
            tx.execute("DELETE FROM library_access WHERE user_id=?", [id])?;
            for l in libs {
                tx.execute("INSERT INTO library_access SELECT ?,id FROM libraries WHERE id=?", params![id, l])?;
            }
        }
        tx.commit()?;
    }
    app.invites.drop_user(id);
    app.hub.drop_user(id);
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_user(State(app): S, a: Admin, Path(id): Path<i64>) -> Res<StatusCode> {
    if a.0.id == id {
        return bad("You cannot remove your own account.");
    }
    app.db.lock().execute("DELETE FROM users WHERE id=?", [id])?;
    app.invites.drop_user(id);
    app.hub.drop_user(id);
    Ok(StatusCode::NO_CONTENT)
}
