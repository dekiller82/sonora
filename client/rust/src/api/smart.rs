//! Playlists that fill themselves from rules.

use super::app::{app, run};
use anyhow::Result;
use flutter_rust_bridge::frb;
use sonora_core::smart::{Age, Rules, Sort};

/// How long ago something was: within these days, or longer ago, which includes never.
#[derive(Clone)]
pub struct SmartAge {
    pub days: u32,
    pub longer: bool,
}

#[derive(Clone, Copy)]
pub enum SmartSort {
    Added,
    Title,
    Artist,
    Year,
    Plays,
    Played,
    Random,
}

/// A song must match every rule that is set.
#[derive(Clone)]
pub struct SmartRules {
    /// Only liked songs, or only others.
    pub liked: Option<bool>,
    /// One of these. Empty means all.
    pub genres: Vec<String>,
    pub year_from: Option<i32>,
    pub year_to: Option<i32>,
    pub added: Option<SmartAge>,
    pub plays_from: Option<u32>,
    pub plays_to: Option<u32>,
    pub played: Option<SmartAge>,
    pub sort: SmartSort,
    pub backward: bool,
    pub limit: Option<u32>,
}

pub struct SmartPlaylistInfo {
    pub id: String,
    pub server: String,
    pub name: String,
    /// Seconds since 1970.
    pub updated: i32,
    /// Nothing when a newer app made it, with rules that this one does not know.
    pub rules: Option<SmartRules>,
}

fn age(a: Option<SmartAge>) -> Option<Age> {
    a.map(|a| Age { days: a.days, longer: a.longer })
}

fn age_view(a: Option<Age>) -> Option<SmartAge> {
    a.map(|a| SmartAge { days: a.days, longer: a.longer })
}

fn rules(r: SmartRules) -> Rules {
    let sort = match r.sort {
        SmartSort::Added => Sort::Added,
        SmartSort::Title => Sort::Title,
        SmartSort::Artist => Sort::Artist,
        SmartSort::Year => Sort::Year,
        SmartSort::Plays => Sort::Plays,
        SmartSort::Played => Sort::Played,
        SmartSort::Random => Sort::Random,
    };
    Rules {
        liked: r.liked, genres: r.genres, year_from: r.year_from, year_to: r.year_to, added: age(r.added), plays_from: r.plays_from,
        plays_to: r.plays_to, played: age(r.played), sort, backward: r.backward, limit: r.limit,
    }
}

fn rules_view(r: Rules) -> SmartRules {
    let sort = match r.sort {
        Sort::Added => SmartSort::Added,
        Sort::Title => SmartSort::Title,
        Sort::Artist => SmartSort::Artist,
        Sort::Year => SmartSort::Year,
        Sort::Plays => SmartSort::Plays,
        Sort::Played => SmartSort::Played,
        Sort::Random => SmartSort::Random,
    };
    SmartRules {
        liked: r.liked, genres: r.genres, year_from: r.year_from, year_to: r.year_to, added: age_view(r.added), plays_from: r.plays_from,
        plays_to: r.plays_to, played: age_view(r.played), sort, backward: r.backward, limit: r.limit,
    }
}

pub fn smart_playlists() -> Vec<SmartPlaylistInfo> {
    app().smart_playlists().into_iter().map(|p| SmartPlaylistInfo { id: p.id, server: p.server, name: p.name, updated: (p.updated / 1000) as i32, rules: p.rules.map(rules_view) }).collect()
}

/// Servers that can keep such playlists, the person's first one first.
#[frb(sync)]
pub fn smart_servers() -> Vec<String> {
    app().smart_servers()
}

/// Keys of the songs that match now. `fresh` first asks the servers what was played.
pub async fn fill_smart(rules: SmartRules, fresh: bool) -> Result<Vec<String>> {
    let rules = self::rules(rules);
    run(async move { Ok(app().fill(&rules, fresh).await) }).await
}

/// The genres in the library.
pub fn genres() -> Vec<String> {
    app().genres()
}

/// Makes one without `id`, and changes one otherwise.
pub async fn save_smart(server: String, id: Option<String>, name: Option<String>, rules: Option<SmartRules>) -> Result<()> {
    let rules = rules.map(self::rules);
    run(async move { app().save_smart(&server, id.as_deref(), name.as_deref(), rules.as_ref()).await }).await
}

pub async fn delete_smart(server: String, id: String) -> Result<()> {
    run(async move { app().delete_smart(&server, &id).await }).await
}
