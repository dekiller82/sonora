//! Listening together with other people on one server.
//!
//! The server passes on what the host plays. Every guest's app opens the song itself and keeps its player in step.

use super::connect::GONE;
use super::*;
use std::time::Instant;

/// How far a guest may be off before its player jumps. A jump can be heard, so small differences stay.
const OFF: i64 = 400;
/// The host tells where it is at least this often, in case a message got lost.
const REMIND: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// For [`Sonora::remove_person`]. Only the host gets these.
    pub id: i64,
    pub name: String,
    /// False while the invitation waits for an answer.
    pub joined: bool,
}

/// The session that this device is in.
#[derive(Clone, Debug)]
pub struct Listening {
    pub server: String,
    pub hosting: bool,
    pub host: String,
    /// The host, or the other guests.
    pub people: Vec<Person>,
    /// Why a guest hears nothing. Empty while there is something to hear.
    pub waiting: String,
    /// The guest stopped the sound on this device only.
    pub held: bool,
}

#[derive(Clone, Debug)]
pub struct Invitation {
    pub server: String,
    pub session: String,
    pub from: String,
}

/// What the host plays, as the server told it.
#[derive(Clone, Debug)]
struct Target {
    track: Option<String>,
    hidden: bool,
    playing: bool,
    position_ms: i64,
    /// When `position_ms` was true.
    at: Instant,
}

impl Target {
    fn read(v: &Value) -> Self {
        let now = Instant::now();
        Self {
            track: v["track"].as_str().map(Into::into),
            hidden: v["hidden"] == true,
            playing: v["playing"] == true,
            position_ms: v["positionMs"].as_i64().unwrap_or(0).max(0),
            at: now.checked_sub(Duration::from_millis(v["ageMs"].as_u64().unwrap_or(0))).unwrap_or(now),
        }
    }
    fn position(&self) -> i64 {
        self.position_ms + if self.playing { self.at.elapsed().as_millis() as i64 } else { 0 }
    }
}

struct Mine {
    server: String,
    id: String,
    hosting: bool,
    host: String,
    people: Vec<Person>,
    target: Option<Target>,
    held: bool,
    /// Since when the server cannot be reached.
    down: Option<Instant>,
    /// What a guest listened to before.
    own: Option<SavedQueue>,
}

#[derive(Default)]
struct Told {
    invitations: Vec<(String, String)>,
    elsewhere: bool,
}

pub(super) struct Together {
    mine: Mutex<Option<Mine>>,
    /// Held while a session changes what a guest's player has, so that the end of a session cannot fall in between.
    /// Always locked before `mine`.
    hand: Mutex<()>,
    told: Mutex<HashMap<String, Told>>,
    notes: Mutex<Vec<String>>,
    wake: watch::Sender<u64>,
}

impl Default for Together {
    fn default() -> Self {
        Self { mine: Default::default(), hand: Default::default(), told: Default::default(), notes: Default::default(), wake: watch::channel(0).0 }
    }
}

/// What the task that keeps the players in step remembers.
struct Steps {
    /// What the host told last, and when.
    told: Option<(Option<String>, u64, bool, i64, Instant)>,
    /// How much later than asked the sound starts here, learned from earlier starts.
    lead: i64,
    acted: Option<Instant>,
    /// Waiting time after a jump. Grows while jumps do not help.
    wait: Duration,
    /// Checks in a row that were off.
    off: u32,
    learn: bool,
}

impl Default for Steps {
    fn default() -> Self {
        Self { told: None, lead: 150, acted: None, wait: Steps::WAIT, off: 0, learn: false }
    }
}

impl Steps {
    const WAIT: Duration = Duration::from_millis(1200);

    fn act(&mut self) {
        (self.acted, self.off, self.learn) = (Some(Instant::now()), 0, true);
    }
    fn acted_within(&self, d: Duration) -> bool {
        self.acted.is_some_and(|t| t.elapsed() < d)
    }
}

fn waiting(app: &Sonora, m: &Mine) -> String {
    let Some(t) = m.target.as_ref().filter(|_| !m.hosting) else { return String::new() };
    match &t.track {
        _ if t.hidden => format!("You do not have access to the song that {} plays. The next one may work.", m.host),
        None => format!("{} plays nothing from this server now.", m.host),
        Some(id) if app.song_by_id(&m.server, id).is_none_or(|s| !app.is_available(&s)) => "This song is not in your library yet.".into(),
        _ => String::new(),
    }
}

impl Sonora {
    /// The session that this device is in.
    pub fn together(&self) -> Option<Listening> {
        let mine = self.together.mine.lock().unwrap();
        mine.as_ref().map(|m| Listening {
            server: m.server.clone(), hosting: m.hosting, host: m.host.clone(), people: m.people.clone(), waiting: waiting(self, m), held: m.held,
        })
    }

    pub fn invitations(&self) -> Vec<Invitation> {
        let told = self.together.told.lock().unwrap();
        let mut all: Vec<_> = told.iter().flat_map(|(s, t)| t.invitations.iter().map(|i| Invitation { server: s.clone(), session: i.0.clone(), from: i.1.clone() })).collect();
        all.sort_by(|a, b| (&a.server, &a.session).cmp(&(&b.server, &b.session)));
        all
    }

    /// Servers where a session can start now. Others are too old, or an administrator did not turn it on.
    pub fn together_servers(&self) -> Vec<String> {
        self.servers().into_iter().filter(|s| s.user.read().unwrap().together.is_some() && s.problem.read().unwrap().is_empty()).map(|s| s.config.id.clone()).collect()
    }

    /// Another device of this person is in a session of this server.
    pub fn together_elsewhere(&self, server: &str) -> bool {
        self.together.told.lock().unwrap().get(server).is_some_and(|t| t.elsewhere)
    }

    /// Whether others may invite this person, or nothing where there are no sessions.
    pub fn welcomes_invitations(&self, server: &str) -> Option<bool> {
        self.server(server).ok()?.user.read().unwrap().together.as_ref().map(|t| t.invitations)
    }

    pub async fn welcome_invitations(&self, server: &str, on: bool) -> Result<()> {
        let s = self.server(server)?;
        s.request(Method::PUT, "/me/invitations", Some(json!({"on": on}))).await?;
        if let Some(t) = &mut s.user.write().unwrap().together {
            t.invitations = on;
        }
        self.emit(Event::Together);
        Ok(())
    }

    /// Sentences for the person that were not shown yet.
    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.together.notes.lock().unwrap())
    }

    pub(super) fn note(&self, text: impl Into<String>) {
        self.together.notes.lock().unwrap().push(text.into());
        self.emit(Event::Together);
    }

    fn ask_server(&self, server: &str, ask: Value) -> Result<()> {
        let links = self.links.read().unwrap();
        let l = links.iter().find(|l| l.server.config.id == server).ok_or_else(|| anyhow!("This server was removed."))?;
        ensure!(l.server.problem.read().unwrap().is_empty(), "The server cannot be reached.");
        // An older server would close the connection.
        ensure!(l.server.user.read().unwrap().together.is_some(), "Listening together is not turned on for this server.");
        l.outgoing.try_send(json!({"type": "together", "ask": ask})).map_err(|_| anyhow!("The connection is busy. Try again."))
    }

    fn ask_mine(&self, ask: Value) -> Result<()> {
        let server = self.together.mine.lock().unwrap().as_ref().map(|m| m.server.clone());
        self.ask_server(&server.ok_or_else(|| anyhow!("This is over already."))?, ask)
    }

    pub fn start_together(&self, server: &str) -> Result<()> {
        self.free()?;
        ensure!(self.controlling().is_none(), "Stop controlling the other device first.");
        self.ask_server(server, json!({"action": "start"}))
    }

    fn free(&self) -> Result<()> {
        ensure!(self.together.mine.lock().unwrap().is_none(), "You are already listening together. Leave there first.");
        Ok(())
    }

    pub fn invite_person(&self, name: &str) -> Result<()> {
        self.ask_mine(json!({"action": "invite", "name": name}))
    }

    pub fn remove_person(&self, id: i64) -> Result<()> {
        self.ask_mine(json!({"action": "remove", "person": id}))
    }

    pub fn accept(&self, i: &Invitation) -> Result<()> {
        self.free()?;
        self.ask_server(&i.server, json!({"action": "accept", "session": i.session}))
    }

    pub fn decline(&self, i: &Invitation) -> Result<()> {
        self.ask_server(&i.server, json!({"action": "decline", "session": i.session}))
    }

    /// Ends the session as its host, or leaves it as a guest. Works at once, also while the server is away.
    pub fn stop_together(&self) {
        let Some(hosting) = self.together.mine.lock().unwrap().as_ref().map(|m| m.hosting) else { return };
        if let Err(e) = self.ask_mine(json!({"action": if hosting { "end" } else { "leave" }})) {
            tracing::warn!("cannot tell the server: {e:#}");
        }
        self.finish();
    }

    /// Whether someone else decides what plays here.
    pub fn is_guest(&self) -> bool {
        self.together.mine.lock().unwrap().as_ref().is_some_and(|m| !m.hosting)
    }

    /// Fails for a guest, who cannot choose what plays.
    pub(crate) fn own_choice(&self) -> Result<()> {
        match self.together.mine.lock().unwrap().as_ref().filter(|m| !m.hosting) {
            Some(m) => bail!("{} chooses the music. Leave to play something yourself.", m.host),
            None => Ok(()),
        }
    }

    /// Stops or brings back the sound of a guest on this device only. Returns false for everyone else.
    pub fn hold(&self, on: bool) -> bool {
        match self.together.mine.lock().unwrap().as_mut().filter(|m| !m.hosting) {
            Some(m) => m.held = on,
            None => return false,
        }
        if on {
            self.player().set_playing(false);
        }
        self.stir();
        true
    }

    fn stir(&self) {
        self.together.wake.send_modify(|n| *n += 1);
        self.emit(Event::Together);
    }

    /// A server told all it knows about sessions for this device.
    pub(super) fn told(&self, server: &str, v: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let invitations = v["invitations"].as_array().into_iter().flatten().map(|i| (text(&i["session"]), text(&i["from"]))).collect();
        self.together.told.lock().unwrap().insert(server.into(), Told { invitations, elsewhere: v["elsewhere"] == true });
        let s = &v["session"];
        let current = self.together.mine.lock().unwrap().as_ref().map(|m| (m.server.clone(), m.id.clone()));
        let id = text(&s["id"]);
        match current {
            Some((at, _)) if at != server => {
                // One session at a time. This can only happen when two answers crossed.
                if !s.is_null() {
                    let _ = self.ask_server(server, json!({"action": if s["hosting"] == true { "end" } else { "leave" }}));
                }
                return self.stir();
            }
            Some((_, now)) if now != id => self.finish(),
            _ => {}
        }
        if s.is_null() {
            return self.stir();
        }
        let hosting = s["hosting"] == true;
        let people = s["people"].as_array().into_iter().flatten().map(|p| Person { id: p["id"].as_i64().unwrap_or(0), name: text(&p["name"]), joined: p["joined"] == true }).collect();
        let target = (!hosting).then(|| Target::read(&s["play"]));
        let new = self.together.mine.lock().unwrap().is_none();
        {
            let _hand = self.together.hand.lock().unwrap();
            let own = if new && !hosting { Some(self.make_room()) } else { None };
            let mut mine = self.together.mine.lock().unwrap();
            let m = mine.get_or_insert_with(|| Mine { server: server.into(), id, hosting, host: text(&s["host"]), people: vec![], target: None, held: false, down: None, own });
            (m.people, m.target, m.down) = (people, target, None);
        }
        if new {
            self.tell_state();
        }
        self.stir();
    }

    /// Keeps what a new guest was listening to, and makes the player ready for the host's music.
    fn make_room(&self) -> SavedQueue {
        let _ = self.control(None);
        self.leave_speaker();
        let s = self.player().state().borrow().clone();
        self.player().set_playing(false);
        self.player().set_sleep(None);
        self.queue_now(&s)
    }

    /// The connection to a server ended, maybe only for a moment.
    pub(super) fn together_down(&self, server: &str) {
        self.together.told.lock().unwrap().remove(server);
        if let Some(m) = self.together.mine.lock().unwrap().as_mut().filter(|m| m.server == server) {
            m.down.get_or_insert_with(Instant::now);
        }
        self.stir();
    }

    /// A server is not used any more.
    pub(super) fn together_gone(&self, server: &str) {
        self.together.told.lock().unwrap().remove(server);
        if self.together.mine.lock().unwrap().as_ref().is_some_and(|m| m.server == server) {
            self.finish();
        }
    }

    /// Ends the session on this device. A guest gets their own music back, paused.
    fn finish(&self) {
        {
            let _hand = self.together.hand.lock().unwrap();
            let Some(m) = self.together.mine.lock().unwrap().take() else { return };
            if !m.hosting {
                self.player().retain(|_| false);
                if let Some(own) = m.own {
                    self.put_back(&own);
                }
            }
        }
        self.tell_state();
        self.stir();
    }

    /// Tells the server what the host plays.
    fn report(&self, st: &mut Steps, s: &State) {
        let Some(server) = self.together.mine.lock().unwrap().as_ref().filter(|m| m.hosting && m.down.is_none()).map(|m| m.server.clone()) else {
            st.told = None;
            return;
        };
        if s.loading {
            return;
        }
        // Only music that this device plays itself.
        let playing = s.current.as_ref().filter(|_| !s.remote);
        let track = playing.and_then(|i| i.song.sources.iter().find(|c| c.server == server && !c.audiobook && !podcasts::is_episode(&c.track.id))).map(|c| c.track.id.clone());
        let uid = s.current.as_ref().map_or(0, |i| i.uid);
        let tell = st.told.as_ref().is_none_or(|(t, u, p, ms, at)| {
            let expected = ms + if *p { at.elapsed().as_millis() as i64 } else { 0 };
            (t, *u, *p) != (&track, uid, s.playing) || (s.position_ms - expected).abs() > 300 || (s.playing && at.elapsed() > REMIND)
        });
        if tell && self.ask_server(&server, json!({"action": "play", "track": track, "positionMs": s.position_ms, "playing": s.playing})).is_ok() {
            st.told = Some((track, uid, s.playing, s.position_ms, Instant::now()));
        }
    }

    /// Brings a guest's player in step with the host. `fresh` says that the position in `s` was just measured.
    fn follow(&self, st: &mut Steps, s: &State, fresh: bool) {
        let p = self.player();
        let _hand = self.together.hand.lock().unwrap();
        let Some((server, t, held)) = self.together.mine.lock().unwrap().as_ref().and_then(|m| Some((m.server.clone(), m.target.clone()?, m.held))) else { return };
        if held {
            if s.playing {
                p.set_playing(false);
            }
            return;
        }
        let Some(song) = t.track.as_ref().and_then(|id| self.song_by_id(&server, id)).filter(|s| self.is_available(s)) else {
            p.retain(|_| false); // silence until the next song
            return;
        };
        // The player needs a moment to show what it was told to do.
        if s.loading || st.acted_within(Duration::from_millis(500)) {
            return;
        }
        let (want, end) = (t.position(), song.track().duration_ms);
        if s.current.as_ref().is_none_or(|i| i.song.key != song.key) {
            if !t.playing {
                p.retain(|_| false);
                p.restore(vec![(song, 0)], 0, want.min(end), false, Repeat::Off);
                st.act();
            } else if want + st.lead < end - 1000 {
                p.take_over(vec![(song, 0)], 0, want + st.lead, false, Repeat::Off);
                st.act();
            }
        } else if !t.playing {
            if s.playing {
                p.set_playing(false);
            } else if (s.position_ms - want.min(end)).abs() > OFF {
                p.seek(want.min(end));
                st.act();
            }
        } else if !s.playing {
            // At the end of a song, the host's next one is a moment away. After a failure, this does not try all the time.
            let wait = Duration::from_secs(if s.error.is_some() { 10 } else { 1 });
            if want + st.lead < end - 1000 && !st.acted_within(wait) {
                p.seek(want + st.lead);
                p.set_playing(true);
                st.act();
            }
        } else if fresh && !st.acted_within(st.wait) {
            let off = s.position_ms - want.min(end);
            if off.abs() <= OFF {
                (st.off, st.learn) = (0, false);
                if !st.acted_within(Duration::from_secs(30)) {
                    st.wait = Steps::WAIT;
                }
                return;
            }
            st.off += 1;
            if st.off < 3 || want >= end - 2000 {
                return;
            }
            if st.learn {
                st.lead = (st.lead - off).clamp(0, 5000);
                st.wait = (st.wait * 2).min(Duration::from_secs(20));
            }
            p.seek(want + st.lead);
            st.act();
        }
    }
}

/// Keeps the players of a session in step, for as long as the app runs.
pub(super) async fn keep(app: Weak<Sonora>) {
    let Some((mut player, mut wake)) = app.upgrade().map(|a| (a.player().state(), a.together.wake.subscribe())) else { return };
    let (mut st, mut session) = (Steps::default(), None);
    loop {
        let now = {
            let Some(a) = app.upgrade() else { return };
            a.together.mine.lock().unwrap().as_ref().map(|m| (m.id.clone(), m.hosting, m.down))
        };
        let active = now.is_some();
        if now.as_ref().map(|n| &n.0) != session.as_ref() {
            (st, session) = (Steps::default(), now.as_ref().map(|n| n.0.clone()));
        }
        let fresh = tokio::select! {
            r = player.changed(), if active => if r.is_err() { return } else { true },
            r = wake.changed() => if r.is_err() { return } else { false },
            _ = tokio::time::sleep(Duration::from_millis(500)), if active => false,
        };
        let Some(a) = app.upgrade() else { return };
        let Some((_, hosting, down)) = now else { continue };
        if down.is_some_and(|d| d.elapsed() > GONE) {
            a.finish();
            a.note("The connection to the server was lost, so listening together ended.");
            continue;
        }
        let s = player.borrow_and_update().clone();
        if hosting { a.report(&mut st, &s) } else { a.follow(&mut st, &s, fresh) }
    }
}
