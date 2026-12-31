//! Follows a feed from a small web server on this computer. Build the server first: `cargo build -p sonora-server`.

use serde_json::{Value, json};
use sonora_core::Sonora;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Host {
    proc: Child,
    base: String,
    dir: PathBuf,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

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

fn target_dir() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/debug/sonora-server");
    p.set_extension(std::env::consts::EXE_EXTENSION);
    p
}

fn spawn(dir: &Path, port: u16) -> Child {
    Command::new(target_dir())
        .args(["--data", dir.join("data").to_str().unwrap(), "--listen", &format!("127.0.0.1:{port}")])
        .stdout(Stdio::null())
        .spawn()
        .expect("build the server first: cargo build -p sonora-server")
}

async fn host(name: &str) -> Host {
    let dir = std::env::temp_dir().join(format!("sonora-test-{name}-{}", sonora_core::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let port = free_port();
    let h = Host { proc: spawn(&dir, port), base: format!("http://127.0.0.1:{port}"), dir };
    until("the server to start", async || reqwest_get(&h.base).await).await;
    h
}

async fn reqwest_get(base: &str) -> bool {
    tokio::net::TcpStream::connect(base.trim_start_matches("http://")).await.is_ok()
}

async fn until(what: &str, mut ok: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !ok().await {
        assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn app(name: &str) -> (Arc<Sonora>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("sonora-app-{name}-{}", sonora_core::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    (Sonora::open(&dir, name, "desktop").unwrap(), dir)
}

fn audio(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio").join(name)).unwrap()
}

/// A podcast's web server. It counts how often each address was read.
struct Web {
    base: String,
    items: Mutex<Vec<(&'static str, &'static str)>>,
    big: Vec<u8>,
    big_reads: AtomicUsize,
}

impl Web {
    async fn start() -> Arc<Self> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web = Arc::new(Self {
            base: format!("http://{}", l.local_addr().unwrap()),
            items: Mutex::new(vec![("one", "/hop/a.mp3"), ("big", "/big.mp3")]),
            big: (0..4_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect(),
            big_reads: AtomicUsize::new(0),
        });
        let w = web.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let w = w.clone();
                tokio::spawn(async move { w.answer(s).await });
            }
        });
        web
    }

    fn feed(&self) -> String {
        let items: String = self.items.lock().unwrap().iter().enumerate().map(|(i, (name, path))| format!(
            "<item><title>{name}</title><guid>{name}</guid><pubDate>{:02} Dec 2026 10:00:00 GMT</pubDate><itunes:duration>40</itunes:duration>
             <description><![CDATA[<p>Notes of {name}</p>]]></description><enclosure url=\"{}{path}\" length=\"12\" type=\"audio/mpeg\"/></item>", i + 1, self.base)).collect();
        format!("<rss><channel><title>Test Show</title><itunes:author>Ada</itunes:author>{items}</channel></rss>")
    }

    async fn answer(&self, mut s: tokio::net::TcpStream) {
        let mut b = vec![];
        while !b.ends_with(b"\r\n\r\n") {
            let mut c = [0; 1024];
            let n = s.read(&mut c).await.unwrap_or(0);
            if n == 0 { return }
            b.extend_from_slice(&c[..n]);
        }
        let req = String::from_utf8(b).unwrap().to_lowercase();
        let path = req.split(' ').nth(1).unwrap();
        let mut slow = false;
        let body = match path {
            "/feed.xml" => self.feed().into_bytes(),
            "/a.mp3" => audio("a.mp3"),
            "/big.mp3" => {
                self.big_reads.fetch_add(1, Ordering::Relaxed);
                slow = true;
                self.big.clone()
            }
            p if p.starts_with("/hop/") => {
                let _ = s.write_all(format!("HTTP/1.1 302 Found\r\nlocation: {}{}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", self.base, &p[4..]).as_bytes()).await;
                return;
            }
            p if p.starts_with("/search?") => json!({"results": [
                {"feedUrl": format!("{}/feed.xml", self.base), "collectionName": "Test Show", "artistName": "Ada", "artworkUrl600": "", "primaryGenreName": "News"},
                {"collectionName": "No feed"}]}).to_string().into_bytes(),
            _ => {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                return;
            }
        };
        let range = req.lines().find_map(|l| l.strip_prefix("range: bytes=")).map(|r| {
            let (a, b) = r.split_once('-').unwrap();
            (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap_or(body.len() - 1))
        });
        let (from, to) = range.unwrap_or((0, body.len() - 1));
        slow &= range.is_none();
        let mut head = format!("HTTP/1.1 {}\r\ncontent-length: {}\r\nconnection: close\r\n", if range.is_some() { "206 Partial Content" } else { "200 OK" }, to - from + 1);
        if range.is_some() {
            head += &format!("content-range: bytes {from}-{to}/{}\r\n", body.len());
        }
        let _ = s.write_all((head + "\r\n").as_bytes()).await;
        for part in body[from..=to].chunks(400_000) {
            if s.write_all(part).await.is_err() { return }
            if slow {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

async fn admin(app: &Sonora, body: Value) {
    app.servers()[0].request("PUT".parse().unwrap(), "/admin/podcasts", Some(body)).await.unwrap();
}

async fn sign_in(app: &Arc<Sonora>, address: &str) -> anyhow::Result<()> {
    let i = app.server_info(address).await?;
    app.add_server(address, &i.pin, "eren", "correct horse").await
}

#[tokio::test(flavor = "multi_thread")]
async fn follow_listen_and_keep_up() {
    let (h, web) = (host("pod").await, Web::start().await);
    let ((phone, d1), (desktop, d2)) = (app("phone"), app("desktop"));
    sign_in(&phone, &h.base).await.unwrap();
    sign_in(&desktop, &h.base).await.unwrap();
    until("both online", async || [&phone, &desktop].iter().all(|a| a.servers()[0].problem.read().unwrap().is_empty())).await;
    let url = format!("{}/feed.xml", web.base);

    // Addresses on the home network need the administrator's permission.
    assert!(phone.open_show(&url).await.unwrap_err().to_string().contains("No podcast could be read"));
    admin(&phone, json!({"homeNetwork": true, "directoryUrl": web.base})).await;

    let found = phone.search_podcasts("test & show", "NL").await.unwrap();
    assert_eq!((found.len(), found[0].title.as_str()), (1, "Test Show"));
    let id = phone.open_show(&found[0].url).await.unwrap();
    assert_eq!(found[0].id, id);
    assert_eq!(phone.shows()[0].show.followed, 0);
    phone.follow_show(&id, true).await.unwrap();
    until("the other device", async || desktop.shows().first().is_some_and(|s| s.show.followed > 0 && s.show.episodes.len() == 2)).await;
    let ep = |title: &str| phone.shows()[0].show.episodes.iter().find(|e| e.title == title).unwrap().id.clone();
    let (one, big) = (ep("one"), ep("big"));
    assert_eq!(phone.shows()[0].show.episodes[0].id, big, "newest first");
    assert_eq!(phone.episode_notes(&one).await.unwrap(), "Notes of one");

    // The feed says 12 bytes, but the download is the whole file.
    phone.download(std::slice::from_ref(&one));
    until("the download", async || phone.downloading().is_empty()).await;
    let server = phone.servers()[0].config.id.clone();
    let copy = std::fs::read(d1.join("downloads").join(&server).join(format!("{one}.mp3"))).unwrap();
    assert!(copy == audio("a.mp3"));
    assert_eq!(phone.waveform(&one).await.unwrap().len(), 1000);

    // Saved episodes and positions reach the other device. The end counts as played.
    phone.set_liked(&one, true).await.unwrap();
    phone.set_played(std::slice::from_ref(&big), true).await.unwrap();
    desktop.servers()[0].sync().await.unwrap();
    assert!(desktop.liked().contains(&one));
    assert!(desktop.episode_progress()[&big].played);

    // Plays through the normal player.
    desktop.play(std::slice::from_ref(&one), 0, None);
    assert_eq!(desktop.player().queue()[0].song.track().artist, "Test Show");

    // New episodes arrive, and are downloaded when asked to.
    phone.set_auto_download(&id, true);
    web.items.lock().unwrap().push(("late", "/hop/b.mp3"));
    web.items.lock().unwrap()[1] = ("moved", "/a.mp3"); // "big" was withdrawn from the middle
    tokio::time::sleep(Duration::from_millis(5100)).await; // refreshing more often does nothing
    phone.refresh_show(&id).await.unwrap();
    let titles: Vec<_> = phone.shows()[0].show.episodes.iter().map(|e| e.title.clone()).collect();
    assert_eq!(titles, ["late", "moved", "one"]);

    phone.follow_show(&id, false).await.unwrap();
    until("unfollowed elsewhere", async || desktop.shows().first().is_some_and(|s| s.show.followed == 0)).await;
    for d in [d1, d2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_while_arriving_and_fetches_once() {
    let (h, web) = (host("arrive").await, Web::start().await);
    let (a, dir) = app("phone");
    sign_in(&a, &h.base).await.unwrap();
    until("online", async || a.servers()[0].problem.read().unwrap().is_empty()).await;
    admin(&a, json!({"homeNetwork": true})).await;
    a.open_show(&format!("{}/feed.xml", web.base)).await.unwrap();
    let big = a.shows()[0].show.episodes.iter().find(|e| e.title == "big").unwrap().id.clone();
    let s = &a.servers()[0];
    let read = async |range: Option<&str>| {
        let mut r = reqwest::Client::new().get(format!("{}/api/v1/tracks/{big}/stream", h.base)).bearer_auth(&s.config.token);
        if let Some(v) = range {
            r = r.header("range", v);
        }
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.bytes().await.unwrap())
    };
    let t = Instant::now();
    let (status, start) = read(Some("bytes=0-99999")).await;
    assert!(status == 206 && start == web.big[..100_000]);
    let (status, end) = read(Some("bytes=3999000-")).await;
    assert!(status == 206 && end == web.big[3_999_000..]);
    assert!(t.elapsed() < Duration::from_millis(1500), "must not wait for the whole episode: {:?}", t.elapsed());
    let ((_, all), (_, middle)) = tokio::join!(read(None), read(Some("bytes=900000-1099999")));
    assert!(all == web.big && middle == web.big[900_000..1_100_000]);
    assert_eq!(read(Some("bytes=4000000-")).await.0, 416);
    assert_eq!(web.big_reads.load(Ordering::Relaxed), 2, "once whole, and once for the far part");
    let _ = std::fs::remove_dir_all(dir);
}
