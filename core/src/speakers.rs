//! Connects the player to the speakers in the home.

use crate::player::{Item, Remote, RemoteEvent, RemoteState, RemoteStatus};
use crate::source::HttpSource;
use crate::{Event, Sonora};
use anyhow::{Result, anyhow, ensure};
use reqwest::Method;
use sonora_media::source::MediaSource;
use sonora_speakers::{Audio, Cover, Event as Happened, Media, OpenMedia, Session, Speaker, Speakers, Status};
pub use sonora_speakers::{Kind, Need};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{OnceCell, mpsc::UnboundedReceiver};

#[derive(Default)]
pub struct Home {
    found: OnceCell<Arc<Speakers>>,
    /// The speaker in use, and a number for that connection.
    playing_on: Mutex<Option<(u64, Speaker)>>,
}

#[derive(Clone, Debug)]
pub struct SpeakerView {
    pub id: String,
    pub name: String,
    pub model: String,
    pub kind: Kind,
    pub need: Option<Need>,
    /// The music plays there now.
    pub active: bool,
}

struct Link {
    app: Weak<Sonora>,
    number: u64,
    session: Session,
    events: UnboundedReceiver<Happened>,
}

impl Remote for Link {
    fn play(&mut self, item: &Item, at_ms: i64) -> Result<()> {
        self.session.play(self.media(item)?, at_ms);
        Ok(())
    }
    fn set_next(&mut self, item: Option<&Item>) {
        self.session.set_next(item.and_then(|i| self.media(i).ok()));
    }
    fn set_playing(&mut self, on: bool) {
        if on { self.session.resume() } else { self.session.pause() }
    }
    fn seek(&mut self, ms: i64) {
        self.session.seek(ms);
    }
    fn set_volume(&mut self, v: f32) {
        self.session.set_volume(v);
    }
    fn state(&mut self) -> RemoteState {
        let s = self.session.state().borrow().clone();
        let status = match s.status {
            Status::Idle => RemoteStatus::Idle,
            Status::Loading => RemoteStatus::Loading,
            Status::Playing => RemoteStatus::Playing,
            Status::Paused => RemoteStatus::Paused,
        };
        RemoteState { status, position_ms: s.position_ms(), volume: s.volume }
    }
    fn event(&mut self) -> Option<RemoteEvent> {
        Some(match self.events.try_recv().ok()? {
            Happened::Started { media } => RemoteEvent::Started(media),
            Happened::Finished { media } => RemoteEvent::Finished(media),
            Happened::Stopped { .. } => RemoteEvent::Stopped,
            Happened::Failed { media, message } => RemoteEvent::Failed(media, message),
            Happened::Lost { message } => RemoteEvent::Lost(message),
        })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            // By now another speaker may have taken over.
            app.home.playing_on.lock().unwrap().take_if(|p| p.0 == self.number);
            app.emit(Event::Devices);
        }
    }
}

impl Link {
    fn media(&self, item: &Item) -> Result<Media> {
        let app = self.app.upgrade().ok_or_else(|| anyhow!("closing"))?;
        let t = item.song.track().clone();
        let song = item.song.clone();
        let weak = self.app.clone();
        let open: OpenMedia = Arc::new(move || weak.upgrade().ok_or_else(|| anyhow!("closing"))?.reader(&song));
        // The picture and the link are extras, so the music does not wait long for them.
        let extras = async {
            let art = song_art(&app, item);
            let link = home_link(&app, item);
            let short = Duration::from_secs(3);
            let (art, link) = tokio::join!(tokio::time::timeout(short, art), tokio::time::timeout(short, link));
            (art.ok().flatten(), link.ok().flatten())
        };
        let (cover, direct) = app.rt.block_on(extras);
        Ok(Media {
            id: item.uid,
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            cover,
            audio: Audio {
                bits: if t.lossless { t.bit_depth.max(0) as u32 } else { 0 },
                codec: t.codec,
                ext: t.ext,
                rate: t.sample_rate.max(0) as u32,
                channels: t.channels.max(0) as u32,
                duration_ms: t.duration_ms,
                lossless: t.lossless,
            },
            open,
            direct,
        })
    }
}

async fn song_art(app: &Sonora, item: &Item) -> Option<Cover> {
    let c = item.song.sources.iter().find(|c| !c.track.art.is_empty())?;
    let bytes = app.artwork(&c.server, &c.track.art, 640).await.ok()?;
    let mime = if bytes.starts_with(b"\x89PNG") { "image/png" } else { "image/jpeg" };
    Some(Cover { mime: mime.into(), bytes: bytes.into() })
}

/// A link that works without signing in, when the server is on the home network.
async fn home_link(app: &Sonora, item: &Item) -> Option<String> {
    for c in &item.song.sources {
        let s = app.server(&c.server).ok()?;
        let Some(base) = s.plain() else { continue };
        let host = reqwest::Url::parse(&base).ok()?.host_str()?.parse::<std::net::Ipv4Addr>().ok();
        if host.is_some_and(|h| h.is_private()) {
            let v: serde_json::Value = s.request(Method::POST, &format!("/tracks/{}/link", c.track.id), None).await.ok()?.json().await.ok()?;
            return Some(format!("{base}{}", v["path"].as_str()?));
        }
    }
    None
}

impl Sonora {
    /// Opens the original file, from this device when it was downloaded.
    fn reader(&self, song: &crate::library::Song) -> Result<Box<dyn MediaSource>> {
        for c in &song.sources {
            if let Ok(f) = std::fs::File::open(self.download_path(c)) {
                return Ok(Box::new(f));
            }
        }
        let c = song.sources.iter().find(|c| self.server(&c.server).is_ok_and(|s| s.problem.read().unwrap().is_empty())).unwrap_or(&song.sources[0]);
        let s = self.server(&c.server)?;
        let base = s.base();
        let url = format!("{base}/api/v1/tracks/{}/stream", c.track.id);
        let size = self.rt.block_on(self.file_size(c))? as u64;
        Ok(Box::new(HttpSource::new(s.http.clone(), self.rt.clone(), url, s.config.token.clone(), size, Default::default())))
    }

    /// Looks for speakers. The first call starts the search, which then goes on in the background.
    pub async fn find_speakers(self: &Arc<Self>) -> Result<()> {
        let me = Arc::downgrade(self);
        let s = self
            .home
            .found
            .get_or_try_init(|| async move {
                let s = Arc::new(Speakers::start().await?);
                let mut list = s.watch();
                tokio::spawn(async move {
                    while list.changed().await.is_ok() {
                        let Some(app) = me.upgrade() else { return };
                        app.emit(Event::Devices);
                    }
                });
                Ok::<_, anyhow::Error>(s)
            })
            .await?;
        s.refresh();
        Ok(())
    }

    /// Adds a speaker that searching cannot find, by its address.
    pub async fn add_speaker(self: &Arc<Self>, address: &str) -> Result<()> {
        self.find_speakers().await?;
        let found = self.home.found.get().expect("started above").add_address(address).await?;
        if found.is_empty() { Err(anyhow!("No speaker answers at this address.")) } else { Ok(()) }
    }

    pub fn speakers(&self) -> Vec<SpeakerView> {
        let active = self.home.playing_on.lock().unwrap().clone().map(|p| p.1);
        let mut list = self.home.found.get().map(|s| s.list()).unwrap_or_default();
        list.retain(|s| s.preferred || active.as_ref().is_some_and(|a| a.id == s.id));
        if let Some(a) = active.as_ref().filter(|a| !list.iter().any(|s| s.id == a.id)) {
            list.push(a.clone());
        }
        list.sort_by_key(|s| s.name.to_lowercase());
        list.into_iter()
            .map(|s| SpeakerView { active: active.as_ref().is_some_and(|a| a.id == s.id), id: s.id, name: s.name, model: s.model, kind: s.kind, need: s.need })
            .collect()
    }

    /// Moves playback to a speaker.
    pub async fn use_speaker(self: &Arc<Self>, id: &str, password: Option<&str>) -> Result<()> {
        ensure!(self.together().is_none(), "Listening together works only on the device itself. Stop it first.");
        let home = self.home.found.get().ok_or_else(|| anyhow!("This speaker is no longer on the network."))?;
        let (session, events) = home.connect(id, password).await?;
        let number = rand::random();
        *self.home.playing_on.lock().unwrap() = Some((number, session.speaker.clone()));
        self.player().set_remote(Some(Box::new(Link { app: Arc::downgrade(self), number, session, events })));
        self.emit(Event::Devices);
        Ok(())
    }

    /// Plays on this device again.
    pub fn leave_speaker(&self) {
        if self.player().state().borrow().remote {
            self.player().set_remote(None);
        }
    }
}
