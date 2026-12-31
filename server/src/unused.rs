//! Signs out devices that nobody has used for a long time. Off until an administrator chooses after how many days.

use crate::api::{Admin, ApiError, Res, bad};
use crate::{App, now_ms};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Shorter would sign out people who are on holiday.
const LEAST: i64 = 30;
/// After the server was off for this long, devices had no chance to be used.
const LONG_OFF: i64 = 7 * DAY;
/// How long nobody is signed out after that.
const GRACE: i64 = 14 * DAY;

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/admin/unused", get(show).put(save))
}

/// Notes that a device is in use, at most once an hour.
pub fn used(c: &Connection, token_hash: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE sessions SET seen=?1 WHERE token_hash=?2 AND ?1-seen>?3", params![now_ms(), token_hash, HOUR])?;
    Ok(())
}

fn number(c: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    let v: Option<String> = c.query_row("SELECT v FROM settings WHERE k=?", [key], |r| r.get(0)).optional()?;
    Ok(v.and_then(|v| v.parse().ok()))
}

fn set(c: &Connection, key: &str, value: i64) -> rusqlite::Result<usize> {
    c.execute("INSERT INTO settings VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![key, value.to_string()])
}

/// The chosen number of days, or 0 for never.
fn days(c: &Connection) -> rusqlite::Result<i64> {
    Ok(number(c, "unused_days")?.filter(|d| *d >= LEAST).unwrap_or(0))
}

/// Signs out what was not used since `before`. Apps elsewhere get a new meeting place once, however many go.
fn sign_out(c: &Connection, before: i64) -> rusqlite::Result<usize> {
    let n = c.execute("DELETE FROM sessions WHERE seen<?", [before])?;
    if n > 0 {
        tracing::info!("Signed out {n} unused {}", if n == 1 { "device" } else { "devices" });
    }
    Ok(n)
}

/// Runs every hour, and keeps track of when the server was off.
fn round(c: &Connection, now: i64) -> rusqlite::Result<usize> {
    // A clock that was wrong for a while looks the same as a server that was off.
    let was_off = number(c, "last_on")?.is_none_or(|t| !(0..LONG_OFF).contains(&(now - t)));
    set(c, "last_on", now)?;
    if was_off {
        set(c, "back_on", now)?;
    }
    let days = days(c)?;
    if days == 0 || number(c, "back_on")?.is_none_or(|t| now - t < GRACE) {
        return Ok(0);
    }
    sign_out(c, now - days * DAY)
}

pub async fn run(app: Arc<App>) {
    loop {
        if let Err(e) = round(&app.db.lock(), now_ms()) {
            tracing::warn!("cannot look for unused devices: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

fn unused(c: &Connection, before: i64) -> rusqlite::Result<Vec<Value>> {
    c.prepare(
        "SELECT s.token_hash,s.device,s.seen,u.name,EXISTS(SELECT 1 FROM recovery r WHERE r.maker=s.token_hash)
         FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.seen<? ORDER BY s.seen",
    )?
    .query_map([before], |r| {
        let hash: String = r.get(0)?;
        Ok(json!({"id": hash[..16], "name": r.get::<_, String>(1)?, "seen": r.get::<_, i64>(2)?, "user": r.get::<_, String>(3)?, "recovery": r.get::<_, bool>(4)?}))
    })?
    .collect()
}

#[derive(Deserialize)]
struct Asked {
    /// Shows what this choice would sign out, instead of the saved one.
    days: Option<i64>,
}

async fn show(State(app): State<Arc<App>>, _a: Admin, Query(q): Query<Asked>) -> Res {
    let c = app.db.lock();
    let saved = days(&c)?;
    let days = q.days.unwrap_or(saved);
    let devices = if days < LEAST { vec![] } else { unused(&c, now_ms() - days.min(3650) * DAY)? };
    Ok(Json(json!({"days": saved, "devices": devices})))
}

#[derive(Deserialize)]
struct Choice {
    days: i64,
    /// The devices that the administrator saw and agreed to sign out now.
    #[serde(default)]
    devices: HashSet<String>,
}

async fn save(State(app): State<Arc<App>>, _a: Admin, Json(b): Json<Choice>) -> Res<StatusCode> {
    if b.days != 0 && !(LEAST..=3650).contains(&b.days) {
        return bad("Choose at least 30 days.");
    }
    let mut c = app.db.lock();
    let c = c.transaction()?;
    if b.days != 0 {
        let before = now_ms() - b.days * DAY;
        if unused(&c, before)?.iter().any(|d| !d["id"].as_str().is_some_and(|id| b.devices.contains(id))) {
            return Err(ApiError(StatusCode::CONFLICT, "The list of unused devices has changed. Look at it again before you save.".into()));
        }
        sign_out(&c, before)?;
    }
    set(&c, "unused_days", b.days)?;
    c.commit()?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn db(seen: &[(&str, i64)]) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.execute_batch(include_str!("schema.sql")).unwrap();
        c.execute("INSERT INTO users(id,name,pass,created) VALUES(1,'Ann','',0)", []).unwrap();
        for (device, days) in seen {
            c.execute("INSERT INTO sessions VALUES(?1,1,?1,0,?2)", params![device, NOW - days * DAY]).unwrap();
            c.execute("INSERT INTO doors VALUES(?1,?1)", [device]).unwrap();
        }
        c
    }

    fn left(c: &Connection) -> Vec<String> {
        c.prepare("SELECT s.device FROM sessions s JOIN doors USING(token_hash) ORDER BY 1").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// The server was on until `now`, and has been for long.
    fn been_on(c: &Connection, now: i64) {
        set(c, "last_on", now - HOUR).unwrap();
        set(c, "back_on", now - 100 * DAY).unwrap();
    }

    #[test]
    fn does_nothing_until_chosen() {
        let c = db(&[("old", 1000)]);
        been_on(&c, NOW);
        assert_eq!(round(&c, NOW).unwrap(), 0);
        set(&c, "unused_days", 90).unwrap();
        assert_eq!(round(&c, NOW).unwrap(), 1);
    }

    #[test]
    fn signs_out_only_what_is_unused() {
        let c = db(&[("phone", 0), ("tablet", 89), ("old", 91)]);
        been_on(&c, NOW);
        set(&c, "unused_days", 90).unwrap();
        assert_eq!(round(&c, NOW).unwrap(), 1);
        assert_eq!(left(&c), ["phone", "tablet"]);
        let doors: i64 = c.query_row("SELECT COUNT(*) FROM doors", [], |r| r.get(0)).unwrap();
        assert_eq!(doors, 2);
    }

    #[test]
    fn waits_after_the_server_was_off() {
        for gap in [100 * DAY, -100 * DAY] {
            let c = db(&[("phone", 95), ("tablet", 95)]);
            set(&c, "unused_days", 90).unwrap();
            set(&c, "last_on", NOW - gap).unwrap();
            set(&c, "back_on", NOW - 200 * DAY).unwrap();
            assert_eq!(round(&c, NOW).unwrap(), 0);
            c.execute("UPDATE sessions SET seen=? WHERE device='phone'", [NOW + HOUR]).unwrap();
            for day in 1..14 {
                assert_eq!(round(&c, NOW + day * DAY).unwrap(), 0, "day {day}");
            }
            assert_eq!(round(&c, NOW + 14 * DAY).unwrap(), 1);
            assert_eq!(left(&c), ["phone"]);
        }
    }

    #[test]
    fn a_server_that_never_kept_track_waits_too() {
        let c = db(&[("phone", 95)]);
        set(&c, "unused_days", 90).unwrap();
        assert_eq!(round(&c, NOW).unwrap(), 0);
    }
}
