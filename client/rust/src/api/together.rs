//! Listening together with other people on one server.

use super::app::{app, run};
use anyhow::Result;
use flutter_rust_bridge::frb;

pub struct PersonView {
    /// For [`remove_person`]. Only the host gets these.
    pub id: i64,
    pub name: String,
    /// False while the invitation waits for an answer.
    pub joined: bool,
}

pub struct TogetherView {
    pub server: String,
    pub hosting: bool,
    pub host: String,
    /// The others, without the host.
    pub people: Vec<PersonView>,
    /// Why a guest hears nothing. Empty while there is something to hear.
    pub waiting: String,
    /// The guest stopped the sound on this device only.
    pub held: bool,
}

pub struct InvitationView {
    pub server: String,
    pub session: String,
    pub from: String,
}

/// The session that this device is in.
#[frb(sync)]
pub fn together() -> Option<TogetherView> {
    app().together().map(|t| TogetherView {
        server: t.server,
        hosting: t.hosting,
        host: t.host,
        people: t.people.into_iter().map(|p| PersonView { id: p.id, name: p.name, joined: p.joined }).collect(),
        waiting: t.waiting,
        held: t.held,
    })
}

#[frb(sync)]
pub fn invitations() -> Vec<InvitationView> {
    app().invitations().into_iter().map(|i| InvitationView { server: i.server, session: i.session, from: i.from }).collect()
}

/// Servers where a session can start now.
#[frb(sync)]
pub fn together_servers() -> Vec<String> {
    app().together_servers().into_iter().filter(|s| !app().together_elsewhere(s)).collect()
}

/// Whether others may invite this person, or nothing where there are no sessions.
#[frb(sync)]
pub fn welcomes_invitations(server: String) -> Option<bool> {
    app().welcomes_invitations(&server)
}

pub async fn welcome_invitations(server: String, on: bool) -> Result<()> {
    run(async move { app().welcome_invitations(&server, on).await }).await
}

/// Sentences for the person that were not shown yet.
#[frb(sync)]
pub fn take_notes() -> Vec<String> {
    app().take_notes()
}

pub fn start_together(server: String) -> Result<()> {
    app().start_together(&server)
}

pub fn invite_person(name: String) -> Result<()> {
    app().invite_person(&name)
}

pub fn remove_person(id: i64) -> Result<()> {
    app().remove_person(id)
}

pub fn accept_invitation(server: String, session: String) -> Result<()> {
    app().accept(&sonora_core::Invitation { server, session, from: String::new() })
}

pub fn decline_invitation(server: String, session: String) -> Result<()> {
    app().decline(&sonora_core::Invitation { server, session, from: String::new() })
}

/// Ends the session as its host, or leaves it as a guest.
pub fn stop_together() {
    app().stop_together();
}
