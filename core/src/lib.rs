//! Everything the Sonora apps share: servers, the merged library, downloads and playback.

pub mod cache;
pub mod discover;
pub mod downloads;
pub mod dsp;
pub mod library;
pub mod mixes;
pub mod output;
pub mod player;
pub mod podcasts;

pub mod save;
pub mod smart;
pub mod source;
pub mod speakers;
pub mod tempo;
pub mod update;
mod way;




pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn random_id() -> String {
    hex::encode(rand::random::<[u8; 12]>())
}

pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", random_id()));
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}
pub mod server;
mod sonora;
pub use sonora::*;
