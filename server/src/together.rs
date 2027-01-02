//! Listening together: one person plays, and invited people with an account on this server hear the same on their own devices.
//!
//! Only what plays, where it is and whether it is paused goes through here. Each app gets the song itself as always.
//! Nothing of a session is written down, and it ends with the host.

use crate::api::{Res, S, User, VISIBLE, bad};
use crate::App;
use axum::http::StatusCode;
use axum::routing::put;
use axum::{Json, Router};
use axum::extract::State;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The host and those who were invited.
const PEOPLE: usize = 5;
/// How long someone may be disconnected, so that a short drop ends nothing.
const GONE: Duration = Duration::from_secs(20);
/// Invitations that one person can try in a minute, so that nobody is pestered and names cannot be guessed quickly.
const TRIES: usize = 10;
const MINUTE: Duration = Duration::from_secs(60);

struct Member {
    user: i64,
    name: String,
    device: String,
    /// Since when this device is disconnected.
    gone: Option<Instant>,
}

impl Member {
    fn is(&self, user: i64, device: &str) -> bool {
        self.user == user && self.device == device
    }
}

/// What the host's device plays. Nothing when it is not a song of this server.
struct Play {
    track: Option<String>,
    position_ms: i64,
    playing: bool,
    at: Instant,
}

struct Session {
    id: String,
    host: Member,
    guests: Vec<Member>,
    invited: Vec<(i64, String)>,
    declined: Vec<(i64, Instant)>,
    play: Play,
}

impl Session {
    fn has(&self, user: i64) -> bool {
        self.host.user == user || self.guests.iter().any(|g| g.user == user)
    }
    fn everyone(&self) -> Vec<i64> {
        std::iter::once(self.host.user).chain(self.guests.iter().map(|g| g.user)).chain(self.invited.iter().map(|i| i.0)).collect()
    }
}

#[derive(Default)]
pub struct Together {
    /// Always locked before the database and the hub.
    sessions: Mutex<Vec<Session>>,
    tries: Mutex<HashMap<i64, Vec<Instant>>>,
}

/// What a device may ask for. Who it is comes from its connection, never from the message.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Ask {
    Start,
    Invite { name: String },
    /// Takes a guest or an invitation back.
    Remove { person: i64 },
    End,
    Play {
        track: Option<String>,
        #[serde(rename = "positionMs")]
        position_ms: i64,
        playing: bool,
    },
    Accept { session: String },
    Decline { session: String },
    Leave,
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/me/invitations", put(set_invitations))
}

/// Off until an administrator turns it on.
pub fn on(app: &App) -> bool {
    app.db.setting("together").as_deref() == Some("1")
}

/// For an app that wants to know whether this works here. Nothing when it is turned off.
pub fn for_user(c: &Connection, on: bool, user: i64) -> rusqlite::Result<Option<Value>> {
    if !on { Ok(None) } else { Ok(Some(json!({"invitations": welcome(c, user)?}))) }
}

fn welcome(c: &Connection, user: i64) -> rusqlite::Result<bool> {
    c.query_row("SELECT NOT EXISTS(SELECT 1 FROM no_invitations WHERE user_id=?)", [user], |r| r.get(0))
}

#[derive(Deserialize)]
struct Invitations {
    on: bool,
}

async fn set_invitations(State(app): S, u: User, Json(b): Json<Invitations>) -> Res<StatusCode> {
    let mut all = lock(&app);
    if b.on {
        app.db.lock().execute("DELETE FROM no_invitations WHERE user_id=?", [u.id])?;
    } else {
        app.db.lock().execute("INSERT OR IGNORE INTO no_invitations VALUES(?)", [u.id])?;
        for s in all.iter_mut() {
            s.invited.retain(|i| i.0 != u.id);
        }
        let hosts: Vec<_> = all.iter().map(|s| s.host.user).chain([u.id]).collect();
        tell(&app, &all, &hosts);
    }
    drop(all);
    app.hub.user_changed(u.id);
    Ok(StatusCode::NO_CONTENT)
}

pub fn turn(app: &App, on: bool) -> Res<()> {
    if on {
        app.db.set_setting("together", "1")?;
    } else {
        let mut all = lock(app);
        app.db.set_setting("together", "0")?;
        while !all.is_empty() {
            end(app, &mut all, 0, "Listening together was turned off on this server.");
        }
    }
    app.hub.library_changed(); // apps read there whether they may offer it
    Ok(())
}

fn lock(app: &App) -> MutexGuard<'_, Vec<Session>> {
    app.together.sessions.lock().unwrap()
}

/// A message about sessions from the device with the connection `key`.
pub fn ask(app: &App, key: u64, v: Value) {
    let Some((user, device)) = app.hub.who(key) else { return };
    let answer = match serde_json::from_value(v) {
        Ok(a) => {
            let mut all = lock(app);
            if on(app) { carry_out(app, &mut all, user, &device, a) } else { bad("Listening together is turned off on this server.") }
        }
        Err(_) => bad("Update the Sonora server to do this."),
    };
    if let Err(e) = answer {
        note(app, user, &device, &e.1);
    }
}

fn carry_out(app: &App, all: &mut Vec<Session>, user: i64, device: &str, a: Ask) -> Res<()> {
    let hosted = all.iter().position(|s| s.host.is(user, device));
    let hosting = hosted.ok_or(()).or_else(|_| bad("Only the host can do this."));
    let busy = all.iter().any(|s| s.has(user));
    let member = |name| Member { user, name, device: device.into(), gone: None };
    match a {
        Ask::Start => {
            if busy {
                return bad("You are already listening together. Leave there first.");
            }
            let host = member(name_of(app, user)?);
            let play = Play { track: None, position_ms: 0, playing: false, at: Instant::now() };
            all.push(Session { id: crate::random_hex(16), host, guests: vec![], invited: vec![], declined: vec![], play });
            tell(app, all, &[user]);
        }
        Ask::Invite { name } => {
            let s = &mut all[hosting?];
            let (id, name) = may_invite(app, s, user, name.trim())?;
            s.invited.push((id, name));
            tell(app, all, &[user, id]);
        }
        Ask::Remove { person } => {
            let i = hosting?;
            let s = &mut all[i];
            s.invited.retain(|i| i.0 != person);
            let out = s.guests.iter().position(|g| g.user == person).map(|g| s.guests.remove(g));
            let mut users = s.everyone();
            users.push(person);
            tell(app, all, &users);
            if let Some(g) = out {
                note(app, g.user, &g.device, "The host ended this for you.");
            }
        }
        Ask::End => {
            let i = hosting?;
            let text = format!("{} stopped listening together.", all[i].host.name);
            end(app, all, i, &text);
        }
        Ask::Play { track, position_ms, playing } => {
            let s = &mut all[hosting?];
            let track = match track {
                Some(t) if sees(&app.db.lock(), user, &t)? => Some(t),
                _ => None,
            };
            s.play = Play { track, position_ms: position_ms.max(0), playing, at: Instant::now() };
            let guests: Vec<_> = s.guests.iter().map(|g| g.user).collect();
            tell(app, all, &guests);
        }
        Ask::Accept { session } => {
            if busy {
                return bad("You are already listening together. Leave there first.");
            }
            let Some(s) = all.iter_mut().find(|s| s.id == session) else { return bad("This is over already.") };
            let Some(i) = s.invited.iter().position(|i| i.0 == user) else { return bad("This invitation was taken back.") };
            let (_, name) = s.invited.remove(i);
            s.guests.push(member(name));
            let users = s.everyone();
            tell(app, all, &users);
        }
        Ask::Decline { session } => {
            let Some(s) = all.iter_mut().find(|s| s.id == session) else { return Ok(()) };
            let Some(i) = s.invited.iter().position(|i| i.0 == user) else { return Ok(()) };
            let (_, name) = s.invited.remove(i);
            s.declined.push((user, Instant::now()));
            let (host, its) = (s.host.user, s.host.device.clone());
            tell(app, all, &[host, user]);
            note(app, host, &its, &format!("{name} declined."));
        }
        Ask::Leave => {
            for s in all.iter_mut() {
                let before = s.guests.len();
                s.guests.retain(|g| !g.is(user, device));
                if s.guests.len() < before {
                    let mut users = s.everyone();
                    users.push(user);
                    tell(app, all, &users);
                    break;
                }
            }
        }
    }
    Ok(())
}

fn name_of(app: &App, user: i64) -> Res<String> {
    Ok(app.db.lock().query_row("SELECT name FROM users WHERE id=?", [user], |r| r.get(0))?)
}

/// The person with this name, when they can be invited now. Otherwise the answer does not tell who has an account here.
fn may_invite(app: &App, s: &Session, host: i64, name: &str) -> Res<(i64, String)> {
    {
        let mut tries = app.together.tries.lock().unwrap();
        tries.retain(|_, t| {
            t.retain(|t| t.elapsed() < MINUTE);
            !t.is_empty()
        });
        let mine = tries.entry(host).or_default();
        if mine.len() >= TRIES {
            return bad("That were many invitations. Wait a minute.");
        }
        mine.push(Instant::now());
    }
    if 1 + s.guests.len() + s.invited.len() >= PEOPLE {
        return bad(&format!("At most {PEOPLE} people can listen together."));
    }
    let found = {
        let c = app.db.lock();
        let found: Option<(i64, String)> = c.query_row("SELECT id,name FROM users WHERE name=?", [name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        match found {
            Some(f) if welcome(&c, f.0)? => Some(f),
            _ => None,
        }
    };
    match found {
        Some((id, _)) if id == host => bad("That is you."),
        Some((id, name)) if s.has(id) || s.invited.iter().any(|i| i.0 == id) => bad(&format!("{name} is already invited.")),
        Some((id, name)) if s.declined.iter().any(|d| d.0 == id && d.1.elapsed() < MINUTE) => bad(&format!("{name} declined just now.")),
        Some((id, name)) if app.hub.devices_of(id).next().is_some() => Ok((id, name)),
        _ => bad(&format!("“{name}” cannot be invited now. Check the name. They need the newest Sonora app open, and to allow invitations.")),
    }
}

/// Whether this person may hear the song. Podcasts and audiobooks are not for listening together.
fn sees(c: &Connection, user: i64, track: &str) -> rusqlite::Result<bool> {
    c.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM tracks t JOIN libraries l ON l.id=t.library_id WHERE t.id=?2 AND t.missing=0 AND l.kind='music' AND {VISIBLE})"),
        params![user, track],
        |r| r.get(0),
    )
}

fn end(app: &App, all: &mut Vec<Session>, i: usize, text: &str) {
    let s = all.remove(i);
    tell(app, all, &s.everyone());
    for m in s.guests.iter().chain([&s.host]) {
        note(app, m.user, &m.device, text);
    }
}

/// A sentence for the person at one device.
fn note(app: &App, user: i64, device: &str, text: &str) {
    app.hub.tell(user, device, &json!({"type": "together_note", "text": text}));
}

/// Tells every device of these people all that it may know. Always everything, so a lost message does no harm.
fn tell(app: &App, all: &[Session], users: &[i64]) {
    for (i, user) in users.iter().enumerate() {
        if users[..i].contains(user) {
            continue;
        }
        for device in app.hub.devices_of(*user) {
            match view(app, all, *user, &device) {
                Ok(v) => app.hub.tell(*user, &device, &v),
                Err(e) => tracing::error!("cannot tell about listening together: {e:#}"),
            }
        }
    }
}

fn view(app: &App, all: &[Session], user: i64, device: &str) -> rusqlite::Result<Value> {
    let invitations: Vec<_> = all.iter().filter(|s| s.invited.iter().any(|i| i.0 == user)).map(|s| json!({"session": s.id, "from": s.host.name})).collect();
    let mut session = Value::Null;
    if let Some(s) = all.iter().find(|s| s.host.is(user, device)) {
        let joined = s.guests.iter().map(|g| json!({"id": g.user, "name": g.name, "joined": true}));
        let invited = s.invited.iter().map(|i| json!({"id": i.0, "name": i.1, "joined": false}));
        session = json!({"id": s.id, "hosting": true, "host": s.host.name, "people": joined.chain(invited).collect::<Vec<_>>()});
    } else if let Some(s) = all.iter().find(|s| s.guests.iter().any(|g| g.is(user, device))) {
        let others: Vec<_> = s.guests.iter().filter(|g| g.user != user).map(|g| json!({"id": 0, "name": g.name, "joined": true})).collect();
        let p = &s.play;
        // Without access to the song, only that there is one.
        let track = match &p.track {
            Some(t) if sees(&app.db.lock(), user, t)? => Some(t),
            _ => None,
        };
        let hidden = p.track.is_some() && track.is_none();
        let position = track.map(|_| p.position_ms);
        session = json!({"id": s.id, "hosting": false, "host": s.host.name, "people": others,
            "play": {"track": track, "hidden": hidden, "playing": p.playing, "positionMs": position, "ageMs": p.at.elapsed().as_millis() as u64}});
    }
    let elsewhere = session.is_null() && all.iter().any(|s| s.has(user));
    Ok(json!({"type": "together", "invitations": invitations, "session": session, "elsewhere": elsewhere}))
}

/// A device connected, maybe again.
pub fn came(app: &App, key: u64) {
    let Some((user, device)) = app.hub.who(key) else { return };
    let mut all = lock(app);
    for m in all.iter_mut().flat_map(|s| s.guests.iter_mut().chain([&mut s.host])).filter(|m| m.is(user, &device)) {
        m.gone = None;
    }
    match view(app, &all, user, &device) {
        Ok(v) => app.hub.tell(user, &device, &v),
        Err(e) => tracing::error!("cannot tell about listening together: {e:#}"),
    }
}

/// A connection of this device ended.
pub fn left(app: &Arc<App>, user: i64, device: &str) {
    let mut all = lock(app);
    // It may already have a new one.
    if app.hub.has(user, device) {
        return;
    }
    let mut any = false;
    for m in all.iter_mut().flat_map(|s| s.guests.iter_mut().chain([&mut s.host])).filter(|m| m.is(user, device)) {
        m.gone = Some(Instant::now());
        any = true;
    }
    if any {
        let app = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(GONE + Duration::from_millis(100)).await;
            sweep(&app);
        });
    }
}

/// Ends the sessions whose host stayed away, and takes out guests who did.
fn sweep(app: &App) {
    let over = |m: &Member| m.gone.is_some_and(|t| t.elapsed() >= GONE);
    let mut all = lock(app);
    while let Some(i) = all.iter().position(|s| over(&s.host)) {
        let text = format!("{} lost the connection.", all[i].host.name);
        end(app, &mut all, i, &text);
    }
    for i in 0..all.len() {
        let before = all[i].guests.len();
        all[i].guests.retain(|g| !over(g));
        if all[i].guests.len() < before {
            let users = all[i].everyone();
            tell(app, &all, &users);
        }
    }
}
