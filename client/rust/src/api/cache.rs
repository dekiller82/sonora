//! Streamed songs that stay on this device, so that playing them again uses no data.

use super::app::{app, run};
use anyhow::Result;
use flutter_rust_bridge::frb;

/// Megabytes that these songs may take, or 0 when they are not kept.
#[frb(sync)]
pub fn song_cache() -> u32 {
    app().song_cache()
}

/// Less room deletes the songs that were not played for the longest time.
pub async fn set_song_cache(mb: u32) -> Result<()> {
    run(async move { app().set_song_cache(mb) }).await
}

/// Megabytes that they take now.
pub async fn song_cache_used() -> Result<u32> {
    run(async { Ok((app().song_cache_used() / 1_000_000) as u32) }).await
}
