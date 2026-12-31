//! Signing in another device with a QR code: the server's key, and a secret that works once, for five minutes.

use crate::api::{self, Admin, ApiError, Res, User, not_found};
use crate::{App, network, now_ms, random_hex};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const SECONDS: i64 = 300;

#[derive(Default)]
pub struct Invites {
    /// The user and the end of each open invitation, by the hash of its code.
    open: Mutex<HashMap<String, (i64, i64)>>,
    /// New devices that somebody approved, by the hash of a secret that only the device has: user, end and device name.
    approved: Mutex<HashMap<String, (i64, i64, String)>>,
}

impl Invites {
    /// Ends what is still open for a user whose access changed.
    pub fn drop_user(&self, user: i64) {
        self.open.lock().unwrap().retain(|_, v| v.0 != user);
        self.approved.lock().unwrap().retain(|_, v| v.0 != user);
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/me/invite", post(mine))
        .route("/admin/users/{id}/invite", post(theirs))
        .route("/join", post(join))
        .route("/me/approve", post(approve))
        .route("/claim", post(claim))
        .route("/me/devices", get(devices))
        .route("/me/devices/{id}", delete(remove_device))
}

async fn mine(State(app): State<Arc<App>>, u: User, h: HeaderMap) -> Res {
    invite(&app, u.id, &h)
}

async fn theirs(State(app): State<Arc<App>>, _a: Admin, Path(id): Path<i64>, h: HeaderMap) -> Res {
    if !app.db.lock().query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?)", [id], |r| r.get(0))? {
        return not_found();
    }
    invite(&app, id, &h)
}

fn invite(app: &App, user: i64, h: &HeaderMap) -> Res {
    let code = random_hex(16);
    let now = now_ms();
    {
        let mut open = app.invites.open.lock().unwrap();
        open.retain(|_, v| v.1 > now);
        open.insert(api::hash_token(&code), (user, now + SECONDS * 1000));
    }
    let asked = h.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("localhost").to_owned();
    let at = network::home(app).map(|a| if a.contains(':') { a } else { format!("{a}:{}", app.port) }).unwrap_or(asked);
    // The key lets the app check the server before it sends the code.
    let link = format!("sonora://join?address={at}&code={code}&key={}", app.identity.pin());
    let qr = qrcodegen::QrCode::encode_text(&link, qrcodegen::QrCodeEcc::Medium).map_err(|e| anyhow::anyhow!("{e}"))?;
    let rows: Vec<String> = (0..qr.size()).map(|y| (0..qr.size()).map(|x| if qr.get_module(x, y) { '1' } else { '0' }).collect()).collect();
    Ok(Json(json!({"link": link, "rows": rows, "seconds": SECONDS})))
}

#[derive(Deserialize)]
struct Join {
    code: String,
    #[serde(default)]
    device: String,
}

async fn join(State(app): State<Arc<App>>, Json(b): Json<Join>) -> Res {
    let found = app.invites.open.lock().unwrap().remove(&api::hash_token(&b.code)).filter(|v| v.1 > now_ms());
    let c = app.db.lock();
    let name = found.and_then(|(id, _)| c.query_row("SELECT name FROM users WHERE id=?", [id], |r| r.get::<_, String>(0)).ok().map(|n| (id, n)));
    let Some((id, name)) = name else {
        return Err(ApiError(StatusCode::GONE, "This code was used already or is too old. Make a new one.".into()));
    };
    Ok(Json(json!({"token": api::new_session(&c, id, &b.device)?, "username": name})))
}

#[derive(Deserialize)]
struct Approve {
    request: String,
    device: String,
}

/// A signed-in device scanned the code that a new device shows, and its owner agreed to let that one in.
async fn approve(State(app): State<Arc<App>>, u: User, Json(b): Json<Approve>) -> Res<StatusCode> {
    if b.request.len() != 64 || !b.request.bytes().all(|c| c.is_ascii_hexdigit()) {
        return api::bad("This is not a code of a new device.");
    }
    let now = now_ms();
    let mut all = app.invites.approved.lock().unwrap();
    all.retain(|_, v| v.1 > now);
    all.insert(b.request, (u.id, now + SECONDS * 1000, b.device));
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Claim {
    secret: String,
}

/// The new device asks here until it was approved.
async fn claim(State(app): State<Arc<App>>, Json(b): Json<Claim>) -> Res {
    let Some((id, _, device)) = app.invites.approved.lock().unwrap().remove(&api::hash_token(&b.secret)).filter(|v| v.1 > now_ms()) else {
        return not_found();
    };
    let c = app.db.lock();
    let name: String = c.query_row("SELECT name FROM users WHERE id=?", [id], |r| r.get(0))?;
    Ok(Json(json!({"token": api::new_session(&c, id, &device)?, "username": name})))
}

async fn devices(State(app): State<Arc<App>>, u: User) -> Res {
    let c = app.db.lock();
    let all = c
        .prepare("SELECT token_hash,device,created,seen FROM sessions WHERE user_id=? ORDER BY seen DESC")?
        .query_map([u.id], |r| {
            let hash: String = r.get(0)?;
            Ok(json!({"id": hash[..16], "name": r.get::<_, String>(1)?, "created": r.get::<_, i64>(2)?, "seen": r.get::<_, i64>(3)?, "this": hash == u.token_hash}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!(all)))
}

async fn remove_device(State(app): State<Arc<App>>, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    let n = app.db.lock().execute("DELETE FROM sessions WHERE user_id=? AND substr(token_hash,1,16)=?", (u.id, &id))?;
    if n == 0 {
        return not_found();
    }
    app.hub.drop_user(u.id); // the devices that may stay come back by themselves
    Ok(StatusCode::NO_CONTENT)
}
