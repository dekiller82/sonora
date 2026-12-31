//! How songs are kept on this device.

use super::app::app;
use flutter_rust_bridge::frb;
use sonora_core::downloads::Kept;

/// Whether songs may also be downloaded over connections that count data.
#[frb(sync)]
pub fn mobile_downloads() -> bool {
    app().mobile_downloads()
}

#[frb(sync)]
pub fn set_mobile_downloads(on: bool) {
    app().set_mobile_downloads(on);
}

/// Whether downloads are left that wait for a connection that does not count data.
#[frb(sync)]
pub fn downloads_wait() -> bool {
    app().downloads_wait()
}

/// A playlist that stays downloaded: new songs come by themselves, and songs that leave it go away.
pub struct KeptPlaylist {
    /// Empty for the liked songs, which have the id `liked`.
    pub server: String,
    pub id: String,
}

#[frb(sync)]
pub fn kept_playlists() -> Vec<KeptPlaylist> {
    app().kept().into_iter().map(|k| KeptPlaylist { server: k.server, id: k.id }).collect()
}

pub fn keep_playlist(playlist: KeptPlaylist) {
    app().keep(Kept { server: playlist.server, id: playlist.id });
}

/// Deletes the songs again that nothing else needs.
pub fn stop_keeping(server: String, id: String) {
    app().stop_keeping(&server, &id);
}

/// Servers that let this person save songs as files outside the app.
#[frb(sync)]
pub fn servers_to_save_from() -> Vec<String> {
    app().servers_to_save_from()
}

/// Where a song goes in the folder that the person chose.
pub struct SaveName {
    pub key: String,
    /// With `/` between folder and file.
    pub name: String,
}

/// Without `folder` these songs are an album, which gives the folder its name.
pub fn save_names(keys: Vec<String>, folder: Option<String>) -> Vec<SaveName> {
    app().save_names(&keys, folder.as_deref()).into_iter().map(|(key, name)| SaveName { key, name }).collect()
}

/// Writes the original file, byte for byte.
pub async fn save_song(key: String, to: String, replace: bool) -> anyhow::Result<()> {
    app().save_song(&key, std::path::Path::new(&to), replace).await
}

/// How far the running file is, in bytes.
pub struct SaveProgress {
    pub received: i64,
    pub total: i64,
}

#[frb(sync)]
pub fn save_progress() -> SaveProgress {
    let (received, total) = app().save_progress();
    SaveProgress { received: received as i64, total: total as i64 }
}

#[frb(sync)]
pub fn stop_saving() {
    app().stop_saving();
}
