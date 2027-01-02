//! Runs real servers and uses them the way an app does. Build the server first: `cargo build -p sonora-server`.

use serde_json::json;
use sonora_core::library::Filter;
use sonora_core::{Event, Sonora};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Host {
    proc: Child,
    base: String,
    port: u16,
    dir: PathBuf,
    music: PathBuf,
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

fn show() {
    let _ = tracing_subscriber::fmt().with_env_filter("sonora_core::server=debug").with_test_writer().try_init();
}

async fn host(name: &str, files: &[(&str, &str)]) -> Host {
    show();
    let dir = std::env::temp_dir().join(format!("sonora-test-{name}-{}", sonora_core::random_id()));
    let music = dir.join("music");
    std::fs::create_dir_all(&music).unwrap();
    for (from, to) in files {
        let to = music.join(to);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio").join(from), to).unwrap();
    }
    let port = free_port();
    let h = Host { proc: spawn(&dir, port), base: format!("http://127.0.0.1:{port}"), port, dir, music };
    until("the server to start", async || reqwest_get(&h.base).await).await;
    h
}

/// Whether the server answers. A connection alone proves nothing: while another test starts a program, that one briefly
/// holds a copy of the socket with which `free_port` tried the port.
async fn reqwest_get(base: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Ok(mut s) = tokio::net::TcpStream::connect(base.trim_start_matches("http://")).await else { return false };
    let _ = s.write_all(b"GET /api/v1/server HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").await;
    s.read_u8().await.is_ok()
}

async fn until(what: &str, mut ok: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while !ok().await {
        assert!(t.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn app(name: &str) -> (Arc<Sonora>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("sonora-app-{name}-{}", sonora_core::random_id()));
    std::fs::create_dir_all(&dir).unwrap();
    (Sonora::open(&dir, name, "desktop").unwrap(), dir)
}

async fn sign_in(app: &Arc<Sonora>, address: &str, name: &str, password: &str) -> anyhow::Result<()> {
    let i = app.server_info(address).await?;
    app.add_server(address, &i.pin, name, password).await
}

async fn add_library(app: &Sonora, h: &Host) {
    let s = app.servers().into_iter().find(|s| s.config.address == h.base).unwrap();
    // Its songs may show up before the first sync is done, and until then it does not count as online.
    until("the first sync", async || s.problem.read().unwrap().is_empty()).await;
    let body = json!({"name": "Music", "kind": "music", "path": h.music});
    s.request("POST".parse().unwrap(), "/admin/libraries", Some(body)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connected_device_counts_as_used() {
    let h = host("used", &[]).await;
    let (app, _d) = app("desktop");
    sign_in(&app, &h.base, "eren", "correct horse").await.unwrap();
    until("the link", async || app.servers()[0].problem.read().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let db = rusqlite::Connection::open(h.dir.join("data/sonora.db")).unwrap();
    db.execute("UPDATE sessions SET seen=1", []).unwrap();
    // The app asks for nothing, and only its link stays open.
    until("the note that it is in use", async || db.query_row("SELECT seen>1 FROM sessions", [], |r| r.get::<_, bool>(0)).unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_become_one_library() {
    // Both servers have a.flac at the same place in the tags, and each has something of its own.
    let one = host("one", &[("a.flac", "Band/Album/01 First.flac"), ("b.flac", "Band/Album/02 Second.flac")]).await;
    let two = host("two", &[("a.mp3", "Band/Album/01 First.mp3"), ("b.opus", "Other/Record/01 Third.opus")]).await;
    let (app, dir) = app("phone");
    for h in [&one, &two] {
        sign_in(&app, &h.base, "eren", "correct horse").await.unwrap();
        add_library(&app, h).await;
    }
    let all = || app.songs(&Filter::default());
    until("both libraries", async || all().iter().map(|s| s.sources.len()).sum::<usize>() == 4).await;
    let songs = all();
    let titles: Vec<_> = songs.iter().map(|s| (s.track().title.as_str(), s.sources.len(), s.track().lossless)).collect();
    assert_eq!(titles, [("First", 2, true), ("Second", 1, true), ("Third", 1, false)]);

    // Filters by server and quality.
    let id = |h: &Host| app.servers().into_iter().find(|s| s.config.address == h.base).unwrap().config.id.clone();
    let on_two = app.songs(&Filter { servers: vec![id(&two)], ..Default::default() });
    assert_eq!(on_two.iter().map(|s| s.track().codec.as_str()).collect::<Vec<_>>(), ["mp3", "opus"]);
    assert_eq!(app.songs(&Filter { lossless_only: true, ..Default::default() }).len(), 2);

    // Likes reach every copy. Playlists can mix songs of several servers.
    let (first, second, third) = (songs[0].key.clone(), songs[1].key.clone(), songs[2].key.clone());
    app.set_liked(&first, true).await.unwrap();
    assert_eq!(app.servers().iter().map(|s| s.user.read().unwrap().likes.len()).collect::<Vec<_>>(), [1, 1]);
    app.create_playlist("Mine", &[first.clone(), second.clone(), first.clone()]).await.unwrap();
    assert_eq!(app.playlists()[0].songs.len(), 3);
    app.create_playlist("Mixed", &[third.clone(), second.clone(), first.clone()]).await.unwrap();
    let mixed = || app.playlists().into_iter().find(|p| p.name == "Mixed").unwrap();
    let names = |p: &sonora_core::PlaylistView| p.songs.iter().map(|s| s.key.clone()).collect::<Vec<_>>();
    assert_eq!(names(&mixed()), [third.clone(), second.clone(), first.clone()]);
    // Someone who only knows one of the servers sees a part, and does not lose the rest by changing it.
    let (other, d3) = self::app("other");
    let home = [&one, &two].into_iter().find(|h| id(h) == mixed().server).unwrap();
    sign_in(&other, &home.base, "eren", "correct horse").await.unwrap();
    until("the part", async || other.playlists().iter().any(|p| p.name == "Mixed" && p.songs.len() == 2)).await;
    let part = other.playlists().into_iter().find(|p| p.name == "Mixed").unwrap();
    let turned: Vec<_> = names(&part).into_iter().rev().collect();
    other.save_playlist(&part.server, &part.id, None, Some(turned.clone()), None).await.unwrap();
    until("all songs in the new order", async || {
        app.servers().iter().find(|s| s.config.id == part.server).unwrap().sync_user().await.unwrap();
        let now = names(&mixed());
        now.len() == 3 && now.iter().filter(|k| turned.contains(k)).eq(turned.iter())
    }).await;
    drop(other);
    let _ = std::fs::remove_dir_all(d3); // its last work may still write there

    assert_eq!(app.waveform(&first).await.unwrap().len(), 1000);

    // Downloads are complete copies, and stay usable when the server is gone.
    app.download(std::slice::from_ref(&second));
    until("the download", async || app.downloading().is_empty()).await;
    let c = &songs[1].sources[0];
    let wave = dir.join("cache").join(format!("{}-{}.wave3", c.track.id, c.track.size));
    until("its waveform", async || wave.exists()).await;
    // One from an older version is replaced when the app connects again.
    let (old, older) = (wave.with_extension("wave2"), wave.with_extension("wave"));
    std::fs::rename(&wave, &old).unwrap();
    std::fs::copy(&old, &older).unwrap();
    let again = Sonora::open(&dir, "again", "desktop").unwrap();
    until("a new waveform", async || wave.exists() && !old.exists() && !older.exists()).await;
    drop(again);
    let copy = std::fs::read(dir.join("downloads").join(&c.server).join(format!("{}.flac", c.track.id))).unwrap();
    assert!(copy == std::fs::read(one.music.join("Band/Album/02 Second.flac")).unwrap());

    // A renamed file keeps its id, so the like survives.
    std::fs::rename(one.music.join("Band/Album"), one.music.join("Band/Renamed")).unwrap();
    std::fs::rename(two.music.join("Band/Album/01 First.mp3"), two.music.join("Band/Album/09 Moved.mp3")).unwrap();
    until("the rename", async || all().iter().any(|s| s.track().title == "Moved")).await;
    until("the like to follow", async || app.liked().len() == 2).await;

    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_see_each_other_and_take_commands() {
    let h = host("hub", &[("a.flac", "Band/Album/01 First.flac")]).await;
    let ((phone, d1), (desktop, d2)) = (app("phone"), app("desktop"));
    sign_in(&phone, &h.base, "eren", "correct horse").await.unwrap();
    sign_in(&desktop, &h.base, "eren", "correct horse").await.unwrap();
    assert!(sign_in(&desktop, &h.base, "eren", "wrong password").await.unwrap_err().to_string().contains("Wrong user name"));
    until("both devices", async || phone.devices().len() == 2 && desktop.devices().len() == 2).await;
    let other = phone.devices().into_iter().find(|d| !d.this).unwrap();
    assert_eq!(other.name, "desktop");
    phone.send_command(&other.id, json!({"action": "volume", "volume": 0.25})).unwrap();
    until("the volume", async || desktop.player().state().borrow().volume == 0.25).await;
    until("the report", async || phone.devices().iter().any(|d| !d.this && d.state["volume"] == 0.25)).await;
    for d in [d1, d2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_device_controls_another_and_takes_over() {
    let h = host("connect", &[("a.flac", "Band/Album/01 First.flac"), ("b.flac", "Band/Album/02 Second.flac"), ("b.opus", "Other/Record/01 Third.opus")]).await;
    let ((phone, d1), (desktop, d2)) = (app("phone"), app("desktop"));
    for a in [&phone, &desktop] {
        sign_in(a, &h.base, "eren", "correct horse").await.unwrap();
    }
    add_library(&phone, &h).await;
    let songs = |a: &Sonora| a.songs(&Filter::default()).iter().map(|s| s.key.clone()).collect::<Vec<_>>();
    until("the library", async || songs(&phone).len() == 3 && songs(&desktop).len() == 3).await;
    until("both devices", async || phone.devices().iter().filter(|d| d.controllable).count() == 2 && desktop.devices().len() == 2).await;
    let keys = songs(&phone);
    let id = |a: &Sonora| a.devices().into_iter().find(|d| !d.this).unwrap().id;
    let there = id(&phone);
    let queue = |a: &Sonora| a.player().queue().iter().map(|i| i.song.key.clone()).collect::<Vec<_>>();
    let shown = |a: &Sonora| a.shown_queue().iter().map(|i| i.song.key.clone()).collect::<Vec<_>>();
    let playing_key = |a: &Sonora| a.player().state().borrow().current.as_ref().map(|i| i.song.key.clone());
    let view = |a: &Sonora| a.view().borrow().clone();

    // Songs picked on the phone play on the desktop, and only there.
    phone.control(Some(&there)).unwrap();
    until("the view", async || view(&phone).device == "desktop").await;
    phone.start(&keys, 1, None);
    until("the desktop to get the queue", async || queue(&desktop) == keys && playing_key(&desktop) == Some(keys[1].clone())).await;
    until("the phone to show it", async || shown(&phone) == keys && view(&phone).state.current.is_some_and(|i| i.song.key == keys[1])).await;
    assert!(queue(&phone).is_empty());

    // Every button works there.
    phone.press(json!({"action": "pause"}));
    until("the pause", async || !desktop.player().state().borrow().playing && !view(&phone).state.playing).await;
    phone.press(json!({"action": "seek", "positionMs": 700}));
    until("the seek", async || (650..800).contains(&desktop.player().state().borrow().position_ms)).await;
    until("the position", async || (650..800).contains(&view(&phone).state.position_ms)).await;
    for v in [0.9, 0.8, 0.5, 0.3] {
        phone.press(json!({"action": "volume", "volume": v}));
    }
    until("the last volume", async || desktop.player().state().borrow().volume == 0.3).await;
    phone.press(json!({"action": "repeat", "mode": "All"}));
    phone.press(json!({"action": "sleep", "minutes": 5}));
    until("repeat and the timer", async || { let s = view(&phone).state; s.repeat == sonora_core::player::Repeat::All && s.sleep.is_some() && desktop.player().state().borrow().sleep.is_some() }).await;
    let last = phone.shown_queue()[2].uid;
    phone.press(json!({"action": "move", "uid": last, "to": 0}));
    let moved = [&keys[2], &keys[0], &keys[1]].map(String::clone);
    assert_eq!(shown(&phone), moved, "the phone does not wait for the desktop");
    until("the move", async || queue(&desktop) == moved).await;
    phone.enqueue(&keys[..1], false);
    until("the added song", async || queue(&desktop).len() == 4 && shown(&phone) == queue(&desktop)).await;

    // The music moves to the phone, with its queue and position.
    desktop.player().seek(500);
    until("the seek", async || (450..600).contains(&desktop.player().state().borrow().position_ms)).await;
    let before = queue(&desktop);
    phone.take(&there).unwrap();
    until("the phone to have it", async || queue(&phone) == before && playing_key(&phone) == Some(keys[1].clone())).await;
    assert_eq!(phone.player().state().borrow().repeat, sonora_core::player::Repeat::All);
    until("the own player", async || view(&phone).device.is_empty()).await;
    phone.player().set_playing(false);

    // And back, where the phone becomes the remote control.
    phone.transfer(&there).unwrap();
    until("the desktop again", async || phone.controlling() == Some(there.clone()) && view(&phone).device == "desktop" && queue(&desktop) == before).await;

    // A device that does not want to be controlled does nothing, and the other one lets go.
    desktop.set_controllable(false).unwrap();
    until("the phone to let go", async || phone.controlling().is_none()).await;
    assert!(phone.control(Some(&there)).is_err() && phone.take(&there).is_err());
    let volume = desktop.player().state().borrow().volume;
    for c in [json!({"action": "volume", "volume": 0.77}), json!({"action": "play", "keys": keys, "index": 0}), json!({"action": "hand_over"})] {
        phone.send_command(&there, c).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((desktop.player().state().borrow().volume, queue(&desktop)), (volume, before.clone()));
    // It can still take music itself.
    phone.player().set_playing(false);
    phone.play(&keys, 2, None);
    until("the phone's queue", async || playing_key(&phone) == Some(keys[2].clone())).await;
    desktop.take(&id(&desktop)).unwrap();
    until("the desktop to have it", async || playing_key(&desktop) == Some(keys[2].clone()) && queue(&desktop) == keys).await;
    for d in [d1, d2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn library_survives_restarts_and_comes_back_online() {
    let mut h = host("restart", &[("a.flac", "Band/Album/01 First.flac"), ("b.flac", "Band/Album/02 Second.flac")]).await;
    let (app, dir) = app("laptop");
    sign_in(&app, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&app, &h).await;
    until("the library", async || app.songs(&Filter::default()).len() == 2).await;
    let keys: Vec<_> = app.songs(&Filter::default()).iter().map(|s| s.key.clone()).collect();
    app.create_playlist("Both", &keys).await.unwrap();
    app.download(&keys[1..]);
    until("the download", async || app.downloading().is_empty()).await;
    h.proc.kill().unwrap();
    h.proc.wait().unwrap();
    until("offline", async || !app.servers()[0].problem.read().unwrap().is_empty()).await;
    // A short drop changes nothing. Then only the download is left, and the playlist still knows both.
    let shown = |a: &Sonora| a.songs(&Filter::default()).iter().map(|s| s.key.clone()).collect::<Vec<_>>();
    assert_eq!(shown(&app), keys);
    until("the song to be hidden", async || shown(&app) == keys[1..]).await;
    assert_eq!(app.songs(&Filter { unavailable: true, ..Default::default() }).len(), 2);
    assert_eq!(app.playlists()[0].songs.iter().map(|s| app.is_available(s)).collect::<Vec<_>>(), [false, true]);
    app.play(&keys, 0, None);
    assert_eq!(app.player().queue().iter().map(|i| i.song.key.clone()).collect::<Vec<_>>(), keys[1..]);
    // An older app would have fetched the songs without the fields that it did not know.
    let file = dir.join("servers").join(&app.servers()[0].config.id).join("library.json");
    drop(app);
    let mut old: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("knows").unwrap();
    old["tracks"].as_object_mut().unwrap().values_mut().for_each(|t| t["genre"] = json!("not from the server"));
    std::fs::write(&file, old.to_string()).unwrap();

    // The app does not open with songs that vanish a moment later.
    let again = Sonora::open(&dir, "laptop", "desktop").unwrap();
    assert_eq!(shown(&again), keys[1..]);
    let mut events = again.events();
    h.proc = spawn(&h.dir, h.port);
    until("the server to start", async || reqwest_get(&h.base).await).await;
    again.reconnect();
    until("online again", async || again.servers()[0].problem.read().unwrap().is_empty() && shown(&again) == keys).await;
    until("whole songs", async || again.songs(&Filter::default()).iter().all(|s| s.track().genre != "not from the server")).await;
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| e == Event::Servers));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn positions_from_offline_listening_reach_the_server() {
    use sonora_core::server::Progress;
    let mut h = host("positions", &[("a.flac", "Writer/Book/01 One.flac"), ("b.flac", "Writer/Book/02 Two.flac")]).await;
    let ((phone, d1), (desktop, d2)) = (app("phone"), app("desktop"));
    sign_in(&phone, &h.base, "eren", "correct horse").await.unwrap();
    sign_in(&desktop, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&phone, &h).await;
    until("the library", async || phone.songs(&Filter::default()).len() == 2).await;
    let ids: Vec<_> = phone.songs(&Filter::default()).iter().map(|s| s.sources[0].track.id.clone()).collect();
    let at = sonora_core::now_ms();
    let place = |track: &str, position_ms, at| Progress { track: track.into(), position_ms, at, played: false };
    let known = |a: &Sonora| {
        let mut all: Vec<_> = a.servers()[0].user.read().unwrap().progress.iter().map(|p| (p.track.clone(), p.position_ms)).collect();
        all.sort();
        all
    };
    let expected = |one, two| {
        let mut all = vec![(ids[0].clone(), one), (ids[1].clone(), two)];
        all.sort();
        all
    };
    // The desktop went further in the second file, after the phone lost its connection.
    desktop.servers()[0].add_position(place(&ids[1], 700, at - 1000));
    desktop.servers()[0].send_positions().await.unwrap();
    h.proc.kill().unwrap();
    h.proc.wait().unwrap();
    until("offline", async || !phone.servers()[0].problem.read().unwrap().is_empty()).await;
    let s = phone.servers()[0].clone();
    s.add_position(place(&ids[0], 100, at - 4000));
    s.add_position(place(&ids[0], 300, at - 3000));
    s.add_position(place(&ids[1], 200, at - 2000));
    s.add_position(place("gone", 50, at - 2000)); // must not hold up the others
    assert!(s.send_positions().await.is_err());
    drop((s, phone));

    // They survive a restart of the app.
    let phone = Sonora::open(&d1, "phone", "desktop").unwrap();
    assert!(expected(300, 200).iter().all(|p| known(&phone).contains(p)));
    h.proc = spawn(&h.dir, h.port);
    until("the server to start", async || reqwest_get(&h.base).await).await;
    phone.reconnect();
    until("online again", async || phone.servers()[0].problem.read().unwrap().is_empty()).await;
    assert_eq!(known(&phone), expected(300, 700));
    until("the other device", async || desktop.servers()[0].sync_user().await.is_ok() && known(&desktop) == expected(300, 700)).await;
    for d in [d1, d2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_access_clears_the_device() {
    let h = host("access", &[("a.flac", "Band/Album/01 First.flac")]).await;
    let ((owner, d1), (friend, d2)) = (app("owner"), app("friend"));
    sign_in(&owner, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&owner, &h).await;
    let admin = async |method: &str, path: &str, body| owner.servers()[0].request(method.parse().unwrap(), path, body).await.unwrap();
    admin("POST", "/admin/users", Some(json!({"name": "sam", "password": "correct horse", "allLibraries": true}))).await;
    let users: serde_json::Value = admin("GET", "/admin/users", None).await.json().await.unwrap();
    let sam = format!("/admin/users/{}", users.as_array().unwrap().iter().find(|u| u["name"] == "sam").unwrap()["id"]);
    sign_in(&friend, &h.base, "sam", "correct horse").await.unwrap();
    let everything = || friend.songs(&Filter { unavailable: true, ..Default::default() });
    let folder = d2.join("downloads").join(&friend.servers()[0].config.id);
    let files = || std::fs::read_dir(&folder).map_or(0, |d| d.count());
    let get = async || {
        until("the library", async || everything().len() == 1).await;
        let keys = [everything()[0].key.clone()];
        let (app, song) = (friend.clone(), everything()[0].clone());
        tokio::task::spawn_blocking(move || while app.open_song(&song, Default::default()).unwrap().next().unwrap().is_none() {}).await.unwrap();
        until("the cache", async || friend.song_cache_used() > 0).await;
        friend.download(&keys);
        until("the download", async || friend.downloading().is_empty() && files() == 1).await;
        friend.play(&keys, 0, None);
        until("the queue", async || friend.player().state().borrow().current.is_some()).await;
    };
    let nothing = async || {
        until("the songs to go", async || everything().is_empty()).await;
        until("the player to forget", async || friend.player().queue().is_empty() && friend.player().state().borrow().current.is_none()).await;
        assert_eq!(friend.song_cache_used(), 0);
    };
    friend.set_song_cache(100).unwrap();

    // Without the library, its songs and their downloads go.
    get().await;
    admin("PUT", &sam, Some(json!({"allLibraries": false, "libraries": []}))).await;
    nothing().await;
    assert_eq!(files(), 0);

    // Without the account, the saved lists go too.
    admin("PUT", &sam, Some(json!({"allLibraries": true}))).await;
    get().await;
    admin("DELETE", &sam, None).await;
    nothing().await;
    assert!(friend.servers()[0].problem.read().unwrap().contains("sign in"));
    let left: Vec<_> = std::fs::read_dir(d2.join("servers").join(&friend.servers()[0].config.id)).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|f| f != "plays.json").collect();
    assert!(left.is_empty(), "{left:?}");
    drop((owner, friend));
    let _ = (std::fs::remove_dir_all(d1), std::fs::remove_dir_all(d2));
}

/// The server gets another address while the app is running, as when a router hands out a new one.
#[tokio::test(flavor = "multi_thread")]
async fn found_at_home_and_joined_by_code() {
    let mut h = host("home", &[("a.flac", "A/B/01 One.flac")]).await;
    let (admin, _a) = app("desk");
    sign_in(&admin, &h.base, "eren", "correct horse").await.unwrap();
    let post = async |s: &sonora_core::server::Server, path: &str| s.request("POST".parse().unwrap(), path, None).await.unwrap().json::<serde_json::Value>().await.unwrap();
    let id = admin.servers()[0].config.id.clone();
    let open = |h: &mut Host| {
        h.proc.kill().unwrap();
        h.proc.wait().unwrap();
        h.port = free_port();
        h.proc = Command::new(target_dir()).args(["--data", h.dir.join("data").to_str().unwrap(), "--listen", &format!("0.0.0.0:{}", h.port)]).stdout(Stdio::null()).spawn().unwrap();
    };
    open(&mut h);
    let find = async || sonora_core::discover::servers().await.unwrap().into_iter().find(|f| f.id == id);
    until("the server to answer", async || find().await.is_some()).await;
    let moved = async |a: &Sonora, port: u16| until("the new address", async || a.servers()[0].address().ends_with(&format!(":{port}")) && a.servers()[0].problem.read().unwrap().is_empty()).await;
    moved(&admin, h.port).await;

    // Another device gets nothing without encryption, except a song that somebody signed a link for.
    if let Some(ip) = if_addrs::get_if_addrs().unwrap().into_iter().map(|i| i.ip()).find(|i| i.is_ipv4() && !i.is_loopback()) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let status = async |method: &str, path: &str| {
            let mut s = tokio::net::TcpStream::connect((ip, h.port)).await.unwrap();
            s.write_all(format!("{method} {path} HTTP/1.1\r\nhost: {ip}\r\nconnection: close\r\ncontent-length: 0\r\n\r\n").as_bytes()).await.unwrap();
            let mut b = vec![];
            s.read_to_end(&mut b).await.unwrap();
            String::from_utf8_lossy(&b[9..12]).into_owned()
        };
        add_library(&admin, &h).await;
        until("the song", async || !admin.songs(&Filter::default()).is_empty()).await;
        let track = admin.songs(&Filter::default())[0].track().id.clone();
        let link = post(&admin.servers()[0], &format!("/tracks/{track}/link")).await["path"].as_str().unwrap().to_owned();
        assert_eq!(status("GET", &link).await, "200");
        assert_eq!(status("GET", &link.replace("sig=", "sig=0")).await, "401");
        assert_eq!(status("GET", "/").await, "307");
        for (m, p) in [("POST", "/api/v1/login"), ("GET", "/api/v1/server"), ("GET", "/api/v1/server?sig=1"), ("POST", &link)] {
            assert_eq!(status(m, p).await, "426", "{m} {p}");
        }
    }

    let made = post(&admin.servers()[0], "/me/invite").await;
    let link = made["link"].as_str().unwrap().to_owned();
    let code = link.split_once("&code=").unwrap().1[..32].to_owned();
    let key = admin.servers()[0].config.pin.clone().unwrap();
    assert!(link.starts_with("sonora://join?address=") && link.ends_with(&key));
    let link = format!("sonora://join?address=127.0.0.1:{}&code={code}&key={key}", h.port);
    // Another server at that address gets nothing, not even the code.
    let wrong = link.replace(&key, &"0".repeat(64));
    let (phone, dir) = app("phone");
    assert!(phone.join(&wrong).await.unwrap_err().to_string().contains("key is different"));
    phone.join(&link).await.unwrap();
    assert_eq!(phone.servers()[0].config.username, "eren");
    assert!(phone.join(&link).await.unwrap_err().to_string().contains("used already"));
    assert!(phone.join("https://example.com/").await.is_err());

    // A new device shows a code, and the phone lets it in.
    let (tv, _t) = app("living room");
    let w = tv.ask_approval(&format!("127.0.0.1:{}", h.port)).await.unwrap();
    assert!(w.ask().await.unwrap().is_none());
    assert!(phone.approve(&w.link.replace(&key, &"0".repeat(64))).await.unwrap_err().to_string().contains("pretends"));
    assert_eq!(phone.check_request(&w.link).unwrap().1.device, "living room");
    phone.approve(&w.link).await.unwrap();
    tv.wait_for_approval(&w).await.unwrap();
    assert!(w.ask().await.unwrap().is_none(), "one approval let two devices in");

    // Removing it on the phone signs it out.
    let list = phone.servers()[0].request("GET".parse().unwrap(), "/me/devices", None).await.unwrap().json::<serde_json::Value>().await.unwrap();
    let id = list.as_array().unwrap().iter().find(|d| d["name"] == "living room").unwrap()["id"].as_str().unwrap().to_owned();
    phone.servers()[0].request("DELETE".parse().unwrap(), &format!("/me/devices/{id}"), None).await.unwrap();
    until("the sign-out", async || tv.servers()[0].problem.read().unwrap().contains("sign in")).await;

    open(&mut h);
    moved(&phone, h.port).await;
    // It is still known after the app was closed.
    let again = Sonora::open(&dir, "phone", "phone").unwrap();
    assert!(again.servers()[0].address().ends_with(&format!(":{}", h.port)));
}

#[tokio::test(flavor = "multi_thread")]
async fn likes_and_playlists_show_on_other_devices_at_once() {
    let h = host("live", &[("a.flac", "Band/Album/01 First.flac")]).await;
    let ((phone, d1), (desktop, d2)) = (app("phone"), app("desktop"));
    sign_in(&phone, &h.base, "eren", "correct horse").await.unwrap();
    sign_in(&desktop, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&phone, &h).await;
    until("both devices", async || phone.devices().len() == 2 && [&phone, &desktop].iter().all(|a| a.songs(&Filter::default()).len() == 1)).await;
    // The scan announces the song again once it is measured, and that would hide a missing message.
    until("quiet", async || desktop.songs(&Filter::default())[0].track().album_gain.is_some()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let key = phone.songs(&Filter::default())[0].key.clone();
    phone.set_liked(&key, true).await.unwrap();
    until("the like", async || desktop.liked().contains(&key)).await;
    phone.set_liked(&key, false).await.unwrap();
    until("the like to go", async || desktop.liked().is_empty()).await;
    phone.create_playlist("Mine", std::slice::from_ref(&key)).await.unwrap();
    until("the playlist", async || desktop.playlists().first().is_some_and(|p| p.songs.len() == 1)).await;
    let p = phone.playlists().remove(0);
    phone.save_playlist(&p.server, &p.id, Some("Ours".into()), None, None).await.unwrap();
    until("the new name", async || desktop.playlists()[0].name == "Ours").await;
    phone.delete_playlist(&p.server, &p.id).await.unwrap();
    until("the playlist to go", async || desktop.playlists().is_empty()).await;
    for d in [d1, d2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn small_copies_save_mobile_data() {
    let h = host("small", &[("a.flac", "A/B/01 One.flac")]).await;
    let (app, _dir) = app("phone");
    sign_in(&app, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&app, &h).await;
    until("the song", async || !app.songs(&Filter::default()).is_empty()).await;
    let song = app.songs(&Filter::default())[0].clone();
    let get = async |path: &str| app.servers()[0].request("GET".parse().unwrap(), &format!("/tracks/{}/{path}", song.track().id), None).await;
    let shape = get("small?kbps=96").await.unwrap().json::<serde_json::Value>().await.unwrap();
    let (size, page) = (shape["size"].as_u64().unwrap(), shape["page"].as_u64().unwrap() as usize);
    let small = get("stream?kbps=96").await.unwrap().bytes().await.unwrap();
    assert!(small.starts_with(b"OggS") && small.len() as u64 == size && size * 2 < song.track().size as u64, "{size} of {}", song.track().size);
    assert!(get("small?kbps=97").await.is_err());
    // Any part can be asked for on its own.
    let head = shape["head"].as_str().unwrap().len() / 2;
    for (range, want) in [("bytes=0-3", 0..4), ("bytes=10-", 10..small.len()), (&*format!("bytes={}-", head + 1), head + 1..small.len()), (&*format!("bytes={}-{}", head + page - 5, head + page + 5), head + page - 5..head + page + 6), ("bytes=-7", small.len() - 7..small.len())] {
        let s = &app.servers()[0];
        let r = s.http.get(format!("{}/api/v1/tracks/{}/stream?kbps=96", s.base(), song.track().id)).bearer_auth(&s.config.token).header("range", range).send().await.unwrap();
        assert_eq!(r.status(), 206);
        assert!(r.bytes().await.unwrap() == small[want], "{range}");
    }

    // Only a connection that counts data gets the small copy.
    app.set_quality(sonora_core::Quality { home: 0, mobile: 96 }).unwrap();
    let playing = async |want: u32| {
        app.play(std::slice::from_ref(&song.key), 0, None);
        until("the right copy", async || app.plays_small(&song.key) == want).await;
    };
    app.set_metered(true);
    playing(96).await;
    app.set_metered(false);
    playing(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn played_songs_play_again_without_the_server() {
    let mut h = host("again", &[("a.flac", "A/B/01 One.flac"), ("b.flac", "A/B/02 Two.flac")]).await;
    let (app, dir) = app("phone");
    sign_in(&app, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&app, &h).await;
    until("the songs", async || app.songs(&Filter::default()).len() == 2).await;
    let songs = app.songs(&Filter::default());
    app.set_song_cache(100).unwrap();
    app.set_quality(sonora_core::Quality { home: 0, mobile: 96 }).unwrap();
    app.set_metered(true);
    let a = app.clone();
    let play = async |i: usize| {
        let (a, s) = (a.clone(), songs[i].clone());
        tokio::task::spawn_blocking(move || {
            let mut d = a.open_song(&s, Default::default())?;
            let mut n = 0;
            while let Some(b) = d.next()? {
                n += b.len() / d.channels;
            }
            anyhow::Ok((d.rate, n, a.plays_small(&s.key)))
        })
        .await
        .unwrap()
    };
    let small = play(0).await.unwrap();
    assert_eq!(small, (48_000, 48_000, 96));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(app.song_cache_used() > 0 && !app.is_downloaded(&songs[0]));
    let _ = (h.proc.kill(), h.proc.wait());
    assert_eq!(play(0).await.unwrap(), small);
    assert!(play(1).await.is_err());
    // Someone who wants the original does not get the small copy.
    app.set_metered(false);
    assert!(play(0).await.is_err());

    app.remove_server(&app.servers()[0].config.id).await.unwrap();
    assert_eq!(app.song_cache_used(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_playlists_open_only_as_far_as_the_owner_says() {
    let h = host("share", &[("a.flac", "Band/Album/01 First.flac"), ("b.flac", "Band/Album/02 Second.flac")]).await;
    let ((owner, d1), (friend, d2)) = (app("owner"), app("friend"));
    sign_in(&owner, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&owner, &h).await;
    let body = json!({"name": "sam", "password": "correct horse", "allLibraries": true});
    owner.servers()[0].request("POST".parse().unwrap(), "/admin/users", Some(body)).await.unwrap();
    sign_in(&friend, &h.base, "sam", "correct horse").await.unwrap();
    until("the library", async || friend.songs(&Filter::default()).len() == 2 && owner.songs(&Filter::default()).len() == 2).await;
    let keys: Vec<_> = owner.songs(&Filter::default()).iter().map(|s| s.key.clone()).collect();

    owner.create_playlist("Party", &keys[..1]).await.unwrap();
    let (server, id) = { let p = &owner.playlists()[0]; (p.server.clone(), p.id.clone()) };
    owner.save_playlist(&server, &id, None, None, Some(1)).await.unwrap();
    until("the shared playlist", async || friend.playlists().len() == 1).await;
    assert!(friend.save_playlist(&server, &id, None, Some(keys.clone()), None).await.is_err());

    owner.save_playlist(&server, &id, None, None, Some(2)).await.unwrap();
    until("permission", async || friend.playlists()[0].sharing == 2).await;
    friend.save_playlist(&server, &id, None, Some(keys.clone()), None).await.unwrap();
    until("the friend's song", async || owner.playlists()[0].songs.len() == 2).await;
    assert!(friend.save_playlist(&server, &id, Some("Mine now".into()), None, None).await.is_err());
    assert!(friend.save_playlist(&server, &id, None, None, Some(0)).await.is_err());

    owner.save_playlist(&server, &id, None, None, Some(0)).await.unwrap();
    until("privacy", async || friend.playlists().is_empty()).await;
    drop((owner, friend));
    let _ = (std::fs::remove_dir_all(d1), std::fs::remove_dir_all(d2));
}

#[tokio::test(flavor = "multi_thread")]
async fn guessing_passwords_does_not_keep_others_out() {
    let h = host("guess", &[]).await;
    let (admin, _a) = app("desktop");
    sign_in(&admin, &h.base, "eren", "correct horse").await.unwrap();
    // Every address that starts with 127 is this computer, so these are two different devices to the server.
    let login = async |from: &str, name: &str, password: &str| {
        let http = reqwest::Client::builder().local_address(from.parse::<std::net::IpAddr>().unwrap()).build().unwrap();
        let r = http.post(format!("{}/api/v1/login", h.base)).json(&json!({"username": name, "password": password})).send().await.unwrap();
        r.status().as_u16()
    };
    assert_eq!(login("127.0.0.2", "eren", &"x".repeat(20 << 10)).await, 413);
    let guesses = futures_util::future::join_all((0..15).map(|_| login("127.0.0.2", "eren", "wrong horse"))).await;
    assert_eq!((guesses.iter().filter(|s| **s == 401).count(), guesses.iter().filter(|s| **s == 429).count()), (10, 5));
    assert_eq!(login("127.0.0.2", "Eren", "correct horse").await, 429);
    for i in 0..20 {
        assert_eq!(login("127.0.0.2", &format!("name {i}"), "wrong horse").await, 401);
    }
    assert_eq!(login("127.0.0.2", "one more", "wrong horse").await, 429);
    assert_eq!(login("127.0.0.3", "eren", "correct horse").await, 200);

    // A signed-in device cannot guess the password without end either.
    let change = async |old: &str| admin.servers()[0].request("PUT".parse().unwrap(), "/me/password", Some(json!({"old": old, "new": "better horse"}))).await;
    for _ in 0..10 {
        assert!(change("wrong horse").await.unwrap_err().to_string().contains("not right"));
    }
    assert!(change("correct horse").await.unwrap_err().to_string().contains("Too many"));
}

/// A long silent song, because the ones in tests/audio end too soon for this.
fn silence(path: &Path, seconds: u32) {
    let (rate, bytes) = (8000u32, 8000 * 2 * seconds);
    let mut f = b"RIFF".to_vec();
    f.extend((36 + bytes).to_le_bytes());
    f.extend(b"WAVEfmt ");
    f.extend([16u32.to_le_bytes(), 0x0001_0001u32.to_le_bytes(), rate.to_le_bytes(), (rate * 2).to_le_bytes(), 0x0010_0002u32.to_le_bytes()].concat());
    f.extend(b"data");
    f.extend(bytes.to_le_bytes());
    f.resize(44 + bytes as usize, 0);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, f).unwrap();
}

/// Three people on one server, where one of them may not see every library.
#[tokio::test(flavor = "multi_thread")]
async fn people_listen_together() {
    let h = host("together", &[]).await;
    silence(&h.music.join("Band/Album/01 First.wav"), 60);
    silence(&h.music.join("Band/Album/02 Second.wav"), 50);
    let secret = h.dir.join("secret");
    silence(&secret.join("Band/Hidden/01 Secret.wav"), 40);
    let ((eren, d1), (sam, d2), (kim, d3)) = (app("desktop"), app("phone"), app("tablet"));
    sign_in(&eren, &h.base, "eren", "correct horse").await.unwrap();
    add_library(&eren, &h).await;
    let admin = async |method: &str, path: &str, body| eren.servers()[0].request(method.parse().unwrap(), path, body).await.unwrap();
    admin("POST", "/admin/libraries", Some(json!({"name": "Secret", "kind": "music", "path": secret}))).await;
    let libs: serde_json::Value = admin("GET", "/admin/libraries", None).await.json().await.unwrap();
    let open = libs.as_array().unwrap().iter().find(|l| l["name"] == "Music").unwrap()["id"].clone();
    admin("POST", "/admin/users", Some(json!({"name": "sam", "password": "correct horse", "allLibraries": false, "libraries": [open]}))).await;
    admin("POST", "/admin/users", Some(json!({"name": "kim", "password": "correct horse", "allLibraries": true}))).await;
    sign_in(&sam, &h.base, "sam", "correct horse").await.unwrap();
    sign_in(&kim, &h.base, "kim", "correct horse").await.unwrap();
    let key = |a: &Sonora, title: &str| a.songs(&Filter::default()).iter().find(|s| s.track().title == title).map(|s| s.key.clone());
    until("the songs", async || key(&eren, "Secret").is_some() && key(&kim, "Secret").is_some() && key(&sam, "Second").is_some()).await;
    assert!(key(&sam, "Secret").is_none());
    for a in [&eren, &sam, &kim] {
        a.player().set_volume(0.0);
    }
    let server = eren.servers()[0].config.id.clone();
    let title = |a: &Sonora| a.player().state().borrow().current.as_ref().map(|i| i.song.track().title.clone());
    let playing = |a: &Sonora| a.player().state().borrow().playing;
    let position = |a: &Sonora| a.player().state().borrow().position_ms;
    let note = async |a: &Sonora, part: &str| until(part, async || a.take_notes().iter().any(|n| n.contains(part))).await;

    // Nothing works until an administrator turns it on.
    assert!(eren.together_servers().is_empty() && eren.start_together(&server).is_err());
    admin("PUT", "/admin/settings", Some(json!({"together": true}))).await;
    until("the switch", async || [&eren, &sam, &kim].iter().all(|a| a.together_servers().len() == 1)).await;

    // Sam's own music, which has to come back afterwards.
    let own = [key(&sam, "Second").unwrap(), key(&sam, "First").unwrap()];
    sam.play(&own, 1, Some(7000));
    until("sam's music", async || title(&sam).as_deref() == Some("First") && position(&sam) > 7000).await;

    let songs: Vec<_> = ["First", "Second", "Secret"].iter().map(|t| key(&eren, t).unwrap()).collect();
    eren.start(&songs, 0, Some(20_000));
    eren.start_together(&server).unwrap();
    until("the session", async || eren.together().is_some()).await;
    eren.invite_person("nobody").unwrap();
    note(&eren, "cannot be invited").await;
    eren.invite_person("SAM").unwrap();
    until("the invitation", async || sam.invitations().len() == 1).await;
    assert_eq!(sam.invitations()[0].from, "eren");
    assert_eq!(eren.together().unwrap().people.iter().map(|p| (p.name.as_str(), p.joined)).collect::<Vec<_>>(), [("sam", false)]);
    // Nothing happens before an answer, and others learn nothing.
    assert!(sam.together().is_none() && position(&sam) < 20_000);
    assert!(kim.invitations().is_empty() && kim.together().is_none());

    sam.accept(&sam.invitations()[0]).unwrap();
    let together = async |a: &Sonora, what: &str| {
        let mut steady = 0;
        until(what, async || {
            let ok = title(a) == title(&eren) && playing(a) == playing(&eren) && (position(a) - position(&eren)).abs() < 1000;
            steady = if ok { steady + 1 } else { 0 };
            steady > 30
        }).await;
    };
    together(&sam, "sam to hear the same").await;
    assert!(sam.invitations().is_empty() && eren.together().unwrap().people[0].joined && !sam.together().unwrap().hosting);

    // Every change of the host arrives.
    eren.press(json!({"action": "seek", "positionMs": 5000}));
    together(&sam, "the jump").await;
    assert!(position(&sam) < 15_000);
    eren.press(json!({"action": "pause"}));
    together(&sam, "the pause").await;
    eren.press(json!({"action": "next"}));
    eren.press(json!({"action": "resume"}));
    until("the next song", async || title(&eren).as_deref() == Some("Second")).await;
    together(&sam, "the next song at sam's").await;

    // A guest decides nothing but the own sound.
    sam.press(json!({"action": "next"}));
    note(&sam, "eren chooses the music").await;
    sam.start(&own, 0, None);
    note(&sam, "eren chooses the music").await;
    assert!(sam.start_together(&server).is_err() && sam.invite_person("kim").is_ok());
    note(&sam, "Only the host").await;
    sam.press(json!({"action": "volume", "volume": 0.1}));
    sam.press(json!({"action": "pause"}));
    until("sam's silence", async || !playing(&sam) && sam.together().unwrap().held).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(playing(&eren) && !playing(&sam) && eren.player().state().borrow().volume == 0.0);
    sam.press(json!({"action": "resume"}));
    together(&sam, "sam again").await;

    // Messages past the app reach nobody else either. Only the host's connection counts.
    sam.servers()[0].request("PUT".parse().unwrap(), "/admin/settings", Some(json!({"together": false}))).await.unwrap_err();

    // Kim does not want to be invited, and then does.
    kim.welcome_invitations(&server, false).await.unwrap();
    eren.invite_person("kim").unwrap();
    note(&eren, "cannot be invited").await;
    kim.welcome_invitations(&server, true).await.unwrap();
    eren.invite_person("kim").unwrap();
    until("kim's invitation", async || kim.invitations().len() == 1).await;
    kim.decline(&kim.invitations()[0]).unwrap();
    note(&eren, "kim declined").await;
    assert!(kim.invitations().is_empty() && eren.together().unwrap().people.len() == 1);

    // Sam has no access to this one, learns nothing about it, and hears the next.
    eren.press(json!({"action": "next"}));
    until("the hidden song", async || sam.together().unwrap().waiting.contains("do not have access") && title(&sam).is_none()).await;
    assert!(!sam.together().unwrap().waiting.contains("Secret"));
    eren.press(json!({"action": "previous"}));
    eren.press(json!({"action": "previous"}));
    together(&sam, "a song for both").await;

    // Leaving brings back what sam had, paused.
    sam.stop_together();
    until("sam's own queue", async || sam.player().queue().iter().map(|i| i.song.key.clone()).collect::<Vec<_>>() == own && title(&sam).as_deref() == Some("First") && !playing(&sam)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!playing(&sam) && (7000..20_000).contains(&position(&sam)) && playing(&eren), "{:?} {:?}", sam.player().state().borrow().clone(), eren.player().state().borrow().clone());
    until("eren to see it", async || eren.together().unwrap().people.is_empty()).await;

    // A short drop ends nothing. A host who stays away does.
    eren.invite_person("sam").unwrap();
    until("another invitation", async || sam.invitations().len() == 1).await;
    // It is for sam only.
    kim.accept(&sam.invitations()[0]).unwrap();
    note(&kim, "").await;
    assert!(kim.together().is_none() && kim.player().queue().is_empty());
    sam.accept(&sam.invitations()[0]).unwrap();
    together(&sam, "sam once more").await;

    // An administrator turns it off, and that ends every session at once.
    eren.servers()[0].request("PUT".parse().unwrap(), "/admin/settings", Some(json!({"together": false}))).await.unwrap();
    until("the end for both", async || sam.together().is_none() && eren.together().is_none() && sam.together_servers().is_empty()).await;
    assert!(playing(&eren) && !playing(&sam));
    eren.servers()[0].request("PUT".parse().unwrap(), "/admin/settings", Some(json!({"together": true}))).await.unwrap();
    until("the switch again", async || [&eren, &sam].iter().all(|a| a.together_servers().len() == 1)).await;
    eren.start_together(&server).unwrap();
    until("a new session", async || eren.together().is_some()).await;
    eren.invite_person("sam").unwrap();
    until("the last invitation", async || sam.invitations().len() == 1).await;
    sam.accept(&sam.invitations()[0]).unwrap();
    together(&sam, "sam in the new session").await;
    drop(eren);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(sam.together().is_some());
    note(&sam, "eren lost the connection").await;
    until("sam's own queue again", async || sam.together().is_none() && !playing(&sam) && sam.player().queue().len() == 2).await;
    for d in [d1, d2, d3] {
        let _ = std::fs::remove_dir_all(d);
    }
}
