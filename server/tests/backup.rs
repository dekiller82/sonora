//! Backs up a real server, and restores the file on it and on a new one.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const PASSWORD: &str = "a long backup password";

struct Server {
    child: Child,
    data: PathBuf,
    base: String,
    http: reqwest::Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    async fn start(data: PathBuf) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let child = Command::new(env!("CARGO_BIN_EXE_sonora-server")).args(["--data", data.to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")]).spawn().unwrap();
        let s = Self { child, data, base: format!("http://127.0.0.1:{port}/api/v1"), http: sonora_update::client().unwrap() };
        s.until("the server", async || s.http.get(format!("{}/server", s.base)).send().await.is_ok()).await;
        s
    }

    async fn until(&self, what: &str, ok: impl AsyncFn() -> bool) {
        let t = Instant::now();
        while !ok().await {
            assert!(t.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn call(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let r = self.http.request(method.parse().unwrap(), format!("{}{path}", self.base)).bearer_auth(token).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }

    async fn set_up(&self, name: &str) -> String {
        self.call("POST", "/setup", "", json!({"username": name, "password": "correct horse", "app": true})).await.1["token"].as_str().unwrap().into()
    }

    async fn upload(&self, token: &str, file: Vec<u8>) -> u16 {
        self.http.post(format!("{}/admin/restore/file", self.base)).bearer_auth(token).body(file).send().await.unwrap().status().as_u16()
    }

    /// Restores and waits for the server that starts after it.
    async fn restore(&self, token: &str, file: &[u8]) {
        assert_eq!(self.upload(token, file.to_vec()).await, 204);
        assert_eq!(self.call("POST", "/admin/restore", token, json!({"password": PASSWORD})).await.0, 202);
        self.until("the restored data", async || self.kept().is_some() && self.http.get(format!("{}/server", self.base)).send().await.is_ok()).await;
    }

    fn kept(&self) -> Option<PathBuf> {
        std::fs::read_dir(&self.data).unwrap().flatten().map(|e| e.path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("before-restore-"))
    }
}

fn song(folder: &Path) {
    std::fs::create_dir_all(folder).unwrap();
    let sound = [0u8; 16_000];
    let mut b = b"RIFF".to_vec();
    b.extend((36 + sound.len() as u32).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    b.extend(8000u32.to_le_bytes());
    b.extend(16_000u32.to_le_bytes());
    b.extend(b"\x02\0\x10\0data");
    b.extend((sound.len() as u32).to_le_bytes());
    b.extend(sound);
    std::fs::write(folder.join("song.wav"), b).unwrap();
    std::fs::write(folder.join("cover.png"), b"\x89PNG\r\n\x1a\n a picture").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_brings_everything_back() {
    let dir = std::env::temp_dir().join(format!("sonora-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    song(&dir.join("music/Album"));

    let a = Server::start(dir.join("a")).await;
    let admin = a.set_up("owner").await;
    a.call("POST", "/admin/libraries", &admin, json!({"name": "Music", "path": dir.join("music"), "kind": "music"})).await;
    let library = async |s: &Server, t: &str| s.call("GET", "/library", t, Value::Null).await.1;
    a.until("the scan", async || library(&a, &admin).await["tracks"].as_array().is_some_and(|t| t.len() == 1)).await;
    let before = library(&a, &admin).await;
    let (track, art) = (before["tracks"][0]["id"].as_str().unwrap().to_owned(), before["tracks"][0]["art"].as_str().unwrap().to_owned());
    assert!(!art.is_empty());
    assert_eq!(a.call("PUT", &format!("/tracks/{track}/like"), &admin, Value::Null).await.0, 204);
    a.call("POST", "/admin/users", &admin, json!({"name": "guest", "password": "correct horse"})).await;
    let guest = a.call("POST", "/login", "", json!({"username": "guest", "password": "correct horse"})).await.1["token"].as_str().unwrap().to_owned();

    // Only an administrator who knows the account password gets the file.
    let ask = |account: &str, password: &str| json!({"account": account, "password": password});
    for (method, path) in [("GET", "/admin/backup"), ("POST", "/admin/backup"), ("POST", "/admin/restore")] {
        assert_eq!(a.call(method, path, &guest, ask("correct horse", PASSWORD)).await.0, 403);
        assert_eq!(a.call(method, path, "", ask("correct horse", PASSWORD)).await.0, 401);
    }
    assert_eq!(a.upload(&guest, vec![1]).await, 403);
    assert_eq!(a.call("POST", "/admin/backup", &admin, ask("wrong horse", PASSWORD)).await.0, 400);
    assert_eq!(a.call("POST", "/admin/backup", &admin, ask("correct horse", "short")).await.0, 400);
    let r = a.http.post(format!("{}/admin/backup", a.base)).bearer_auth(&admin).json(&ask("correct horse", PASSWORD)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let size = r.content_length().unwrap();
    let file = r.bytes().await.unwrap().to_vec();
    assert_eq!(size, file.len() as u64);
    let has = |b: &[u8], what: &[u8]| b.windows(what.len()).any(|w| w == what);
    assert!(!has(&file, b"SQLite") && !has(&file, b"owner"));

    // A bad file or password changes nothing.
    let mut damaged = file.clone();
    *damaged.last_mut().unwrap() ^= 1;
    for (f, password) in [(damaged, PASSWORD), (file[..file.len() / 2].to_vec(), PASSWORD), (b"nothing".to_vec(), PASSWORD), (file.clone(), "another password")] {
        assert_eq!(a.upload(&admin, f).await, 204);
        let (status, e) = a.call("POST", "/admin/restore", &admin, json!({"password": password})).await;
        assert!(status == 400 && e["error"].as_str().unwrap().contains("Nothing was changed"), "{e}");
        assert!(!a.data.join("restore.part").exists() && !a.data.join("restore").exists());
    }

    // On the same server: what happened since the backup is undone, and devices stay signed in.
    let key = std::fs::read(a.data.join("server.key")).unwrap();
    a.call("DELETE", &format!("/tracks/{track}/like"), &admin, Value::Null).await;
    a.restore(&admin, &file).await;
    let likes = async |s: &Server| s.call("GET", "/user-data", &admin, Value::Null).await.1["likes"].as_array().map(Vec::len);
    assert_eq!(likes(&a).await, Some(1));
    assert!(library(&a, &admin).await["epoch"].as_i64().unwrap() > before["epoch"].as_i64().unwrap() + 1000);
    assert!(a.kept().unwrap().join("sonora.db").exists());
    assert!(!a.data.join("restore").exists() && !a.data.join("restore.upload").exists());

    // On a new one: it becomes the old server for all apps, and finds the covers again.
    let b = Server::start(dir.join("b")).await;
    let other = b.set_up("somebody").await;
    assert!(std::fs::read(b.data.join("server.key")).unwrap() != key);
    b.restore(&other, &file).await;
    assert!(std::fs::read(b.data.join("server.key")).unwrap() == key);
    assert_eq!(likes(&b).await, Some(1));
    assert_eq!(b.call("GET", "/me", &other, Value::Null).await.0, 401);
    b.until("the cover", async || b.data.join("art").join(&art).exists()).await;
    assert_eq!(library(&b, &admin).await["tracks"][0]["art"], art.as_str());
    let _ = std::fs::remove_dir_all(&dir);
}
