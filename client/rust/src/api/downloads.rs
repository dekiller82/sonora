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
