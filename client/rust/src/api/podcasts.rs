//! Podcasts for the Flutter interface.

use crate::api::app::{SongView, app, run, runtime, view};
use crate::frb_generated::StreamSink;
use anyhow::{Result, anyhow};
use flutter_rust_bridge::frb;
use sonora_core::podcasts::{Episode, ShowOn};
use sonora_core::server::Progress;
use std::collections::{HashMap, HashSet};

pub struct ShowView {
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub link: String,
    pub art: String,
    pub server: String,
    pub categories: Vec<String>,
    pub explicit: bool,
    /// Why the feed could not be read last time. Empty when all is well.
    pub error: String,
    pub followed: bool,
    pub auto_download: bool,
    pub episodes: u32,
    /// When the newest episode came out, in milliseconds since 1970.
    pub latest: i64,
    pub unplayed: u32,
}

pub struct EpisodeView {
    /// The episode as the player and the queue know it.
    pub song: SongView,
    pub show: String,
    pub summary: String,
    pub published: i64,
    pub position_ms: i32,
    pub played: bool,
    pub saved: bool,
    pub season: i32,
    pub number: i32,
    /// full, trailer or bonus
    pub kind: String,
    pub explicit: bool,
}

pub struct FoundShow {
    pub id: String,
    pub url: String,
    pub title: String,
    pub author: String,
    pub image: String,
    pub category: String,
}

/// Sends a number whenever shows, episodes or positions changed.
pub fn podcast_changes(sink: StreamSink<u32>) {
    let mut rx = app().podcasts.changes();
    runtime().spawn(async move {
        loop {
            let n = *rx.borrow_and_update() as u32;
            if sink.add(n).is_err() || rx.changed().await.is_err() {
                return;
            }
        }
    });
}

fn show_view(s: &ShowOn, progress: &HashMap<String, Progress>) -> ShowView {
    let x = &s.show;
    ShowView {
        id: x.id.clone(),
        url: x.url.clone(),
        title: x.title.clone(),
        author: x.author.clone(),
        description: x.description.clone(),
        link: x.link.clone(),
        art: x.art.clone(),
        server: s.server.clone(),
        categories: x.categories.clone(),
        explicit: x.explicit,
        error: x.error.clone(),
        followed: x.followed > 0,
        auto_download: app().auto_downloads(&x.id),
        episodes: x.episodes.len() as u32,
        latest: x.episodes.iter().map(|e| e.published).max().unwrap_or(0),
        unplayed: x.episodes.iter().filter(|e| !progress.get(&e.id).is_some_and(|p| p.played)).count() as u32,
    }
}

/// Every known show, also ones that were only opened.
pub fn shows() -> Vec<ShowView> {
    let progress = app().episode_progress();
    app().shows().iter().map(|s| show_view(s, &progress)).collect()
}

fn views<'a>(list: impl Iterator<Item = (&'a ShowOn, &'a Episode)>, progress: &HashMap<String, Progress>, saved: &HashSet<String>) -> Vec<EpisodeView> {
    list.filter_map(|(s, e)| {
        let p = progress.get(&e.id);
        Some(EpisodeView {
            song: view(&*app().song(&e.id)?),
            show: s.show.id.clone(),
            summary: e.summary.clone(),
            published: e.published,
            position_ms: p.map_or(0, |p| p.position_ms) as i32,
            played: p.is_some_and(|p| p.played),
            saved: saved.contains(&e.id),
            season: e.season as i32,
            number: e.number as i32,
            kind: e.kind.clone(),
            explicit: e.explicit,
        })
    })
    .collect()
}

/// The episodes of one show, newest first.
pub fn episodes(show: String) -> Vec<EpisodeView> {
    let shows = app().shows();
    let of = shows.iter().filter(|s| s.show.id == show).flat_map(|s| s.show.episodes.iter().map(move |e| (s, e)));
    views(of, &app().episode_progress(), &app().liked())
}

pub enum EpisodeList {
    /// From followed shows, newest first.
    New,
    /// Started but not finished, last heard first.
    Continue,
    /// "Your Episodes", last saved first.
    Saved,
    Downloaded,
}

pub fn episode_list(list: EpisodeList) -> Vec<EpisodeView> {
    let (shows, progress, liked) = (app().shows(), app().episode_progress(), app().liked_at());
    let mut all: Vec<_> = shows.iter().flat_map(|s| s.show.episodes.iter().map(move |e| (s, e))).collect();
    match list {
        EpisodeList::New => {
            all.retain(|(s, e)| s.show.followed > 0 && !progress.get(&e.id).is_some_and(|p| p.played));
            all.sort_by_key(|(_, e)| std::cmp::Reverse(e.published));
            all.truncate(200);
        }
        EpisodeList::Continue => {
            all.retain(|(_, e)| progress.get(&e.id).is_some_and(|p| !p.played && p.position_ms > 0));
            all.sort_by_key(|(_, e)| std::cmp::Reverse(progress[&e.id].at));
        }
        EpisodeList::Saved => {
            all.retain(|(_, e)| liked.contains_key(&e.id));
            all.sort_by_key(|(_, e)| std::cmp::Reverse(liked[&e.id]));
        }
        EpisodeList::Downloaded => {
            all.retain(|(_, e)| app().song(&e.id).is_some_and(|s| app().is_downloaded(&s)));
            all.sort_by_key(|(_, e)| std::cmp::Reverse(e.published));
        }
    }
    views(all.into_iter(), &progress, &liked.into_keys().collect())
}

pub async fn search_podcasts(text: String, country: String) -> Result<Vec<FoundShow>> {
    let found = run(async move { app().search_podcasts(&text, &country).await }).await?;
    Ok(found.into_iter().map(|f| FoundShow { id: f.id, url: f.url, title: f.title, author: f.author, image: f.image, category: f.category }).collect())
}

/// Reads a show from the address of its feed, or from a link to the Apple directory. Returns its id.
pub async fn open_show(url: String) -> Result<String> {
    run(async move { app().open_show(&url).await }).await
}

pub async fn follow_show(id: String, on: bool) -> Result<()> {
    run(async move { app().follow_show(&id, on).await }).await
}

pub async fn refresh_show(id: String) -> Result<()> {
    run(async move { app().refresh_show(&id).await }).await
}

pub async fn episode_notes(id: String) -> Result<String> {
    run(async move { app().episode_notes(&id).await }).await
}

pub async fn set_played(ids: Vec<String>, played: bool) -> Result<()> {
    run(async move { app().set_played(&ids, played).await }).await
}

#[frb(sync)]
pub fn set_auto_download(show: String, on: bool) {
    app().set_auto_download(&show, on);
}

/// Saves an episode in "Your Episodes", or removes it.
pub async fn save_episode(id: String, on: bool) -> Result<()> {
    run(async move {
        app().song(&id).ok_or_else(|| anyhow!("This episode is no longer available."))?;
        app().set_liked(&id, on).await?;
        app().podcasts.changed();
        Ok(())
    })
    .await
}
