//! Backup of everything that cannot be made again: the database and the server's keys, in one encrypted file.
//!
//! The file starts with `MAGIC` and a salt. The rest is encrypted with a key made from the administrator's password,
//! in chunks, so that a damaged, shortened or rearranged file is noticed. Inside are the sizes and then the files.

use crate::api::{self, Admin, ApiError, Res, bad};
use crate::{App, db, now_ms};
use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use rusqlite::{Connection, MAIN_DB, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

/// The last byte is the version of the format, which also fixes the cost of the password.
const MAGIC: &[u8; 16] = b"SONORA-BACKUP\0\0\x01";
const SALT: usize = 16;
const CHUNK: usize = 64 << 10;
const TAG: usize = 16;
const SHORTEST: usize = 12;

const DB: &str = "sonora.db";
const KEYS: [&str; 2] = ["server.key", "link.key"];

/// Not in the browser's list of things that compress.
pub const MIME: &str = "application/x-sonora-backup";

/// What an administrator sent, still encrypted.
const UPLOAD: &str = "restore.upload";
/// Where it is unpacked and checked.
const PART: &str = "restore.part";
/// Checked, and waiting for the start of the server. See `apply`.
const READY: &str = "restore";
const BEFORE: &str = "before-restore-";

/// One backup or restore at a time, because each may take as much memory as the database is large.
pub type Turn = Arc<tokio::sync::Mutex<()>>;

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/admin/backup", get(status).post(make)).route("/admin/restore", post(restore)).route("/admin/restore/file", post(upload))
}

async fn status(State(app): State<Arc<App>>, _a: Admin) -> Res {
    let mut kept: Vec<String> =
        std::fs::read_dir(&app.dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(BEFORE)).collect();
    kept.sort();
    let last = app.db.setting("backup_at").and_then(|v| v.parse::<i64>().ok());
    Ok(Json(json!({"last": last, "shortest": SHORTEST, "folder": std::path::absolute(&app.dir)?, "kept": kept})))
}

fn turn(app: &App) -> Res<tokio::sync::OwnedMutexGuard<()>> {
    app.backup.clone().try_lock_owned().map_err(|_| ApiError(StatusCode::CONFLICT, "Another backup or restore is still running.".into()))
}

// ---- The encrypted file ----

fn key(password: &str, salt: &[u8]) -> Result<LessSafeKey> {
    // 64 MiB and three rounds, as RFC 9106 recommends.
    let params = Params::new(64 << 10, 3, 4, Some(32)).map_err(|e| anyhow!("{e}"))?;
    let mut key = [0; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(password.as_bytes(), salt, &mut key).map_err(|e| anyhow!("{e}"))?;
    Ok(LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).map_err(|_| anyhow!("no key"))?))
}

/// Each file has its own key, so counting is enough. The last chunk differs, so nothing can be cut off.
fn nonce(chunk: u64, last: bool) -> Nonce {
    let mut n = [0; 12];
    n[0] = last as u8;
    n[4..].copy_from_slice(&chunk.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Encrypts `parts` one after the other. `out` returns false to stop early.
fn seal(password: &str, parts: &[&[u8]], mut out: impl FnMut(Vec<u8>) -> bool) -> Result<bool> {
    let salt: [u8; SALT] = rand::random();
    let key = key(password, &salt)?;
    if !out([&MAGIC[..], &salt].concat()) {
        return Ok(false);
    }
    let mut left: usize = parts.iter().map(|p| p.len()).sum();
    let mut chunk = Vec::with_capacity(CHUNK + TAG);
    let mut n = 0;
    for part in parts {
        let mut part = *part;
        while !part.is_empty() {
            let (now, rest) = part.split_at(part.len().min(CHUNK - chunk.len()));
            chunk.extend_from_slice(now);
            left -= now.len();
            part = rest;
            if chunk.len() == CHUNK || left == 0 {
                key.seal_in_place_append_tag(nonce(n, left == 0), Aad::from(MAGIC), &mut chunk).map_err(|_| anyhow!("cannot encrypt"))?;
                n += 1;
                if !out(std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK + TAG))) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn sealed_size(plain: usize) -> usize {
    MAGIC.len() + SALT + plain + plain.div_ceil(CHUNK) * TAG
}

/// Decrypts a file. Nothing is given out before its chunk was checked.
struct Opened<R> {
    from: BufReader<R>,
    key: LessSafeKey,
    chunk: Vec<u8>,
    at: usize,
    n: u64,
    done: bool,
}

impl<R: Read> Opened<R> {
    fn new(from: R, password: &str) -> Result<Self> {
        let mut from = BufReader::with_capacity(CHUNK, from);
        let (mut magic, mut salt) = ([0; 16], [0; SALT]);
        from.read_exact(&mut magic).and_then(|_| from.read_exact(&mut salt)).map_err(|_| anyhow!("This is not a Sonora backup."))?;
        ensure!(magic[..15] == MAGIC[..15], "This is not a Sonora backup.");
        ensure!(magic[15] == MAGIC[15], "This backup was made by a newer Sonora server. Update this server first.");
        let mut o = Self { from, key: key(password, &salt)?, chunk: vec![], at: 0, n: 0, done: false };
        o.next().map_err(|_| anyhow!("The password is wrong, or the file is damaged."))?;
        Ok(o)
    }

    fn next(&mut self) -> io::Result<()> {
        let damaged = || io::Error::new(io::ErrorKind::InvalidData, "The backup is damaged or incomplete.");
        self.chunk.clear();
        self.at = 0;
        (&mut self.from).take((CHUNK + TAG) as u64).read_to_end(&mut self.chunk)?;
        self.done = self.from.fill_buf()?.is_empty();
        let plain = self.key.open_in_place(nonce(self.n, self.done), Aad::from(MAGIC), &mut self.chunk).map_err(|_| damaged())?.len();
        self.chunk.truncate(plain);
        self.n += 1;
        Ok(())
    }
}

impl<R: Read> Read for Opened<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.chunk.len() && !self.done {
            self.next()?;
        }
        let n = out.len().min(self.chunk.len() - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

// ---- Making a backup ----

#[derive(Deserialize)]
struct Make {
    /// The administrator's own password, because the file holds what an app's sign-in must never give away.
    account: String,
    password: String,
}

/// What comes first inside the file.
#[derive(Serialize, Deserialize)]
struct Contents {
    /// The version of the server that made it.
    version: String,
    made: i64,
    /// Names and sizes, in order.
    files: Vec<(String, u64)>,
}

async fn make(State(app): State<Arc<App>>, a: Admin, Json(b): Json<Make>) -> Res<Response> {
    if b.password.chars().count() < SHORTEST {
        return bad(&format!("Use a password of at least {SHORTEST} characters for the backup."));
    }
    let turn = turn(&app)?;
    if !api::own_password(&app, &a.0, b.account).await? {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await; // with the turn held, so guessing is slow
        return bad("Your account password is not right.");
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(4);
    let (say_size, size) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        // A connection of its own, so the server goes on while the database is read.
        let made = Connection::open_with_flags(app.dir.join(DB), OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(Into::into).and_then(|mut c| {
            let (head, db, keys) = pack(&mut c, &app.dir)?;
            let parts: Vec<&[u8]> = [&head[..], &db].into_iter().chain(keys.iter().map(|k| &k[..])).collect();
            let _ = say_size.send(sealed_size(parts.iter().map(|p| p.len()).sum()));
            seal(&b.password, &parts, |c| tx.blocking_send(Ok(c.into())).is_ok())
        });
        match made {
            Ok(true) => drop(app.db.set_setting("backup_at", &now_ms().to_string())),
            Ok(false) => {} // the browser went away
            Err(e) => {
                tracing::error!("backup failed: {e:#}");
                let _ = tx.blocking_send(Err(io::Error::other("backup failed")));
            }
        }
    });
    let size = size.await.context("the backup could not be made")?;
    let body = Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|c| (c, rx)) }));
    Ok(([(header::CONTENT_TYPE, MIME.to_owned()), (header::CONTENT_LENGTH, size.to_string()), (header::CACHE_CONTROL, "no-store".into())], body).into_response())
}

/// Reads everything into memory, so that no unencrypted copy is ever on a disk.
fn pack<'a>(c: &'a mut Connection, dir: &Path) -> Result<(Vec<u8>, rusqlite::serialize::Data<'a>, Vec<Vec<u8>>)> {
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    let db = c.serialize(MAIN_DB)?;
    let keys = KEYS.iter().map(|k| std::fs::read(dir.join(k)).with_context(|| format!("read {k}"))).collect::<Result<Vec<_>>>()?;
    let files = [(DB.to_owned(), db.len() as u64)].into_iter().chain(KEYS.iter().zip(&keys).map(|(n, k)| (n.to_string(), k.len() as u64))).collect();
    let head = serde_json::to_vec(&Contents { version: env!("CARGO_PKG_VERSION").into(), made: now_ms(), files })?;
    Ok(([&(head.len() as u32).to_be_bytes()[..], &head].concat(), db, keys))
}

// ---- Restoring ----

/// Receives the file. It stays encrypted, and the password follows with the next request.
async fn upload(State(app): State<Arc<App>>, _a: Admin, req: Request) -> Res<StatusCode> {
    let _turn = turn(&app)?;
    let path = app.dir.join(UPLOAD);
    let mut f = tokio::fs::File::create(&path).await?;
    let mut body = req.into_body().into_data_stream();
    while let Some(part) = body.next().await {
        let saved = match part {
            Ok(p) => f.write_all(&p).await.map_err(|e| format!("The server cannot store the file: {e}")),
            Err(_) => Err("The file did not arrive completely.".into()),
        };
        if let Err(e) = saved {
            drop(f);
            let _ = tokio::fs::remove_file(&path).await;
            return bad(&e);
        }
    }
    f.flush().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Restore {
    password: String,
}

/// Checks the file completely. Only then the server restarts, and starts with what was in it.
async fn restore(State(app): State<Arc<App>>, _a: Admin, Json(b): Json<Restore>) -> Res<StatusCode> {
    let turn = turn(&app)?;
    if !app.updates.hold() {
        return Err(ApiError(StatusCode::CONFLICT, "The server is being updated. Try again when that is done.".into()));
    }
    let dir = app.dir.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        unpack(&dir, &b.password).inspect_err(|_| drop(std::fs::remove_dir_all(dir.join(PART))))?;
        std::fs::rename(dir.join(PART), dir.join(READY))?;
        let _ = std::fs::remove_file(dir.join(UPLOAD));
        anyhow::Ok(())
    })
    .await?;
    if let Err(e) = checked {
        app.updates.release();
        return bad(&format!("{e:#} Nothing was changed."));
    }
    tracing::info!("a backup is being restored, restarting");
    app.updates.start_again();
    Ok(StatusCode::ACCEPTED)
}

/// Decrypts the uploaded file next to the data in use, and makes sure that a server can run with it.
fn unpack(dir: &Path, password: &str) -> Result<()> {
    let part = dir.join(PART);
    let _ = std::fs::remove_dir_all(&part);
    let new = part.join("new");
    let mut from = Opened::new(File::open(dir.join(UPLOAD)).map_err(|_| anyhow!("Send the backup first."))?, password)?;
    std::fs::create_dir_all(&new)?;
    let mut n = [0; 4];
    from.read_exact(&mut n)?;
    let mut head = vec![];
    from.by_ref().take(u32::from_be_bytes(n) as u64).read_to_end(&mut head)?;
    let head: Contents = serde_json::from_slice(&head).context("The backup is damaged.")?;
    let names: Vec<&str> = head.files.iter().map(|f| &f.0[..]).collect();
    ensure!(names == [DB, KEYS[0], KEYS[1]], "This backup was made by another version of Sonora ({}).", head.version);
    for (name, size) in &head.files {
        let mut f = File::create(new.join(name))?;
        #[cfg(unix)]
        f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let got = io::copy(&mut from.by_ref().take(*size), &mut f)?;
        ensure!(got == *size, "The backup is incomplete.");
        f.flush()?;
        f.sync_all()?;
    }
    ensure!(from.read(&mut [0])? == 0 && from.done, "The backup is damaged.");

    let c = Connection::open(new.join(DB))?;
    let sound: String = c.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0)).context("The database in the backup is damaged.")?;
    ensure!(sound == "ok", "The database in the backup is damaged.");
    if db::newer(&c)? {
        bail!("This backup was made by a newer Sonora server ({}). Update this server first.", head.version);
    }
    drop(c);
    sonora_trust::Identity::load(&new.join(KEYS[0])).and_then(|i| i.server()).context("The server key in the backup is damaged.")?;
    crate::secret(&new, KEYS[1]).context("The keys in the backup are damaged.")?;
    // Updates an older database here, so that a problem shows now and not when the server starts.
    let db = db::Db::open(&new.join(DB))?;
    db::keep_migration();
    let c = db.lock();
    let admin: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE admin=1)", [], |r| r.get(0))?;
    ensure!(admin, "The backup has no administrator.");
    // Apps ask for what changed since a number that this database may not have reached. A value that no app has seen
    // makes them load everything again.
    c.execute("UPDATE users SET epoch=MAX(epoch+1,?)", [now_ms() / 1000])?;
    c.execute("DELETE FROM settings WHERE k='update_failed'", [])?;
    c.execute("INSERT OR REPLACE INTO settings VALUES('backup_at',?)", [head.made.to_string()])?;
    // Pictures are not in the backup.
    c.execute("INSERT OR REPLACE INTO settings VALUES('find_art','1')", [])?;
    drop(c);
    drop(db);
    let _ = std::fs::remove_file(new.join(db::COPY));
    Ok(())
}

/// Puts restored data in place, before anything is opened. Every step can be repeated, so a power cut does no harm:
/// while `new` exists the data folder still has the old files, and when it is called `in` they are all in `old`.
pub fn apply(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(dir.join(PART));
    let _ = std::fs::remove_file(dir.join(UPLOAD));
    let ready = dir.join(READY);
    let (new, moving, old) = (ready.join("new"), ready.join("in"), ready.join("old"));
    if new.exists() {
        std::fs::create_dir_all(&old)?;
        for name in [DB, "sonora.db-wal", "sonora.db-shm", KEYS[0], KEYS[1]] {
            move_file(&dir.join(name), &old.join(name))?;
        }
        std::fs::rename(&new, &moving)?;
    }
    if moving.exists() {
        for name in [DB, KEYS[0], KEYS[1]] {
            move_file(&moving.join(name), &dir.join(name))?;
        }
        std::fs::remove_dir_all(&moving)?;
    }
    if old.exists() {
        let to = kept_name(dir);
        std::fs::rename(&old, &to)?;
        tracing::info!("The backup is restored. The data from before is in {}", to.display());
    }
    let _ = std::fs::remove_dir(&ready);
    Ok(())
}

fn kept_name(dir: &Path) -> PathBuf {
    let time = chrono::DateTime::from_timestamp_millis(now_ms()).unwrap_or_default().format("%Y%m%d-%H%M%S");
    dir.join(format!("{BEFORE}{time}"))
}

/// Moves a file if it is there. On Windows the server that just stopped may hold it for a moment.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !from.exists() => return Ok(()),
            Err(_) if tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r.with_context(|| format!("cannot move {}", from.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_file_is_noticed() {
        let sealed = |plain: &[u8]| {
            let mut chunks = vec![];
            assert!(seal("correct horse", &[&plain[..5], &plain[5..]], |c| { chunks.push(c); true }).unwrap());
            assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), sealed_size(plain.len()));
            chunks
        };
        let open = |file: &[u8], password: &str| -> Result<Vec<u8>> {
            let mut out = vec![];
            Opened::new(file, password)?.read_to_end(&mut out)?;
            Ok(out)
        };
        for size in [5, CHUNK, CHUNK + 1, 2 * CHUNK] {
            let plain: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            assert!(open(&sealed(&plain).concat(), "correct horse").unwrap() == plain);
        }
        let c = sealed(&vec![7; 3 * CHUNK]);
        let good = c.concat();
        assert!(open(&good, "wrong horse").is_err());
        assert!(open(&good[..good.len() - 1], "correct horse").is_err());
        assert!(open(&c[..3].concat(), "correct horse").is_err(), "a chunk is missing at the end");
        assert!(open(&[&c[0][..], &c[2], &c[1], &c[3]].concat(), "correct horse").is_err(), "chunks changed places");
        assert!(open(&[&good[..], &[0]].concat(), "correct horse").is_err());
        let mut flipped = good.clone();
        flipped[2 * CHUNK] ^= 1;
        assert!(open(&flipped, "correct horse").is_err());
        assert!(open(b"PK a zip file that is long enough to have a salt", "correct horse").is_err());
    }

    /// A power cut can stop the server between any two moves.
    #[test]
    fn putting_data_in_place_can_be_repeated() {
        let dir = std::env::temp_dir().join(format!("sonora-apply-{}", std::process::id()));
        for (moved_out, moved_in) in [(0, 0), (1, 0), (3, 0), (3, 1), (3, 3)] {
            let _ = std::fs::remove_dir_all(&dir);
            let ready = dir.join(READY);
            let names = [DB, KEYS[0], KEYS[1]];
            let from = ready.join(if moved_out == 3 { "in" } else { "new" });
            for d in [&from, &ready.join("old")] {
                std::fs::create_dir_all(d).unwrap();
            }
            for (i, n) in names.iter().enumerate() {
                std::fs::write(if i < moved_out { ready.join("old").join(n) } else { dir.join(n) }, "old").unwrap();
                std::fs::write(if i < moved_in { dir.join(n) } else { from.join(n) }, "new").unwrap();
            }
            apply(&dir).unwrap();
            let kept = std::fs::read_dir(&dir).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with(BEFORE)).unwrap().path();
            for n in names {
                assert_eq!(std::fs::read_to_string(dir.join(n)).unwrap(), "new", "{moved_out} {moved_in}");
                assert_eq!(std::fs::read_to_string(kept.join(n)).unwrap(), "old", "{moved_out} {moved_in}");
            }
            assert!(!ready.exists());
            apply(&dir).unwrap(); // nothing left to do
            assert_eq!(std::fs::read_to_string(dir.join(DB)).unwrap(), "new");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
