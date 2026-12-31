//! Uses a server from elsewhere, over a public network that only exists on this computer.
//! Build the server first: `cargo build -p sonora-server`.

use serde_json::{Value, json};
use sonora_core::Sonora;
use sonora_core::library::Filter;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Running(Child, PathBuf);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// Only listens on this computer, so apps cannot find it by asking around.
fn start(dir: &Path, port: u16) -> Child {
    let exe = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/debug/sonora-server").with_extension(std::env::consts::EXE_EXTENSION);
    Command::new(exe).args(["--data", dir.join("data").to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")]).stdout(if std::env::var_os("SHOW").is_some() { Stdio::inherit() } else { Stdio::null() }).spawn().expect("build the server first")
}

fn port() -> u16 {
    // Below the range that the system hands out by itself, so no other connection can be on it.
    static NEXT: std::sync::LazyLock<std::sync::atomic::AtomicU16> = std::sync::LazyLock::new(|| std::sync::atomic::AtomicU16::new(10_000 + (std::process::id() % 900 * 10) as u16));
    loop {
        let p = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

async fn until(what: &str, mut ok: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !ok().await {
        assert!(t.elapsed() < Duration::from_secs(60), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn ask(app: &Sonora, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let b = app.servers()[0].request(method.parse()?, path, body).await?.bytes().await?;
    Ok(serde_json::from_slice(&b).unwrap_or_default())
}

#[test]
fn plays_from_elsewhere_and_lets_nobody_else_in() {
    let network = mainline::Testnet::builder(10).build().unwrap();
    // SAFETY: this program has no other thread that reads the environment yet.
    unsafe {
        std::env::set_var("SONORA_DHT", &network.bootstrap[0]);
        std::env::set_var("SONORA_DHT_DELAY", "9000");
    }
    if std::env::var_os("SHOW").is_some() { tracing_subscriber::fmt().with_env_filter("sonora_core=debug,sonora_away=debug").init(); }
    tokio::runtime::Runtime::new().unwrap().block_on(run());
}

async fn run() {
    let dir = std::env::temp_dir().join(format!("sonora-away-{}", sonora_core::random_id()));
    let song = dir.join("music/A/B/01 One.flac");
    std::fs::create_dir_all(song.parent().unwrap()).unwrap();
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/audio/a.flac"), &song).unwrap();
    let app = |name: &str| {
        let d = dir.join(name);
        std::fs::create_dir_all(&d).unwrap();
        Sonora::open(&d, name, "phone").unwrap()
    };
    let old = port();
    let mut server = Running(start(&dir, old), dir.clone());
    let phone = app("phone");
    let at = format!("127.0.0.1:{old}");
    until("the server", async || phone.server_info(&at).await.is_ok()).await;
    let info = phone.server_info(&at).await.unwrap();
    phone.add_server(&at, &info.pin, "listener", "correct horse").await.unwrap();
    ask(&phone, "POST", "/admin/libraries", Some(json!({"name": "Music", "kind": "music", "path": dir.join("music")}))).await.unwrap();
    until("the song", async || !phone.songs(&Filter::default()).is_empty()).await;
    assert_eq!(ask(&phone, "GET", "/admin/status", None).await.unwrap()["away"], json!({"choice": null, "ready": false}));
    let plain = ask(&phone, "POST", "/me/invite", None).await.unwrap();
    assert!(!plain["link"].as_str().unwrap().contains("door"), "nothing leads through the public network before somebody chose it");
    ask(&phone, "PUT", "/admin/settings", Some(json!({"away": "direct"}))).await.unwrap();
    let recovery = ask(&phone, "POST", "/me/recovery", None).await.unwrap()["link"].as_str().unwrap().to_owned();

    until("the news", async || phone.servers()[0].user.read().unwrap().away).await;

    // The server is not at its address any more, as for a phone on another network.
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    server.0 = start(&dir, port());
    until("being offline", async || !phone.servers()[0].problem.read().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!phone.servers()[0].is_away(), "it used the public network unasked");
    phone.set_away(true).unwrap();
    // One request has to be enough, however long the way takes. The real network is much slower than this one.
    let track = phone.songs(&Filter::default())[0].track().id.clone();
    let got = phone.servers()[0].request("GET".parse().unwrap(), &format!("/tracks/{track}/stream"), None).await.unwrap().bytes().await.unwrap();
    assert!(got == std::fs::read(&song).unwrap());
    assert!(phone.servers()[0].is_away() && phone.servers()[0].plain().is_none());

    // The app keeps where the server is, so that it needs no note the next time.
    let kept = dir.join("phone/servers").join(&phone.servers()[0].config.id).join("spot.json");
    let read = || serde_json::from_slice::<Value>(&std::fs::read(&kept).unwrap_or_default()).unwrap_or_default()["at"].clone();
    until("the address to keep", async || read().is_array()).await;
    let before = read();

    // The server starts again and is still at the same place, so the app finds it there.
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    server.0 = start(&dir, port());
    let restarted = Instant::now();
    until("the way back after a restart", async || ask(&phone, "GET", "/me", None).await.is_ok()).await;
    println!("back after {:?}, of which 9 s are the delay for tests", restarted.elapsed());
    assert_eq!(read(), before);

    // From elsewhere a password does nothing, and neither does a token on another device's connection.
    let s = phone.servers()[0].clone();
    let try_it = async |path: &str, token: &str, body: Value| s.http.post(format!("{}/api/v1{path}", s.base())).bearer_auth(token).json(&body).send().await.unwrap().status().as_u16();
    let login = json!({"username": "listener", "password": "correct horse"});
    assert_eq!(try_it("/login", "", login.clone()).await, 401);
    assert_eq!(try_it("/setup", "", login).await, 401);
    assert_eq!(try_it("/me/invite", &"0".repeat(64), json!({})).await, 401);
    assert_eq!(try_it("/me/invite", &s.config.token, json!({})).await, 200);

    // A code lets a new device in from elsewhere, once.
    let laptop = app("laptop");
    laptop.join(&recovery).await.unwrap();
    assert_eq!(laptop.away(), Some(true));
    until("the laptop's own way in", async || laptop.servers()[0].is_away() && !laptop.songs(&Filter::default()).is_empty()).await;
    assert!(app("thief").join(&recovery).await.is_err());

    // A recovery code ends with the device that made it.
    let code = ask(&phone, "POST", "/me/recovery", None).await.unwrap()["link"].as_str().unwrap().to_owned();

    // A device that was signed out cannot come back, and the others stay.
    let list = ask(&laptop, "GET", "/me/devices", None).await.unwrap();
    let id = list.as_array().unwrap().iter().find(|d| d["name"] == "phone").unwrap()["id"].as_str().unwrap().to_owned();
    ask(&laptop, "DELETE", &format!("/me/devices/{id}"), None).await.unwrap();
    until("the sign-out", async || !phone.servers()[0].is_away() && ask(&phone, "GET", "/me", None).await.is_err()).await;
    until("the laptop", async || ask(&laptop, "GET", "/me", None).await.is_ok()).await;
    assert!(app("late").join(&code).await.is_err());

    // Signing out unused devices leaves the others their way in, also when they have to look for the server again.
    let code = ask(&laptop, "POST", "/me/recovery", None).await.unwrap()["link"].as_str().unwrap().to_owned();
    let tablet = app("tablet");
    tablet.join(&code).await.unwrap();
    until("the tablet", async || laptop.devices().iter().any(|d| d.name == "tablet")).await;
    // Closed, or it would count as used again: it reaches this server directly too.
    drop(tablet);
    until("the server to notice", async || laptop.servers()[0].problem.read().unwrap().is_empty() && laptop.devices().iter().all(|d| d.name != "tablet")).await;
    let year = 365 * 86_400_000_i64;
    let db = rusqlite::Connection::open(dir.join("data/sonora.db")).unwrap();
    until("the tablet's last visit", async || db.execute("UPDATE sessions SET seen=seen-?1 WHERE device='tablet'", [year]).unwrap() == 1).await;
    let list = ask(&laptop, "GET", "/admin/unused?days=90", None).await.unwrap();
    assert_eq!((list["days"].as_i64(), list["devices"].as_array().unwrap().len(), list["devices"][0]["name"].as_str()), (Some(0), 1, Some("tablet")));
    assert!(ask(&laptop, "PUT", "/admin/unused", Some(json!({"days": 90}))).await.is_err(), "it signed out a device that nobody saw");
    ask(&laptop, "PUT", "/admin/unused", Some(json!({"days": 90, "devices": [list["devices"][0]["id"]]}))).await.unwrap();
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    server.0 = start(&dir, port());
    until("the laptop after the sign-out", async || ask(&laptop, "GET", "/me", None).await.is_ok()).await;
    // Not known for a moment while another request looks for the way.
    until("the laptop's way", async || laptop.servers()[0].is_away()).await;
    let tablet = app("tablet");
    assert!(ask(&tablet, "GET", "/me", None).await.is_err());
}
