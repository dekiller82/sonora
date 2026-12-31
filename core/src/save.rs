//! Saves songs as normal files outside the app. They are the original files, byte for byte.

use crate::downloads::pull;
use crate::library::{Song, Source, Track, album_key};
use crate::podcasts::is_episode;
use crate::sonora::Sonora;
use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{Method, header};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, SystemTime};
use tokio::sync::Notify;

/// Tries in a row without new bytes before giving up on a file.
const TRIES: u32 = 5;

/// The file that is being saved.
#[derive(Default)]
pub(crate) struct Saving {
    received: AtomicU64,
    total: AtomicU64,
    stop: Notify,
}

/// Names that Windows keeps for itself, whatever comes after a dot.
const DEVICES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6",
    "lpt7", "lpt8", "lpt9",
];

/// Makes one file or folder name that every system accepts, and that cannot lead to another folder.
fn clean(name: &str) -> String {
    let name: String = name
        .chars()
        // Marks that turn the direction of the text can hide the real ending of a file.
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    // Long names do not fit in one part of a path, which has room for 255 bytes.
    let mut out = String::new();
    for c in name.trim_start_matches([' ', '.']).chars().take(100) {
        if out.len() + c.len_utf8() > 180 {
            break;
        }
        out.push(c);
    }
    let out = out.trim_end_matches([' ', '.']);
    let stem = out.split('.').next().unwrap_or_default().trim_end().to_lowercase();
    match out {
        "" => "Unknown".into(),
        _ if DEVICES.contains(&stem.as_str()) => format!("_{out}"),
        _ => out.into(),
    }
}

fn numbered(t: &Track, discs: bool) -> String {
    match (t.track_no, discs) {
        (..=0, _) => t.title.clone(),
        (n, true) => format!("{}-{n:02} {}", t.disc_no.max(1), t.title),
        (n, false) => format!("{n:02} {}", t.title),
    }
}

/// Where each song goes in the folder that the person chose, with `/` between folder and file. One song goes there
/// directly. An album gets a folder, and so do other songs, with the given name and in the given order.
fn names(songs: &[&Track], folder: Option<&str>) -> Vec<String> {
    let artist = |t: &Track| if t.artist.trim().is_empty() { t.title.clone() } else { format!("{} - {}", t.artist, t.title) };
    let album = folder.is_none() && songs.windows(2).all(|w| album_key(w[0]) == album_key(w[1]));
    let discs = songs.iter().map(|t| t.disc_no.max(1)).collect::<HashSet<_>>().len() > 1;
    let digits = songs.len().to_string().len().max(2);
    let dir = match songs {
        [] | [_] => String::new(),
        [t, ..] if album => clean(&format!("{} - {}", t.album_artist, t.album)) + "/",
        _ => clean(folder.unwrap_or("Songs")) + "/",
    };
    let mut used: HashMap<String, u32> = HashMap::new();
    songs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let base = clean(&match songs.len() {
                1 => artist(t),
                _ if album => numbered(t, discs),
                _ => format!("{:0digits$} {}", i + 1, artist(t)),
            });
            // Windows and macOS see no difference between small and capital letters.
            let mut name = base.clone();
            while used.contains_key(&name.to_lowercase()) {
                let n = used.entry(base.to_lowercase()).or_insert(1);
                *n += 1;
                name = format!("{base} ({n})");
            }
            used.insert(name.to_lowercase(), 1);
            format!("{dir}{name}.{}", t.ext)
        })
        .collect()
}

impl Sonora {
    /// Servers that let this person save files.
    pub fn servers_to_save_from(&self) -> Vec<String> {
        self.servers().iter().filter(|s| s.user.read().unwrap().save_files).map(|s| s.config.id.clone()).collect()
    }

    /// The copies of a song that may be saved, best first.
    fn savable(&self, song: &Song) -> Vec<Source> {
        let allowed = self.servers_to_save_from();
        // A server must not get programs onto this device.
        song.sources.iter().filter(|c| allowed.contains(&c.server) && sonora_media::EXTENSIONS.contains(&c.track.ext.to_lowercase().as_str())).cloned().collect()
    }

    /// Where these songs would go, by key. Songs that may not be saved are left out.
    pub fn save_names(&self, keys: &[String], folder: Option<&str>) -> Vec<(String, String)> {
        let mut seen = HashSet::new();
        let songs: Vec<(String, Track)> = keys
            .iter()
            .filter(|k| seen.insert(*k))
            .filter_map(|k| self.song(k))
            .filter_map(|s| Some((s.key.clone(), self.copy_to_save(&s)?.track)))
            .collect();
        let tracks: Vec<&Track> = songs.iter().map(|s| &s.1).collect();
        songs.iter().map(|s| s.0.clone()).zip(names(&tracks, folder)).collect()
    }

    /// The best copy that can be had now.
    fn copy_to_save(&self, song: &Song) -> Option<Source> {
        let copies = self.savable(song);
        let here = |c: &&Source| self.download_path(c).exists() || self.server(&c.server).is_ok_and(|s| s.problem.read().unwrap().is_empty());
        copies.iter().find(here).or(copies.first()).cloned()
    }

    /// Bytes of the running file so far, and in total.
    pub fn save_progress(&self) -> (u64, u64) {
        (self.saving.received.load(SeqCst), self.saving.total.load(SeqCst))
    }

    /// Stops the running file.
    pub fn stop_saving(&self) {
        self.saving.stop.notify_waiters();
    }

    /// Writes the original file to `to`. Another file there is only replaced when `replace` is set, and only by a complete one.
    pub async fn save_song(&self, key: &str, to: &Path, replace: bool) -> Result<()> {
        let song = self.song(key).ok_or_else(|| anyhow!("This song is no longer in your library."))?;
        let c = self.copy_to_save(&song).ok_or_else(|| anyhow!("The server does not let you save this song."))?;
        if let Some(dir) = to.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let mut part = OsString::from(to);
        part.push(format!(".{}.part", crate::random_id()));
        let part = std::path::PathBuf::from(part);
        self.saving.received.store(0, SeqCst);
        self.saving.total.store(c.track.size.max(0) as u64, SeqCst);
        let result = async {
            tokio::select! {
                r = self.original(&c, &part) => r?,
                _ = self.saving.stop.notified() => bail!("Stopped."),
            }
            if replace {
                tokio::fs::rename(&part, to).await?;
            } else {
                // Makes the name and fails when it is taken, without a moment in between.
                drop(tokio::fs::File::options().write(true).create_new(true).open(to).await.map_err(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => anyhow!("There is a file with this name already."),
                    _ => e.into(),
                })?);
                if let Err(e) = tokio::fs::rename(&part, to).await {
                    let _ = tokio::fs::remove_file(to).await;
                    return Err(e.into());
                }
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result
    }

    /// Brings the file from the server, or from the downloads when they have the same version.
    async fn original(&self, c: &Source, part: &Path) -> Result<()> {
        let server = self.server(&c.server)?;
        let online = server.problem.read().unwrap().is_empty();
        let url = format!("/tracks/{}/file", c.track.id);
        let here = self.download_path(c);
        let arrived = |n: u64| self.saving.received.store(n, SeqCst);
        if let Ok(m) = tokio::fs::metadata(&here).await {
            // The server knows whether this is still allowed, and whether the file changed after it was downloaded.
            let current = if online {
                let h = server.request(Method::HEAD, &url, None).await?;
                let changed = h.headers().get(header::LAST_MODIFIED).and_then(|v| httpdate::parse_http_date(v.to_str().ok()?).ok());
                m.modified().unwrap_or(SystemTime::UNIX_EPOCH) > changed.unwrap_or(SystemTime::UNIX_EPOCH) && (is_episode(&c.track.id) || m.len() == c.track.size as u64)
            } else {
                true
            };
            if current {
                self.saving.total.store(m.len(), SeqCst);
                let copied = tokio::fs::copy(&here, part).await?;
                ensure!(copied == m.len(), "The file could not be copied completely.");
                tokio::fs::File::options().append(true).open(part).await?.sync_all().await?;
                arrived(copied);
                return Ok(());
            }
        }
        ensure!(online, "The server cannot be reached.");
        ensure!(self.queue.allowed(), "Files are only saved on Wi-Fi. Settings can allow mobile data.");
        let expected = self.file_size(c).await? as u64;
        ensure!(expected > 0, "The server did not tell the size of the file.");
        self.saving.total.store(expected, SeqCst);
        let tag = Mutex::new(String::new());
        let (mut tries, mut most) = (0, 0);
        loop {
            let from = tag.lock().unwrap().clone();
            let Err(e) = pull(&server, &url, part, expected, &from, |t| *tag.lock().unwrap() = t.to_owned(), arrived).await else { return Ok(()) };
            let now = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
            tries = if now > most { 1 } else { tries + 1 };
            most = most.max(now);
            // A refusal of the server does not change by asking again.
            if tries >= TRIES || (e.downcast_ref::<reqwest::Error>().is_none() && e.to_string() != crate::server::UNREACHABLE) {
                return Err(e);
            }
            tracing::warn!("saving a file: {e:#}");
            tokio::time::sleep(Duration::from_secs(1 << tries)).await;
            ensure!(self.queue.allowed(), "The Wi-Fi was left. Settings can allow mobile data.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(artist: &str, album: &str, disc: i32, no: i32, title: &str) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": "x", "library": 1, "title": title, "artist": artist, "album": album, "albumArtist": artist, "trackNo": no, "discNo": disc, "year": 0, "genre": "",
            "durationMs": 1, "codec": "flac", "sampleRate": 1, "bitDepth": 1, "channels": 1, "bitrate": 1, "lossless": true, "gain": null, "albumGain": null,
            "art": "", "added": 0, "size": 1, "ext": "flac"
        }))
        .unwrap()
    }

    #[test]
    fn names_are_safe_everywhere() {
        for (from, to) in [
            ("AC/DC", "AC_DC"), ("..", "Unknown"), ("../../x", "_.._x"), ("C:\\x", "C__x"), ("What?", "What_"), ("Ends. ", "Ends"), ("nul", "_nul"), ("Con.flac", "_Con.flac"),
            ("Console", "Console"), ("a\u{202e}cba", "acba"), ("a\nb", "a_b"), ("", "Unknown"), ("Sigur Rós", "Sigur Rós"),
        ] {
            assert_eq!(clean(from), to, "{from:?}");
        }
        assert!(clean(&"長".repeat(300)).len() <= 180);
    }

    #[test]
    fn songs_get_readable_names() {
        let (a, b, c, other) = (track("Mira", "Copper", 1, 1, "Wire"), track("Mira", "Copper", 1, 2, "Glass"), track("Mira", "Copper", 2, 1, "Wire"), track("Voss", "Tin", 1, 7, "Wire"));
        assert_eq!(names(&[&a], None), ["Mira - Wire.flac"]);
        assert_eq!(names(&[&a, &b], None), ["Mira - Copper/01 Wire.flac", "Mira - Copper/02 Glass.flac"]);
        assert_eq!(names(&[&a, &c], None), ["Mira - Copper/1-01 Wire.flac", "Mira - Copper/2-01 Wire.flac"]);
        assert_eq!(names(&[&other, &a], Some("Road: trip")), ["Road_ trip/01 Voss - Wire.flac", "Road_ trip/02 Mira - Wire.flac"]);
        let (x, y) = (track("Mira", "Copper", 1, 0, "wire"), track("Mira", "Copper", 1, 0, "Wire"));
        assert_eq!(names(&[&x, &y, &y], None), ["Mira - Copper/wire.flac", "Mira - Copper/Wire (2).flac", "Mira - Copper/Wire (3).flac"]);
    }
}
