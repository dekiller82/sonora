//! Plays Sonora's music on speakers in the home: Google Cast, Sonos, DLNA and AirPlay.
//!
//! [`Speakers`] finds devices. [`Speakers::connect`] gives a [`Session`], which plays a [`Media`], takes
//! the next one early for gapless playback, and reports back through [`State`] and [`Event`].
//!
//! Cast, Sonos and DLNA speakers fetch the audio themselves, so a small web server in this process hands
//! it to them. The speaker never needs to reach the Sonora server, which may be behind a tunnel. A file
//! is passed on byte for byte when the speaker can play it, and converted as little as possible otherwise.

mod airplay;
mod cast;
mod discover;
mod http;
mod media;
mod relay;
mod render;
mod sonos;
mod upnp;

pub use media::{Audio, Cover, Delivery, Limit, Media, OpenMedia};

use anyhow::{Result, anyhow, bail};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cast,
    /// Several Cast speakers that play in step. They are put together in the Google Home app.
    CastGroup,
    Sonos,
    Dlna,
    AirPlay,
}

/// What a person must do before a speaker accepts Sonora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Pass it to [`Speakers::connect`].
    Password,
    /// The device only accepts paired senders. Its settings must allow everyone on the network.
    OpenAccess,
}

/// One Sonos room in a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Speaker {
    /// Stays the same between runs.
    pub id: String,
    pub name: String,
    pub model: String,
    pub kind: Kind,
    pub address: IpAddr,
    /// What it plays without conversion.
    pub limits: Vec<Limit>,
    /// True when the next song follows without a gap.
    pub gapless: bool,
    /// Rooms that play together, the first one leading. Only for Sonos.
    pub rooms: Vec<Room>,
    pub need: Option<Need>,
    /// False when the same device is also listed through a better system. A device menu can leave it out.
    pub preferred: bool,
    pub(crate) link: Link,
}

#[derive(Clone, Debug)]
pub(crate) enum Link {
    Cast { port: u16 },
    Upnp(Arc<upnp::Device>),
    AirPlay(airplay::Target),
}

impl Speaker {
    /// How a file reaches this speaker, and whether every sample survives.
    pub fn delivery(&self, audio: &Audio) -> Delivery {
        media::deliver(&self.limits, audio)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Debug)]
pub struct State {
    pub status: Status,
    /// [`Media::id`] of the current song.
    pub media: Option<u64>,
    /// How the current song is being sent.
    pub delivery: Option<Delivery>,
    /// From 0 to 1. Unknown until the speaker reports it.
    pub volume: Option<f32>,
    position_ms: i64,
    at: Instant,
}

impl State {
    /// The position right now. It advances between reports from the speaker.
    pub fn position_ms(&self) -> i64 {
        let passed = if self.status == Status::Playing { self.at.elapsed().as_millis() as i64 } else { 0 };
        self.position_ms + passed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A song began, either from [`Session::play`] or because it was next.
    Started { media: u64 },
    /// A song reached its end. `Started` follows when there was a next one.
    Finished { media: u64 },
    /// Playback was ended from outside, for example by another app.
    Stopped { media: u64 },
    Failed { media: u64, message: String },
    /// The connection is gone. The session is over.
    Lost { message: String },
}

#[derive(Debug)]
pub(crate) enum Cmd {
    Play(Box<Media>, i64),
    Next(Option<Box<Media>>),
    Pause,
    Resume,
    Seek(i64),
    Stop,
    Volume(f32),
}

/// A connection to one speaker. Dropping it stops playback.
///
/// The calls return at once. What came of them shows in [`Session::state`] and the events.
pub struct Session {
    pub speaker: Speaker,
    cmds: mpsc::UnboundedSender<Cmd>,
    state: watch::Receiver<State>,
}

impl Session {
    pub fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }
    pub fn play(&self, media: Media, at_ms: i64) {
        self.send(Cmd::Play(Box::new(media), at_ms.max(0)));
    }
    /// Sets or clears the song that follows the current one. Call it after each [`Event::Started`], and
    /// again when the queue changes. It works on every speaker; [`Speaker::gapless`] tells how smoothly.
    pub fn set_next(&self, media: Option<Media>) {
        self.send(Cmd::Next(media.map(Box::new)));
    }
    pub fn pause(&self) {
        self.send(Cmd::Pause);
    }
    pub fn resume(&self) {
        self.send(Cmd::Resume);
    }
    pub fn seek(&self, ms: i64) {
        self.send(Cmd::Seek(ms.max(0)));
    }
    pub fn stop(&self) {
        self.send(Cmd::Stop);
    }
    pub fn set_volume(&self, volume: f32) {
        self.send(Cmd::Volume(volume.clamp(0.0, 1.0)));
    }
    fn send(&self, c: Cmd) {
        let _ = self.cmds.send(c);
    }
}

/// Finds speakers on the local network, for as long as it exists.
pub struct Speakers {
    found: discover::Found,
    relay: Arc<relay::Relay>,
    _search: discover::Search,
}

impl Speakers {
    /// Starts looking. Must run inside a Tokio runtime.
    pub async fn start() -> Result<Self> {
        let me = Self::without_search().await?;
        let _search = discover::Search::start(me.found.clone());
        Ok(Self { _search, ..me })
    }

    /// Uses only speakers given to [`Speakers::add_address`].
    pub async fn without_search() -> Result<Self> {
        Ok(Self { found: Default::default(), relay: relay::Relay::start().await?, _search: Default::default() })
    }

    pub fn list(&self) -> Vec<Speaker> {
        self.found.watch().borrow().clone()
    }

    /// The list, updated as speakers come and go.
    pub fn watch(&self) -> watch::Receiver<Vec<Speaker>> {
        self.found.watch()
    }

    /// Searches again now, for example when the device menu opens.
    pub fn refresh(&self) {
        self.found.refresh();
    }

    /// Adds a speaker that searching cannot find, such as one on another network segment. Takes an IP
    /// address, the address of a UPnP description, `cast://ip:port` or `raop://ip:port`. Returns the ids of what was found there.
    pub async fn add_address(&self, address: &str) -> Result<Vec<String>> {
        let speakers = discover::probe(address.trim()).await?;
        let ids = speakers.iter().map(|s| s.id.clone()).collect();
        speakers.into_iter().for_each(|s| self.found.keep(s));
        Ok(ids)
    }

    /// Connects to a speaker from the list. `password` is only for speakers with [`Need::Password`].
    pub async fn connect(&self, id: &str, password: Option<&str>) -> Result<(Session, mpsc::UnboundedReceiver<Event>)> {
        let speaker = self.get(id)?;
        let (cmds, rx) = mpsc::unbounded_channel();
        let (events, event_rx) = mpsc::unbounded_channel();
        let state = watch::channel(State {
            status: Status::Idle,
            media: None,
            delivery: None,
            volume: None,
            position_ms: 0,
            at: Instant::now(),
        });
        let out = Out { state: state.0, events };
        let cmds_in = Cmds { rx, put_back: None };
        let relay = self.relay.clone();
        let wait = Duration::from_secs(12);
        let slow = |_| anyhow!("{} does not answer.", speaker.name);
        match &speaker.link {
            Link::Cast { port } => tokio::time::timeout(wait, cast::connect(speaker.clone(), *port, relay, cmds_in, out)).await.map_err(slow)??,
            Link::Upnp(d) => tokio::time::timeout(wait, upnp::connect(speaker.clone(), d.clone(), relay, cmds_in, out)).await.map_err(slow)??,
            Link::AirPlay(t) => tokio::time::timeout(wait, airplay::connect(speaker.clone(), t.clone(), password.filter(|_| speaker.need == Some(Need::Password)), cmds_in, out)).await.map_err(slow)??,
        }
        Ok((Session { speaker, cmds, state: state.1 }, event_rx))
    }

    /// Every Sonos room, for choosing which ones play together.
    pub fn sonos_rooms(&self) -> Vec<Room> {
        let mut rooms: Vec<Room> = self.list().into_iter().flat_map(|s| s.rooms).collect();
        rooms.sort_by(|a, b| a.name.cmp(&b.name));
        rooms
    }

    /// Makes the Sonos group of `id` consist of its leading room and `rooms`.
    pub async fn set_sonos_rooms(&self, id: &str, rooms: &[String]) -> Result<()> {
        let speaker = self.get(id)?;
        let Link::Upnp(d) = &speaker.link else { bail!("Only Sonos rooms can be grouped here.") };
        sonos::set_rooms(&speaker, d, &self.list(), rooms).await?;
        for s in discover::describe(&d.location).await? {
            self.found.put(s);
        }
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Speaker> {
        self.list().into_iter().find(|s| s.id == id).ok_or_else(|| anyhow!("This speaker is no longer on the network."))
    }
}

/// Where a connection reports what happens.
pub(crate) struct Out {
    state: watch::Sender<State>,
    events: mpsc::UnboundedSender<Event>,
}

impl Out {
    pub fn event(&self, e: Event) {
        let _ = self.events.send(e);
    }

    pub fn failed(&self, media: u64, message: impl Into<String>) {
        self.idle();
        self.event(Event::Failed { media, message: message.into() });
    }

    pub fn status(&self, status: Status) {
        self.state.send_if_modified(|s| {
            if s.status == status {
                return false;
            }
            s.position_ms = s.position_ms();
            s.at = Instant::now();
            s.status = status;
            true
        });
    }

    pub fn song(&self, media: u64, delivery: Delivery, position_ms: i64, status: Status) {
        self.state.send_modify(|s| {
            *s = State { status, media: Some(media), delivery: Some(delivery), volume: s.volume, position_ms, at: Instant::now() }
        });
    }

    pub fn idle(&self) {
        self.state.send_modify(|s| *s = State { status: Status::Idle, media: None, delivery: None, volume: s.volume, position_ms: 0, at: Instant::now() });
    }

    /// Takes over a reported position. A report within `slack` of the running clock changes nothing, so
    /// speakers that only count whole seconds do not make the seek bar jump.
    pub fn position(&self, ms: i64, slack: i64) {
        self.state.send_if_modified(|s| {
            let jump = (s.position_ms() - ms).abs() > slack;
            if jump {
                s.position_ms = ms;
                s.at = Instant::now();
            }
            jump
        });
    }

    pub fn volume(&self, v: f32) {
        self.state.send_if_modified(|s| {
            let new = s.volume.is_none_or(|old| (old - v).abs() > 0.001);
            s.volume = Some(v);
            new
        });
    }

    pub fn position_ms(&self) -> i64 {
        self.state.borrow().position_ms()
    }

    pub fn status_is(&self, s: Status) -> bool {
        self.state.borrow().status == s
    }
}

/// Commands from the app. Dragging a slider sends many, so only the last of a run is kept.
pub(crate) struct Cmds {
    rx: mpsc::UnboundedReceiver<Cmd>,
    put_back: Option<Cmd>,
}

impl Cmds {
    /// `None` when the session was dropped. Safe to cancel.
    pub async fn next(&mut self) -> Option<Cmd> {
        let mut c = match self.put_back.take() {
            Some(c) => c,
            None => self.rx.recv().await?,
        };
        while let Ok(n) = self.rx.try_recv() {
            match (&c, &n) {
                (Cmd::Volume(_), Cmd::Volume(_)) | (Cmd::Seek(_), Cmd::Seek(_)) | (Cmd::Next(_), Cmd::Next(_)) | (_, Cmd::Play(..)) if !(matches!(c, Cmd::Volume(_)) && matches!(n, Cmd::Play(..))) => c = n,
                _ => {
                    self.put_back = Some(n);
                    break;
                }
            }
        }
        Some(c)
    }
}
