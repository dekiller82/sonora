//! Finds, checks and installs new versions. The server and the apps share this.
//!
//! A release has one feed file: a signature in hex, a line break, then the JSON of [`Release`].
//! The signature covers the JSON, and the JSON has the hash of every download, so a file that was
//! changed anywhere on its way is refused.

use anyhow::{Context, Result, anyhow, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Where the feed of the newest release is.
const FEED: &str = "https://github.com/dekiller82/sonora/releases/latest/download/latest";
/// Public half of the key that signs releases, in hex. release.yml checks that the two halves match.
const KEY: &str = "9c577648e8556037635ec98a7de20cfeae37a91b3bf5df389a02359e40995073";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    #[serde(default)]
    pub notes: String,
    /// For example 2027-01-31.
    #[serde(default)]
    pub date: String,
    /// Downloads by file name.
    pub files: BTreeMap<String, File>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Debug builds can use another feed, which is how the tests update a real server.
fn setting(name: &str, built_in: &str) -> String {
    if cfg!(debug_assertions) {
        return std::env::var(name).unwrap_or_else(|_| built_in.into());
    }
    built_in.into()
}

/// False for builds that have no place to get updates from.
pub fn configured() -> bool {
    !setting("SONORA_UPDATE_FEED", FEED).is_empty() && !setting("SONORA_UPDATE_KEY", KEY).is_empty()
}

/// The system and processor in the names of the downloads.
pub fn platform() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    if cfg!(target_os = "macos") { "macos-universal".into() } else { format!("{}-{arch}", std::env::consts::OS) }
}

#[allow(deprecated)] // the ring provider builds on every system we target
pub fn client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

async fn send(url: &str) -> Result<reqwest::Response> {
    client()?.get(url).send().await.map_err(|_| anyhow!("The update service cannot be reached."))
}

async fn get(url: &str) -> Result<reqwest::Response> {
    let r = send(url).await?;
    ensure!(r.status().is_success(), "The update service answered with an error ({}).", r.status());
    Ok(r)
}

/// Reads a feed after checking who signed it.
pub fn open_feed(feed: &[u8], key: &str) -> Result<Release> {
    let refused = || anyhow!("The update information is not signed by Sonora, so it was refused.");
    let split = feed.iter().position(|b| *b == b'\n').ok_or_else(refused)?;
    let (signature, json) = (hex::decode(feed[..split].trim_ascii()).map_err(|_| refused())?, &feed[split + 1..]);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, hex::decode(key)?)
        .verify(json, &signature)
        .map_err(|_| refused())?;
    serde_json::from_slice(json).context("The update information cannot be read.")
}

/// The newest release, when it is newer than this program and has the named file.
pub async fn check(file: &str) -> Result<Option<Release>> {
    ensure!(configured(), "This build has no update service yet.");
    let mut r = send(&setting("SONORA_UPDATE_FEED", FEED)).await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // nothing is published yet
    }
    ensure!(r.status().is_success(), "The update service answered with an error ({}).", r.status());
    let mut feed = vec![];
    while let Some(b) = r.chunk().await.map_err(|_| anyhow!("The update service cannot be reached."))? {
        feed.extend_from_slice(&b);
        ensure!(feed.len() < 1 << 20, "The update information cannot be read.");
    }
    let release = open_feed(&feed, &setting("SONORA_UPDATE_KEY", KEY))?;
    Ok((release.version > Version::parse(VERSION)? && release.files.contains_key(file)).then_some(release))
}

/// Downloads a file and checks its hash. `progress` gets the bytes received so far.
pub async fn download(file: &File, to: &Path, progress: impl Fn(u64)) -> Result<()> {
    let mut r = get(&file.url).await?;
    let mut out = tokio::fs::File::create(to).await.with_context(|| format!("cannot write {}", to.display()))?;
    let (mut hash, mut got) = (Sha256::new(), 0);
    while let Some(b) = r.chunk().await.map_err(|_| anyhow!("The download was interrupted. Try again."))? {
        got += b.len() as u64;
        ensure!(got <= file.size, "The download is not the expected file, so it was refused.");
        hash.update(&b);
        out.write_all(&b).await?;
        progress(got);
    }
    out.sync_all().await?;
    ensure!(got == file.size && hex::encode(hash.finalize()) == file.sha256, "The download is not the expected file, so it was refused.");
    Ok(())
}

/// Working folder for an update. It is next to the installed files, so moving files is instant.
pub fn work_dir(target: &Path) -> PathBuf {
    target.join(".sonora-update")
}

/// Downloads and unpacks a release for the program in `target`. Nothing installed changes yet.
/// Returns the folder with the new files.
pub async fn stage(file: &File, name: &str, target: &Path, progress: impl Fn(u64)) -> Result<PathBuf> {
    let work = work_dir(target);
    let _ = std::fs::remove_dir_all(&work);
    let new = work.join("new");
    std::fs::create_dir_all(&new)
        .map_err(|e| anyhow!("Sonora cannot replace itself in {} ({e}). Install the new version by hand.", target.display()))?;
    let result = async {
        let archive = work.join(name);
        download(file, &archive, progress).await?;
        unpack(&archive, &new).await?;
        std::fs::remove_file(&archive)?;
        Ok(new)
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&work);
    }
    result
}

/// Uses the unpacker that every supported system has, which also keeps links and permissions.
async fn unpack(archive: &Path, to: &Path) -> Result<()> {
    let mut c = if cfg!(windows) {
        // The full path, because another `tar` may come first and not know zip files.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        tokio::process::Command::new(PathBuf::from(root).join("System32\\tar.exe"))
    } else if archive.extension().is_some_and(|e| e == "zip") {
        tokio::process::Command::new("/usr/bin/ditto")
    } else {
        tokio::process::Command::new("tar")
    };
    if c.as_std().get_program() == "/usr/bin/ditto" {
        c.args(["-x", "-k"]).arg(archive).arg(to);
    } else {
        c.arg("-xf").arg(archive).arg("-C").arg(to);
    }
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // no console window
    let out = c.output().await.context("cannot start the program that unpacks the update")?;
    ensure!(out.status.success(), "cannot unpack the update: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// Moves everything in `new` into `target`, and what it replaces into `old`.
/// When one move fails, all are undone. Works while the replaced programs run.
pub fn swap(new: &Path, target: &Path, old: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(old);
    std::fs::create_dir_all(old)?;
    let names = std::fs::read_dir(new)?.map(|e| Ok(e?.file_name())).collect::<Result<Vec<OsString>>>()?;
    ensure!(!names.is_empty(), "the update is empty");
    let mut done: Vec<(PathBuf, PathBuf)> = vec![];
    let mut step = |from: PathBuf, to: PathBuf| -> Result<()> {
        if let Err(e) = std::fs::rename(&from, &to) {
            for (from, to) in done.iter().rev() {
                std::fs::rename(to, from).with_context(|| format!("cannot put {} back", from.display()))?;
            }
            bail!("cannot replace {}: {e}", to.display());
        }
        done.push((from, to));
        Ok(())
    };
    for n in names {
        if target.join(&n).symlink_metadata().is_ok() {
            step(target.join(&n), old.join(&n))?;
        }
        step(new.join(&n), target.join(&n))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sonora-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_signed_feeds_open() {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key = hex::encode(pair.public_key());
        let json = r#"{"version":"1.2.3","files":{}}"#;
        let feed = |json: &str| format!("{}\n{json}", hex::encode(pair.sign(json.as_bytes())));
        assert_eq!(open_feed(feed(json).as_bytes(), &key).unwrap().version, Version::new(1, 2, 3));
        assert!(open_feed(feed(json).replace("1.2.3", "1.2.4").as_bytes(), &key).is_err());
        assert!(open_feed(json.as_bytes(), &key).is_err());
        let other = Ed25519KeyPair::from_seed_unchecked(&[8; 32]).unwrap();
        assert!(open_feed(feed(json).as_bytes(), &hex::encode(other.public_key())).is_err());
    }

    #[test]
    fn swap_replaces_and_can_go_back() {
        let d = folder("swap");
        let (new, target, old) = (d.join("new"), d.join("app"), d.join("old"));
        for (p, text) in [("new/bin", "2"), ("new/lib/a", "2"), ("new/extra", "2"), ("app/bin", "1"), ("app/lib/a", "1"), ("app/lib/b", "1"), ("app/mine", "1")] {
            std::fs::create_dir_all(d.join(p).parent().unwrap()).unwrap();
            std::fs::write(d.join(p), text).unwrap();
        }
        let read = |p: &str| std::fs::read_to_string(target.join(p)).ok();
        swap(&new, &target, &old).unwrap();
        assert_eq!([read("bin"), read("lib/a"), read("extra"), read("mine")].map(Option::unwrap), ["2", "2", "2", "1"]);
        assert_eq!(read("lib/b"), None);
        swap(&old, &target, &d.join("undone")).unwrap();
        assert_eq!([read("bin"), read("lib/b")].map(Option::unwrap), ["1", "1"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The Android version number and the version in the app must follow the one in Cargo.toml.
    #[test]
    fn versions_agree() {
        let v = Version::parse(VERSION).unwrap();
        let want = format!("version: {v}+{}", v.major * 10_000 + v.minor * 100 + v.patch);
        let pubspec = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../client/pubspec.yaml")).unwrap();
        assert!(pubspec.lines().any(|l| l == want), "client/pubspec.yaml needs the line `{want}`");
    }
}
