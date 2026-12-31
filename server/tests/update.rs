//! Updates a real server from a local feed. The "new version" is a script that starts this same program.
//! The `tray` crate runs this file too, for the program with the icon.
#![cfg(target_os = "linux")]

use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::process::Command;
use std::time::{Duration, Instant};

/// The program, its name in the download, and the other program in there.
const TRIED: (&str, &str, &str) = match (option_env!("CARGO_BIN_EXE_sonora-server"), option_env!("CARGO_BIN_EXE_sonora-tray")) {
    (Some(p), _) => (p, "sonora-server", "sonora-tray"),
    (_, Some(p)) => (p, "sonora-tray", "sonora-server"),
    _ => panic!("cargo names one of them"),
};
const SERVER: &str = TRIED.0;

struct Running(std::process::Child, std::path::PathBuf);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn server_replaces_itself() {
    let dir = std::env::temp_dir().join(format!("{}-self-update-{}", TRIED.1, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::create_dir_all(dir.join("feed")).unwrap();
    std::fs::copy(SERVER, dir.join("bin/sonora")).unwrap(); // renamed by its owner

    // Two releases: one that this computer cannot run, and one that works.
    let (listener, pair) = (tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap());
    let feed_url = format!("http://{}", listener.local_addr().unwrap());
    let release = |version: &str, script: String| {
        let name = format!("sonora-server-{}.tar.gz", sonora_update::platform());
        let (_, own, other) = TRIED;
        std::fs::write(dir.join("feed").join(own), script).unwrap();
        std::fs::write(dir.join("feed").join(other), "").unwrap();
        assert!(Command::new("sh").arg("-c").arg(format!("cd '{}' && chmod +x {own} && tar -czf {name} {own} {other}", dir.join("feed").display())).status().unwrap().success());
        let b = std::fs::read(dir.join("feed").join(&name)).unwrap();
        let files = json!({&name: {"url": format!("{feed_url}/{name}"), "sha256": hex::encode(Sha256::digest(&b)), "size": b.len()}});
        let feed = json!({"version": version, "notes": "Better", "files": files}).to_string();
        std::fs::write(dir.join("feed/latest"), format!("{}\n{feed}", hex::encode(pair.sign(feed.as_bytes())))).unwrap();
    };
    tokio::spawn(axum::serve(listener, axum::Router::new().fallback_service(tower_http::services::ServeDir::new(dir.join("feed")))).into_future());
    release("9.0.0", "#!/bin/sh\nexit 1\n".into());

    let port = free_port();
    let child = Command::new(dir.join("bin/sonora"))
        .args(["--data", dir.join("data").to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")])
        .args((TRIED.1 == "sonora-tray").then_some("--background"))
        .env("SONORA_UPDATE_FEED", format!("{feed_url}/latest"))
        .env("SONORA_UPDATE_KEY", hex::encode(pair.public_key()))
        .spawn()
        .unwrap();
    let server = Running(child, dir.clone());
    let http = sonora_update::client().unwrap();
    let base = format!("http://127.0.0.1:{port}/api/v1");
    let wait = async |what: &str, ok: &dyn Fn(&Value) -> bool, token: &str| {
        let t = Instant::now();
        loop {
            if let Ok(r) = http.get(format!("{base}{}", if token.is_empty() { "/server" } else { "/admin/update" })).bearer_auth(token).send().await
                && let Ok(v) = r.json::<Value>().await
                && ok(&v)
            {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    wait("the server", &|_| true, "").await;
    let r = http.post(format!("{base}/setup")).json(&json!({"username": "listener", "password": "correct horse"})).send().await.unwrap();
    let token = r.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_owned();
    let post = async |path: &str| assert!(http.post(format!("{base}{path}")).bearer_auth(&token).send().await.unwrap().status().is_success());

    assert_eq!(wait("the settings", &|_| true, &token).await["checkedAt"], 0, "it went online unasked");
    assert!(http.put(format!("{base}/admin/update")).bearer_auth(&token).json(&json!({"check": true})).send().await.unwrap().status().is_success());
    wait("the first check", &|v| v["available"]["version"] == "9.0.0", &token).await;
    post("/admin/update").await;
    let v = wait("the refusal", &|v| !v["error"].is_null(), &token).await;
    assert!(v["error"].as_str().unwrap().contains("nothing was changed"), "{v}");
    assert!(std::fs::read(dir.join("bin/sonora")).unwrap() == std::fs::read(SERVER).unwrap());

    release("9.0.1", format!("#!/bin/sh\n[ \"$1\" = --version ] && echo sonora-server 9.0.1 && exit\ntouch '{}'\nexec '{SERVER}' \"$@\"\n", dir.join("started").display()));
    post("/admin/update/check").await;
    post("/admin/update").await;
    wait("the new version", &|_| dir.join("started").exists(), "").await;
    // Same process, same account, and the program on disk is the new one.
    let v = wait("the account", &|v| v["installing"] == false, &token).await;
    assert_eq!(v["error"], Value::Null);
    assert!(std::fs::read(dir.join("bin/sonora")).unwrap().starts_with(b"#!/bin/sh"));
    assert!(!dir.join("bin").join(TRIED.2).exists(), "it installed a program that nobody asked for");
    assert!(dir.join("data/before-update.db").exists());
    assert_eq!(program_of(server.0.id()), std::fs::canonicalize(SERVER).unwrap());
}

/// The program that a process runs now.
/// Below the range that the system hands out by itself, so no connection of another test can be on it.
fn free_port() -> u16 {
    static NEXT: std::sync::LazyLock<std::sync::atomic::AtomicU16> = std::sync::LazyLock::new(|| std::sync::atomic::AtomicU16::new((std::process::id() % 10_000) as u16));
    loop {
        let p = 20_000 + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 12_000;
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

fn program_of(pid: u32) -> std::path::PathBuf {
    std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()
}
