//! Playlists that fill themselves. The server only keeps their rules, and each app works out the songs, because only
//! the app knows every server that a person uses. Nobody else sees them.

use crate::{App, api::*, now_ms, random_hex};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::routing::{post, put};
use axum::{Json, Router};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/smart-playlists", post(create)).route("/smart-playlists/{id}", put(save).delete(remove)).layer(DefaultBodyLimit::max(64 << 10))
}

#[derive(Deserialize)]
struct Body {
    name: Option<String>,
    /// Kept as they are, so that newer apps can have rules that this server does not know.
    rules: Option<Map<String, Value>>,
}

impl Body {
    fn name(&self) -> Res<Option<&str>> {
        match self.name.as_deref().map(str::trim) {
            Some("") => bad("Give the playlist a name."),
            n => Ok(n),
        }
    }
    fn rules(&self) -> Option<String> {
        self.rules.as_ref().map(|r| json!(r).to_string())
    }
}

pub fn of(c: &Connection, user: i64) -> rusqlite::Result<Vec<Value>> {
    c.prepare("SELECT id,name,rules,updated FROM smart_playlists WHERE user_id=? ORDER BY updated DESC")?
        .query_map([user], |r| {
            let rules = serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap_or_default();
            Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "rules": rules, "updated": r.get::<_, i64>(3)?}))
        })?
        .collect()
}

async fn create(State(app): S, u: User, Json(b): Json<Body>) -> Res {
    let (Some(name), Some(rules)) = (b.name()?, b.rules()) else { return bad("Give the playlist a name and rules.") };
    let id = random_hex(12);
    app.db.lock().execute("INSERT INTO smart_playlists VALUES(?,?,?,?,?)", params![id, u.id, name, rules, now_ms()])?;
    app.hub.user_changed(u.id);
    Ok(Json(json!({"id": id})))
}

async fn save(State(app): S, u: User, Path(id): Path<String>, Json(b): Json<Body>) -> Res<StatusCode> {
    let n = app.db.lock().execute(
        "UPDATE smart_playlists SET name=COALESCE(?,name), rules=COALESCE(?,rules), updated=? WHERE id=? AND user_id=?",
        params![b.name()?, b.rules(), now_ms(), id, u.id],
    )?;
    if n == 0 {
        return not_found();
    }
    app.hub.user_changed(u.id);
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(State(app): S, u: User, Path(id): Path<String>) -> Res<StatusCode> {
    if app.db.lock().execute("DELETE FROM smart_playlists WHERE id=? AND user_id=?", params![id, u.id])? == 0 {
        return not_found();
    }
    app.hub.user_changed(u.id);
    Ok(StatusCode::NO_CONTENT)
}
