//! Plays a few Spotify songs with Spotify's own player, Soloist, turned down until nobody can hear it, and measures
//! whether its sound can be captured cleanly. The sound is only measured in memory and never saved.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};
use wasapi::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::core::Interface;

type Res<T> = Result<T, Box<dyn std::error::Error>>;
/// A power of two, so that turning it back up restores every sample exactly.
const QUIET: f32 = 1.0 / 8192.0;
const ZIP: &str = "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";
const SONGS: [&str; 2] = ["spotify:track:4cOdK2wGLETKBW3PvgPWqT", "spotify:track:3n3Ppam7vgaVa1iaRUc9Lp"];

fn enter(text: &str) {
    println!("{text}");
    let _ = std::io::stdin().read_line(&mut String::new());
}

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Keeps every sound session of the player quiet. Returns how many there are, and how many had to be turned down.
fn hush(pid: u32) -> windows::core::Result<(usize, usize)> {
    let (mut n, mut loud) = (0, 0);
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let Ok(m) = all.Item(i)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let s = m.GetSessionEnumerator()?;
            for j in 0..s.GetCount()? {
                let c: IAudioSessionControl2 = s.GetSession(j)?.cast()?;
                if c.GetProcessId().unwrap_or(0) != pid { continue }
                n += 1;
                let v: ISimpleAudioVolume = c.cast()?;
                if v.GetMasterVolume()? != QUIET {
                    loud += 1;
                    v.SetMasterVolume(QUIET, std::ptr::null())?;
                }
            }
        }
    }
    Ok((n, loud))
}

#[derive(Default)]
struct Heard {
    samples: Vec<f32>,
    gaps: u32,
}

/// Captures the player from now on. `heard` is emptied by whoever measures.
fn capture(pid: u32, rate: usize, heard: Arc<Mutex<Heard>>, stop: Arc<AtomicBool>) -> Res<()> {
    windows_core::init_mta()?;
    let mut c = AudioClient::new_application_loopback_client(pid, true).join()?;
    let f = WaveFormat::new(32, 32, SampleType::Float, rate, 2, None);
    c.initialize_client(&f, Direction::Capture, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    let (h, cap) = (c.set_get_eventhandle()?, c.get_audiocaptureclient()?);
    c.start_stream()?;
    let mut q = std::collections::VecDeque::new();
    while !stop.load(Relaxed) {
        while cap.get_next_packet_size()?.unwrap_or(0) > 0 {
            let i = cap.read_from_device_to_deque(&mut q)?;
            let b: Vec<u8> = q.drain(..).collect();
            let mut s = heard.lock().unwrap();
            s.gaps += i.flags.data_discontinuity as u32;
            s.samples.extend(b.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()) / QUIET));
        }
        let _ = h.wait_for_event(50);
    }
    Ok(())
}

struct Player {
    ws: WebSocket<TcpStream>,
    quality: String,
    status: String,
    duration: i64,
    uri: String,
}

impl Player {
    fn send(&mut self, v: Value) -> Res<()> {
        Ok(self.ws.send(Message::text(v.to_string()))?)
    }
    fn command(&mut self, name: &str) -> Res<()> {
        self.send(json!({"type": "command", "command": name}))
    }
    /// Reads what the player says for a while, or until `f` is happy.
    fn listen(&mut self, for_ms: u64, mut f: impl FnMut(&Value) -> bool) -> Res<bool> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(for_ms) {
            let m = match self.ws.read() {
                Ok(Message::Text(m)) => m,
                Ok(Message::Close(_)) => return Err("the player closed the connection".into()),
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                Err(e) => return Err(e.into()),
            };
            let v: Value = serde_json::from_str(m.as_str())?;
            match v["type"].as_str().unwrap_or("") {
                "error" => println!("  Player says: {}", v["message"]),
                "playback_state" => {
                    self.quality = v["audio_quality"].to_string();
                    self.status = v["status"].as_str().unwrap_or("").into();
                    self.item(&v["item"]);
                }
                "track_changed" => self.item(&v["item"]),
                "playback_changed" => self.status = v["status"].as_str().unwrap_or("").into(),
                _ => {}
            }
            if f(&v) { return Ok(true) }
        }
        Ok(false)
    }
    fn item(&mut self, i: &Value) {
        self.uri = i["uri"].as_str().unwrap_or("").into();
        self.duration = i["decorations"]["playback"]["duration_ms"].as_i64().unwrap_or(0);
    }
}

/// Distance of the quiet samples to whole steps of a `bits`-bit file. About 0.25 is chance, near 0 is untouched sound.
fn steps(x: &[f32], bits: i32) -> f64 {
    let k = 2f64.powi(bits - 1);
    let d: Vec<f64> = x.iter().map(|v| *v as f64).filter(|v| *v != 0. && v.abs() < 0.02).map(|v| ((v * k) - (v * k).round()).abs()).collect();
    if d.is_empty() { f64::NAN } else { d.iter().sum::<f64>() / d.len() as f64 }
}

fn describe(what: &str, h: &Heard, rate: usize) {
    let x = &h.samples;
    let first = x.iter().position(|v| *v != 0.).unwrap_or(x.len());
    let last = x.iter().rposition(|v| *v != 0.).unwrap_or(0);
    let (mut run, mut longest) = (0usize, 0usize);
    for v in x.get(first..=last).unwrap_or(&[]) {
        run = if *v == 0. { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let peak = x.iter().fold(0f32, |a, b| a.max(b.abs()));
    println!("  {what}: {:.1} s, peak {peak:.4}, gaps flagged {}, longest silence inside {:.0} ms", x.len() as f64 / 2. / rate as f64, h.gaps, longest as f64 * 500. / rate as f64);
    println!("    distance to whole steps (near 0 means exact, 0.25 means changed): 16-bit {:.4}, 24-bit {:.4}", steps(x, 16), steps(x, 24));
}

/// How long until sound arrives, in ms.
fn wait_sound(heard: &Mutex<Heard>, p: &mut Player, t: Instant) -> Res<Option<u128>> {
    while t.elapsed() < Duration::from_secs(20) {
        if heard.lock().unwrap().samples.iter().any(|v| *v != 0.) { return Ok(Some(t.elapsed().as_millis())) }
        p.listen(10, |_| false)?;
    }
    Ok(None)
}

fn run() -> Res<()> {
    let dir = std::env::current_exe()?.parent().unwrap().join("soloist");
    let (data, cache) = (dir.join("data"), dir.join("cache"));
    std::fs::create_dir_all(&data)?;
    std::fs::create_dir_all(&cache)?;
    let exe = dir.join("soloist.exe");
    let find = |d: &Path| std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path().join("soloist.exe")).find(|p| p.exists());
    if !exe.exists() && find(&dir).is_none() {
        enter("STEP 1. This downloads Soloist from Spotify. Spotify's terms apply: https://www.spotify.com/legal/end-user-agreement/\nPress Enter to download it, or close this window to stop.");
        let zip = dir.join("soloist.zip");
        if !Command::new("curl.exe").args(["-fL", "--proto", "=https", "-o"]).arg(&zip).arg(ZIP).status()?.success() { return Err("The download failed.".into()) }
        if !Command::new("tar.exe").arg("-xf").arg(&zip).arg("-C").arg(&dir).status()?.success() { return Err("The download could not be unpacked.".into()) }
        let _ = std::fs::remove_file(zip);
    }
    let exe = if exe.exists() { exe } else { find(&dir).ok_or("soloist.exe was not in the download.")? };
    Command::new(&exe).arg("--version").status()?;
    let ready = dir.join("key-saved");
    if !ready.exists() {
        enter("\nSTEP 2. Your own Soloist key.\n  Press Enter to open Spotify's page for it: https://developer.spotify.com/dashboard/soloist\n  Sign in there, accept the terms if you agree, and generate a key. Keep it to yourself.");
        let _ = Command::new("explorer.exe").arg("https://developer.spotify.com/dashboard/soloist").status();
        println!("  Then paste it here and press Enter. Soloist itself asks for it and hides it. This test does not see it.\n");
        if !Command::new(&exe).arg("setup-api-key").arg("--data-dir").arg(&data).status()?.success() { return Err("Soloist did not accept the key.".into()) }
        std::fs::write(&ready, "")?;
    }

    windows_core::init_mta()?;
    let list = DeviceEnumerator::new()?;
    let name = |d: &Device| d.get_friendlyname().unwrap_or_default();
    let mix = |d: &Device| d.get_iaudioclient().and_then(|c| c.get_mixformat()).map(|f| f.get_samplespersec() as usize).unwrap_or(0);
    let default = list.get_default_device(Direction::Render)?;
    let rate = mix(&default);
    println!("\nOutput: {} at {rate} Hz", name(&default));
    for d in list.get_device_collection(Direction::Render)?.into_iter().flatten() { println!("  also there: {} at {} Hz", name(&d), mix(&d)); }

    for f in ["ws.port", "ws.addr"] { let _ = std::fs::remove_file(data.join(f)); }
    let mut child = Command::new(&exe)
        .args(["--device-name", "Sonora server test", "--ws", "127.0.0.1:0", "--volume-passthrough", "--volume-normalization", "off", "--verbose", "--data-dir"])
        .arg(&data).arg("--cache-dir").arg(&cache)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Only lines about the format are kept, because the rest can hold private details.
    let notes = Arc::new(Mutex::new(Vec::<String>::new()));
    let outs: [Box<dyn std::io::Read + Send>; 2] = [Box::new(child.stdout.take().unwrap()), Box::new(child.stderr.take().unwrap())];
    for o in outs {
        let notes = notes.clone();
        std::thread::spawn(move || for l in BufReader::new(o).lines().map_while(Result::ok) {
            let s = l.to_lowercase();
            if ["codec", "bitrate", "sample rate", "wasapi", "underrun", "expires in", "play failed", "player error"].iter().any(|w| s.contains(w)) { notes.lock().unwrap().push(l.chars().take(160).collect()); }
        });
    }
    let pid = child.id();
    let mut child = Kill(child);
    let (stop, turned, most) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    {
        let (stop, turned, most) = (stop.clone(), turned.clone(), most.clone());
        std::thread::spawn(move || {
            let _ = windows_core::init_mta();
            while !stop.load(Relaxed) {
                if let Ok((n, loud)) = hush(pid) { most.fetch_max(n as u32, Relaxed); turned.fetch_add(loud as u32, Relaxed); }
                std::thread::sleep(Duration::from_millis(15));
            }
        });
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    {
        let (heard, stop) = (heard.clone(), stop.clone());
        std::thread::spawn(move || if let Err(e) = capture(pid, rate, heard, stop) { println!("  Capturing failed: {e}") });
    }

    let t = Instant::now();
    let port = loop {
        if let Some(p) = std::fs::read_to_string(data.join("ws.port")).ok().and_then(|s| s.trim().parse::<u16>().ok()) { break p }
        if let Some(s) = child.0.try_wait()? {
            println!("  {}", notes.lock().unwrap().join("\n  "));
            return Err(format!("Soloist stopped by itself ({s}). If the key was wrong, delete the file key-saved in the soloist folder and start again.").into());
        }
        if t.elapsed() > Duration::from_secs(30) { return Err("Soloist did not open its control port.".into()) }
        std::thread::sleep(Duration::from_millis(100));
    };
    let tcp = TcpStream::connect(("127.0.0.1", port))?;
    let (ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/"), tcp).map_err(|e| e.to_string())?;
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(5)))?;
    let mut p = Player { ws, quality: String::new(), status: String::new(), duration: 0, uri: String::new() };
    let mut told = false;
    let t = Instant::now();
    loop {
        p.command("get_auth_state")?;
        if p.listen(2000, |v| v["type"] == "auth_state" && v["logged_in"] == true)? { break }
        if !told && t.elapsed() > Duration::from_secs(5) {
            println!("\nSTEP 3. Open Spotify, open its list of devices and choose \"Sonora server test\". Waiting (10 minutes at most)...");
            told = true;
        }
        if t.elapsed() > Duration::from_secs(600) { return Err("Nobody chose the device in time.".into()) }
    }
    println!("\nSigned in. You should hear nothing from now on. This takes about a minute.\n");
    p.command("activate")?;
    p.listen(1500, |_| false)?;
    p.command("pause")?;
    p.listen(1500, |_| false)?;

    let fresh = || std::mem::take(&mut *heard.lock().unwrap());
    fresh();
    let t = Instant::now();
    p.send(json!({"type": "command", "command": "play", "uri": SONGS[0]}))?;
    let mut first = wait_sound(&heard, &mut p, t)?;
    if first.is_none() {
        enter("No sound yet. Start any song on \"Sonora server test\" from your Spotify app, then press Enter.");
        p.listen(1000, |_| false)?;
        p.command("pause")?;
        p.listen(1500, |_| false)?;
        fresh();
        let t = Instant::now();
        p.send(json!({"type": "command", "command": "play", "uri": SONGS[0]}))?;
        first = wait_sound(&heard, &mut p, t)?;
    }
    let Some(first) = first else {
        println!("  {}", notes.lock().unwrap().join("\n  "));
        return Err(format!("No sound arrived. Status: {}, sessions: {}", p.status, most.load(Relaxed)).into());
    };
    println!("  First sound {first} ms after asking for the song");
    p.listen(15_000, |_| false)?;
    describe("15 seconds of music", &fresh(), rate);
    println!("    quality: {}, playing the right song: {}", p.quality, p.uri == SONGS[0]);

    p.command("pause")?;
    p.listen(1500, |_| false)?;
    fresh();
    let t = Instant::now();
    p.send(json!({"type": "command", "command": "seek", "position_ms": 60_000}))?;
    p.command("play")?;
    println!("  Jump to 1:00 and play: sound after {:?} ms", wait_sound(&heard, &mut p, t)?);

    p.send(json!({"type": "command", "command": "add_to_queue", "uri": SONGS[1]}))?;
    p.listen(1000, |_| false)?;
    if p.duration > 20_000 {
        let to = p.duration - 8000;
        p.send(json!({"type": "command", "command": "seek", "position_ms": to}))?;
        p.listen(3000, |_| false)?;
        fresh();
        p.listen(14_000, |_| false)?;
        describe("Change to the next song", &fresh(), rate);
        println!("    next song is the queued one: {}, quality: {}", p.uri == SONGS[1], p.quality);
    }
    let _ = p.command("pause");
    let _ = p.listen(500, |_| false);
    stop.store(true, Relaxed);
    println!("  Sound sessions: {}, turned down {} times", most.load(Relaxed), turned.load(Relaxed));
    println!("  Soloist's notes on the format:");
    let mut n = notes.lock().unwrap().clone();
    n.dedup();
    n.iter().take(25).for_each(|l| println!("    {l}"));
    Ok(())
}

fn main() {
    println!("Sonora: Soloist test\n");
    match run() {
        Ok(()) => println!("\nDONE. Send Claude everything from \"Output\" on."),
        Err(e) => println!("\nThe test could not finish: {e}"),
    }
    let _ = std::io::stdout().flush();
    enter("\nPress Enter to close.");
}
