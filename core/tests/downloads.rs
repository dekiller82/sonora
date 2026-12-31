//! Interrupts downloads from a real server. Build the server first: `cargo build -p sonora-server`.

use serde_json::json;
use sonora_core::Sonora;
use sonora_core::library::Filter;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

const MB: u64 = 1 << 20;

struct Host {
    proc: Child,
    dir: PathBuf,
    line: Arc<Line>,
    address: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The connection to the server, which stops after `left` bytes.
struct Line {
    left: AtomicU64,
    used: AtomicU64,
}

async fn carry(line: Arc<Line>, l: TcpListener, port: u16) {
    while let Ok((mut app, _)) = l.accept().await {
        let line = line.clone();
        tokio::spawn(async move {
            let Ok(mut server) = TcpStream::connect(("127.0.0.1", port)).await else { return };
            let ((mut ar, mut aw), (mut sr, mut sw)) = (app.split(), server.split());
            let down = async {
                let mut b = vec![0; 16384];
                while let Ok(n @ 1..) = sr.read(&mut b).await {
                    while line.left.load(SeqCst) < n as u64 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    line.left.fetch_sub(n as u64, SeqCst);
                    line.used.fetch_add(n as u64, SeqCst);
                    if aw.write_all(&b[..n]).await.is_err() {
                        return;
                    }
                }
            };
            tokio::select! { _ = down => {} _ = tokio::io::copy(&mut ar, &mut sw) => {} }
        });
    }
}

/// A song of 12 MB that sounds like noise, which no compression makes smaller.
fn song(path: &Path, mut seed: u32) {
    let len = 12 * MB as u32;
    let mut b = [b"RIFF".as_slice(), &(len + 36).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &2u16.to_le_bytes(), &44100u32.to_le_bytes(), &176_400u32.to_le_bytes(), &4u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &len.to_le_bytes()].concat();
    while b.len() < len as usize + 44 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        b.push((seed >> 24) as u8);
    }
    std::fs::write(path, b).unwrap();
}

async fn until(what: &str, mut ok: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !ok().await {
        assert!(t.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn host(songs: &[&str]) -> Host {
    let dir = std::env::temp_dir().join(format!("sonora-downloads-{}", sonora_core::random_id()));
    std::fs::create_dir_all(dir.join("music")).unwrap();
    for (i, s) in songs.iter().enumerate() {
        song(&dir.join("music").join(s), i as u32 + 1);
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut exe = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/debug/sonora-server");
    exe.set_extension(std::env::consts::EXE_EXTENSION);
    let proc = Command::new(exe)
        .args(["--data", dir.join("data").to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")])
        .stdout(Stdio::null())
        .spawn()
        .expect("build the server first: cargo build -p sonora-server");
    until("the server to start", async || TcpStream::connect(("127.0.0.1", port)).await.is_ok()).await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = l.local_addr().unwrap().to_string();
    let line = Arc::new(Line { left: AtomicU64::new(u64::MAX / 2), used: AtomicU64::new(0) });
    tokio::spawn(carry(line.clone(), l, port));
    Host { proc, dir, line, address }
}

/// An app that can be closed in the middle of its work, as a phone does.
struct App {
    app: Arc<Sonora>,
    rt: Runtime,
}

impl App {
    fn open(dir: &Path, kind: &str) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let rt = Runtime::new().unwrap();
        let app = {
            let _in = rt.enter();
            Sonora::open(dir, "test", kind).unwrap()
        };
        Self { app, rt }
    }

    fn close(self) {
        self.rt.shutdown_background();
    }

    async fn sign_in(&self, h: &Host, songs: usize) -> Vec<String> {
        let (app, address, music) = (self.app.clone(), h.address.clone(), h.dir.join("music"));
        self.rt
            .spawn(async move {
                let i = app.server_info(&address).await.unwrap();
                app.add_server(&address, &i.pin, "eren", "correct horse").await.unwrap();
                while !app.servers()[0].problem.read().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let body = json!({"name": "Music", "kind": "music", "path": music});
                app.servers()[0].request("POST".parse().unwrap(), "/admin/libraries", Some(body)).await.unwrap();
            })
            .await
            .unwrap();
        until("the library", async || self.keys().len() == songs).await;
        self.keys()
    }

    fn keys(&self) -> Vec<String> {
        self.app.songs(&Filter::default()).iter().map(|s| s.key.clone()).collect()
    }
}

/// Sizes of the files with this ending in the downloads.
fn files(dir: &Path, ext: &str) -> Vec<(PathBuf, u64)> {
    let servers = std::fs::read_dir(dir.join("downloads")).unwrap().flatten();
    let all = servers.flat_map(|s| std::fs::read_dir(s.path()).unwrap().flatten());
    all.filter(|f| f.path().extension().is_some_and(|e| e == ext)).filter_map(|f| Some((f.path(), f.metadata().ok()?.len()))).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_go_on_after_a_restart() {
    let h = host(&["one.wav", "two.wav"]).await;
    let dir = h.dir.join("app");
    let a = App::open(&dir, "desktop");
    let keys = a.sign_in(&h, 2).await;
    // The connection stops in the middle of the first song, and the app is closed.
    h.line.left.store(7 * MB, SeqCst);
    a.app.download(&keys);
    until("a part", async || files(&dir, "part").iter().any(|f| f.1 > 5 * MB)).await;
    a.close();
    h.line.left.store(u64::MAX / 2, SeqCst);
    h.line.used.store(0, SeqCst);

    let a = App::open(&dir, "desktop");
    assert_eq!(a.app.downloading(), keys);
    until("both songs", async || a.app.downloading().is_empty()).await;
    let used = h.line.used.load(SeqCst);
    assert!((20 * MB..21 * MB).contains(&used), "4 of 24 MB were there already, and {used} bytes came");
    let mut got: Vec<_> = files(&dir, "wav").iter().map(|f| std::fs::read(&f.0).unwrap()).collect();
    let mut real: Vec<_> = ["one.wav", "two.wav"].iter().map(|f| std::fs::read(h.dir.join("music").join(f)).unwrap()).collect();
    got.sort();
    real.sort();
    assert!(got == real);
    assert!(files(&dir, "part").is_empty());
    a.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changed_is_not_mixed_with_its_old_part() {
    let h = host(&["one.wav"]).await;
    let dir = h.dir.join("app");
    let a = App::open(&dir, "desktop");
    let keys = a.sign_in(&h, 1).await;
    h.line.left.store(7 * MB, SeqCst);
    a.app.download(&keys);
    until("a part", async || files(&dir, "part").iter().any(|f| f.1 > 5 * MB)).await;
    a.close();
    song(&h.dir.join("music/one.wav"), 99); // the same size
    h.line.left.store(u64::MAX / 2, SeqCst);
    let a = App::open(&dir, "desktop");
    until("the song", async || a.app.downloading().is_empty()).await;
    assert!(std::fs::read(&files(&dir, "wav")[0].0).unwrap() == std::fs::read(h.dir.join("music/one.wav")).unwrap());
    a.close();
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_download_over_mobile_data_only_when_allowed() {
    let h = host(&["one.wav"]).await;
    let dir = h.dir.join("app");
    let a = App::open(&dir, "phone");
    let keys = a.sign_in(&h, 1).await;
    let quiet = async || {
        tokio::time::sleep(Duration::from_millis(500)).await; // for what was on its way
        let before = h.line.used.load(SeqCst);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(h.line.used.load(SeqCst) - before < 100_000);
        assert!(a.app.downloads_wait() && a.app.downloading() == keys);
    };
    a.app.download(&keys);
    quiet().await; // the kind of connection is not known yet
    assert!(files(&dir, "part").is_empty());
    a.app.set_metered(true);
    quiet().await;
    // On Wi-Fi it starts, and leaving the Wi-Fi stops it at once.
    h.line.left.store(7 * MB, SeqCst);
    a.app.set_metered(false);
    until("a part", async || files(&dir, "part").iter().any(|f| f.1 > 5 * MB)).await;
    a.app.set_metered(true);
    h.line.left.store(u64::MAX / 2, SeqCst);
    quiet().await;
    a.app.set_mobile_downloads(true);
    until("the song", async || a.app.downloading().is_empty()).await;
    assert!(!a.app.downloads_wait());

    // A cancelled download leaves nothing.
    a.app.remove_downloads(&keys);
    assert!(files(&dir, "wav").is_empty() && !a.app.is_downloaded(&a.app.song(&keys[0]).unwrap()));
    h.line.left.store(7 * MB, SeqCst);
    a.app.download(&keys);
    until("a part", async || files(&dir, "part").iter().any(|f| f.1 > 5 * MB)).await;
    a.app.remove_downloads(&keys);
    until("the part to go", async || files(&dir, "part").is_empty()).await;
    assert!(a.app.downloading().is_empty());
    a.close();
}
