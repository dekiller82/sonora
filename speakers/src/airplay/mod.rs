//! Sends audio to AirPlay speakers, both the first version and AirPlay 2.
//!
//! The speaker gets one unbroken stream at 44.1 kHz and 16 bits, two seconds ahead of the sound. Songs
//! follow each other inside it, so playback is always gapless.
//!
//! The protocol is not published. This follows what pyatv, OwnTone and shairport-sync have found out.

mod crypto;
mod rtsp;

use crate::discover::airplay_speaker;
use crate::media::Media;
use crate::render::{Pcm, Quantizer};
use crate::{Cmd, Cmds, Event, Need, Out, Speaker, Status};
use anyhow::{Context, Result, anyhow, bail};
use crypto::{Channel, Cipher, derive, read_tlv, tlv};
use plist::{Dictionary, Value};
use rtsp::{Rtsp, take_message};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

const RATE: u32 = 44_100;
/// Frames in one packet.
const PACKET: usize = 352;
/// How far the stream runs ahead of the sound.
const LATENCY: u64 = 2 * RATE as u64;
/// Silence before a start, because shairport-sync mutes the first nine packets it gets.
const LEAD: u64 = 10 * PACKET as u64;
/// Packets kept for when the speaker missed one.
const KEPT: usize = 1024;

/// How to reach a speaker, from its announcement.
#[derive(Clone, Debug)]
pub struct Target {
    pub id: String,
    pub addr: SocketAddr,
    name: String,
    model: String,
    v2: bool,
    need: Option<Need>,
    /// Kinds of information it shows: 0 text, 1 pictures, 2 progress.
    shows: String,
    auth_setup: bool,
}

impl Target {
    pub fn from_txt(raop: bool, label: &str, txt: &HashMap<String, String>, addr: SocketAddr) -> Option<Self> {
        let get = |k: &str| txt.get(k).map_or("", |s| s.as_str());
        let (mac, name) = if raop { label.split_once('@')? } else { (get("deviceid"), label) };
        let mac = mac.replace(':', "").to_ascii_uppercase();
        let model = if raop { get("am") } else { get("model") };
        // Macs only take audio from the same Apple account.
        if mac.is_empty() || model.starts_with("Mac") {
            return None;
        }
        let hex = |s: &str| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).unwrap_or(0);
        let features = get(if raop { "ft" } else { "features" });
        let (low, high) = features.split_once(',').unwrap_or((features, ""));
        let features = hex(low) | hex(high) << 32;
        let v2 = features & (1 << 38 | 1 << 48) != 0;
        if !raop && !v2 {
            return None; // screens and pictures only, or announced as a first version speaker too
        }
        let flags = hex(if raop { get("sf") } else { get("flags") });
        let need = if flags & 0x208 != 0 || get("act") == "2" || get("acl") == "1" {
            Some(Need::OpenAccess)
        } else if get("pw").eq_ignore_ascii_case("true") || get("pw") == "1" || flags & 0x80 != 0 {
            Some(Need::Password)
        } else {
            None
        };
        Some(Self {
            id: format!("airplay:{mac}"),
            addr,
            name: name.into(),
            model: model.into(),
            v2,
            need,
            shows: if raop { get("md").into() } else { "0,1,2".into() },
            auth_setup: raop && model.starts_with("AirPort") && get("et").split(',').any(|e| e == "4"),
        })
    }

    pub fn speaker(&self) -> Speaker {
        airplay_speaker(self, self.name.clone(), self.model.clone(), self.need)
    }
}

fn number(d: &Dictionary, key: &str) -> Option<u16> {
    d.get(key)?.as_unsigned_integer()?.try_into().ok()
}

fn to_plist(d: Dictionary) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    Value::Dictionary(d).to_writer_binary(&mut b)?;
    Ok(b)
}

fn from_plist(b: &[u8]) -> Result<Dictionary> {
    Value::from_reader(std::io::Cursor::new(b))?.into_dictionary().context("unexpected answer")
}

const PLIST: (&str, &str) = ("Content-Type", "application/x-apple-binary-plist");

struct Setup {
    rtsp: Rtsp,
    data: SocketAddr,
    control: SocketAddr,
    cipher: Option<Cipher>,
    volume: Option<f32>,
    /// AirPlay 2 speakers hang up when this connection closes.
    events: Option<JoinHandle<()>>,
}

pub async fn connect(speaker: Speaker, target: Target, password: Option<&str>, cmds: Cmds, out: Out) -> Result<()> {
    if target.need == Some(Need::Password) && password.is_none() {
        bail!("{} asks for a password.", speaker.name);
    }
    let any: SocketAddr = if target.addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let control = Arc::new(UdpSocket::bind(any).await?);
    let timing = UdpSocket::bind(any).await?;
    let ports = (control.local_addr()?.port(), timing.local_addr()?.port());
    // Speakers may ask for the time before they answer the setup.
    let timing = Task(tokio::spawn(answer_timing(timing)));
    let stream_id: u32 = rand::random();
    let setup = if target.v2 { setup_v2(&target, password, stream_id, ports).await } else { setup_v1(&target, password, stream_id, ports).await };
    let s = setup.map_err(|e| {
        tracing::info!("{}: {e:#}", speaker.name);
        match target.need {
            Some(Need::Password) => anyhow!("{} did not accept the password.", speaker.name),
            Some(Need::OpenAccess) => anyhow!("{} only accepts paired devices. Allow everyone on the same network in its AirPlay settings.", speaker.name),
            None => anyhow!("{} did not accept the connection.", speaker.name),
        }
    })?;
    let data = UdpSocket::bind(any).await?;
    data.connect(s.data).await?;
    let (ctl, requests) = mpsc::unbounded_channel();
    let feedback = Duration::from_secs(if target.v2 { 2 } else { 20 });
    let rtsp = tokio::spawn(run_rtsp(s.rtsp, requests, feedback));
    // Nobody wants a surprise at full volume, and first version speakers do not tell theirs.
    let volume = s.volume.unwrap_or(0.33);
    let d = Driver {
        speaker, target, out, ctl, control, data,
        control_to: s.control,
        cipher: s.cipher,
        ssrc: stream_id,
        seq: rand::random(),
        base: rand::random(),
        recorded: false,
        kept: VecDeque::with_capacity(KEPT),
        songs: VecDeque::new(),
        next: None,
        playing: false,
        clock: None,
        sent: 0,
        synced: 0,
        marks: VecDeque::new(),
        ending: None,
        _tasks: [Some(timing), s.events.map(Task)],
        rtsp: Some(rtsp),
    };
    d.out.volume(volume);
    d.volume(volume);
    tokio::spawn(d.run(cmds));
    Ok(())
}

struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn setup_v1(t: &Target, password: Option<&str>, id: u32, (control, timing): (u16, u16)) -> Result<Setup> {
    let mut rtsp = Rtsp::open(t.addr, id, password).await?;
    let me = rtsp.local()?.ip();
    if t.auth_setup {
        // An AirPort Express waits for this. The key is never used, because the stream is not encrypted.
        let body = [&[1], rand::random::<[u8; 32]>().as_slice()].concat();
        rtsp.send("POST", "/auth-setup", &[("Content-Type", "application/octet-stream")], &body).await?.ok("auth-setup")?;
    }
    let family = if me.is_ipv4() { "IP4" } else { "IP6" };
    let sdp = format!(
        "v=0\r\no=iTunes {id} 0 IN {family} {me}\r\ns=iTunes\r\nc=IN {family} {}\r\nt=0 0\r\nm=audio 0 RTP/AVP 96\r\n\
         a=rtpmap:96 AppleLossless\r\na=fmtp:96 {PACKET} 0 16 40 10 14 2 255 0 0 {RATE}\r\n",
        t.addr.ip()
    );
    rtsp.send("ANNOUNCE", "", &[("Content-Type", "application/sdp")], sdp.as_bytes()).await?.ok("ANNOUNCE")?;
    let transport = format!("RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={control};timing_port={timing}");
    let r = rtsp.send("SETUP", "", &[("Transport", &transport)], &[]).await?.ok("SETUP")?;
    let ports = r.header("transport").unwrap_or("").to_owned();
    let port = |k: &str| ports.split(';').find_map(|p| p.trim().strip_prefix(k)?.strip_prefix('=')?.parse::<u16>().ok());
    rtsp.session = r.header("session").map(|s| s.split(';').next().unwrap_or(s).to_owned());
    let ip = t.addr.ip();
    let data = SocketAddr::new(ip, port("server_port").context("no audio port")?);
    let control = SocketAddr::new(ip, port("control_port").context("no control port")?);
    Ok(Setup { rtsp, data, control, cipher: None, volume: None, events: None })
}

async fn pair(rtsp: &mut Rtsp, pin: &str) -> Result<Vec<u8>> {
    let headers = [("X-Apple-HKP", "4"), ("Content-Type", "application/octet-stream")];
    let r = rtsp.send("POST", "/pair-setup", &headers, &tlv(&[(0, &[0]), (6, &[1]), (0x13, &[0x10])])).await?.ok("pairing")?;
    let (Some(salt), Some(key)) = (read_tlv(&r.body, 2), read_tlv(&r.body, 3)) else { bail!("pairing was refused") };
    let pin = pin.to_owned();
    let p = tokio::task::spawn_blocking(move || crypto::prove(&pin, &salt, &key)).await??;
    let r = rtsp.send("POST", "/pair-setup", &headers, &tlv(&[(6, &[3]), (3, &p.public), (4, &p.proof)])).await?.ok("pairing")?;
    if read_tlv(&r.body, 7).is_some() || read_tlv(&r.body, 4).is_none() {
        bail!("the pairing proof was refused");
    }
    Ok(p.secret)
}

async fn setup_v2(t: &Target, password: Option<&str>, id: u32, (control, timing): (u16, u16)) -> Result<Setup> {
    let mut rtsp = Rtsp::open(t.addr, id, None).await?;
    let info = rtsp.send("GET", "/info", &[], &[]).await.ok().and_then(|r| from_plist(&r.body).ok()).unwrap_or_default();
    let volume = info.get("initialVolume").and_then(|v| v.as_real()).map(from_decibels);
    let secret = match pair(&mut rtsp, password.unwrap_or(crypto::PIN)).await {
        Ok(s) => s,
        Err(e) => {
            // One try in a few hundred fails, because of zeros at the front of a number.
            tracing::debug!("pairing again: {e:#}");
            rtsp = Rtsp::open(t.addr, id, None).await?;
            pair(&mut rtsp, password.unwrap_or(crypto::PIN)).await?
        }
    };
    let key = |salt: &str, info: &str| derive(&secret, salt, info);
    rtsp.secure = Some(Channel::new(key("Control-Salt", "Control-Write-Encryption-Key"), key("Control-Salt", "Control-Read-Encryption-Key")));

    let mac = "02:53:4F:4E:4F:52"; // made up, marked as such by its first byte
    let mut d = Dictionary::new();
    for (k, v) in [
        ("deviceID", mac), ("macAddress", mac), ("timingProtocol", "NTP"), ("model", "iPhone14,3"), ("name", "Sonora"),
        ("osName", "iPhone OS"), ("osVersion", "16.5"), ("osBuildVersion", "20F66"), ("sourceVersion", "690.7.1"),
    ] {
        d.insert(k.into(), v.into());
    }
    d.insert("sessionUUID".into(), uuid().into());
    d.insert("timingPort".into(), (timing as u64).into());
    for (k, v) in [("isMultiSelectAirPlay", true), ("groupContainsGroupLeader", false), ("senderSupportsRelay", false), ("statsCollectionEnabled", false)] {
        d.insert(k.into(), v.into());
    }
    let r = rtsp.send("SETUP", "", &[PLIST], &to_plist(d)?).await?.ok("SETUP")?;
    let events = match number(&from_plist(&r.body)?, "eventPort").filter(|p| *p > 0) {
        Some(p) => {
            // The names are from the speaker's point of view, so ours are the other way round.
            let ch = Channel::new(key("Events-Salt", "Events-Read-Encryption-Key"), key("Events-Salt", "Events-Write-Encryption-Key"));
            let tcp = open_events(SocketAddr::new(t.addr.ip(), p)).await?;
            Some(tokio::spawn(async move {
                let _ = answer_events(tcp, ch).await;
            }))
        }
        None => None,
    };

    let shared: [u8; 32] = rand::random();
    let mut s = Dictionary::new();
    for (k, v) in [
        ("audioFormat", 0x40000), // Apple Lossless, 44.1 kHz, 16 bits, stereo
        ("ct", 2), ("controlPort", control as u64), ("latencyMax", LATENCY), ("latencyMin", 11_025),
        ("spf", PACKET as u64), ("sr", RATE as u64), ("type", 0x60), ("streamConnectionID", id as u64),
    ] {
        s.insert(k.into(), v.into());
    }
    s.insert("audioMode".into(), "default".into());
    s.insert("isMedia".into(), true.into());
    s.insert("supportsDynamicStreamID".into(), false.into());
    s.insert("shk".into(), Value::Data(shared.to_vec()));
    let mut d = Dictionary::new();
    d.insert("streams".into(), Value::Array(vec![s.into()]));
    let r = rtsp.send("SETUP", "", &[PLIST], &to_plist(d)?).await?.ok("SETUP")?;
    let answer = from_plist(&r.body)?;
    let stream = answer.get("streams").and_then(|s| s.as_array()?.first()?.as_dictionary()).context("no stream")?;
    let ip = t.addr.ip();
    Ok(Setup {
        data: SocketAddr::new(ip, number(stream, "dataPort").context("no audio port")?),
        control: SocketAddr::new(ip, number(stream, "controlPort").context("no control port")?),
        cipher: Some(Cipher::new(shared)),
        rtsp, volume, events,
    })
}

fn uuid() -> String {
    let h = hex::encode_upper(rand::random::<[u8; 16]>());
    format!("{}-{}-4{}-A{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

async fn open_events(addr: SocketAddr) -> Result<TcpStream> {
    // Some speakers name the port before they listen on it.
    for _ in 0..5 {
        match TcpStream::connect(addr).await {
            Ok(t) => return Ok(t),
            Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
    bail!("no event connection")
}

/// Says yes to everything the speaker reports.
async fn answer_events(mut tcp: TcpStream, mut ch: Channel) -> Result<()> {
    let (mut buf, mut b) = (Vec::new(), [0; 4096]);
    loop {
        let n = tcp.read(&mut b).await?;
        if n == 0 {
            return Ok(());
        }
        ch.open(&b[..n], &mut buf)?;
        while let Some((head, _)) = take_message(&mut buf) {
            let mut r = "RTSP/1.0 200 OK\r\nContent-Length: 0\r\nAudio-Latency: 0\r\n".to_owned();
            if let Some(c) = rtsp::header(&head, "cseq") {
                r += &format!("CSeq: {c}\r\n");
            }
            tcp.write_all(&ch.seal((r + "\r\n").as_bytes())).await?;
        }
    }
}

/// The time in the form of the network time protocol: seconds since 1900 and a fraction. It never jumps.
fn ntp(at: Instant) -> u64 {
    static START: std::sync::OnceLock<(Instant, Duration)> = std::sync::OnceLock::new();
    let (i, wall) = *START.get_or_init(|| (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()));
    let t = if at >= i { wall + (at - i) } else { wall.saturating_sub(i - at) };
    ((t.as_secs() + 2_208_988_800) << 32) | (((t.subsec_nanos() as u64) << 32) / 1_000_000_000)
}

async fn answer_timing(s: UdpSocket) {
    let mut b = [0; 128];
    loop {
        let Ok((n, from)) = s.recv_from(&mut b).await else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        let now = ntp(Instant::now()).to_be_bytes();
        if n >= 32 && b[1] & 0x7F == 0x52 {
            let r = [&[0x80, 0xD3, 0, 7, 0, 0, 0, 0], &b[24..32], &now, &now].concat();
            let _ = s.send_to(&r, from).await;
        }
    }
}

struct Request {
    method: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    done: Option<oneshot::Sender<()>>,
}

/// Works through requests one by one, so that a slow answer never holds up the audio.
async fn run_rtsp(mut rtsp: Rtsp, mut requests: mpsc::UnboundedReceiver<Request>, every: Duration) {
    let mut feedback = true;
    let mut failures = 0;
    loop {
        let r = tokio::select! {
            r = requests.recv() => {
                let Some(r) = r else { return };
                let headers: Vec<(&str, &str)> = r.headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let answer = rtsp.send(r.method, "", &headers, &r.body).await;
                if let Some(d) = r.done {
                    let _ = d.send(());
                }
                answer
            }
            _ = tokio::time::sleep(every), if feedback => {
                let answer = rtsp.send("POST", "/feedback", &[], &[]).await;
                feedback = !matches!(&answer, Ok(r) if r.code != 200); // older speakers do not know it
                answer
            }
        };
        match r {
            Ok(_) => failures = 0,
            Err(e) => {
                tracing::debug!("AirPlay: {e:#}");
                failures += 1;
                if failures == 3 || e.is::<std::io::Error>() || e.to_string().contains("closed") {
                    return;
                }
            }
        }
    }
}

/// A song being decoded a little ahead, on its own thread.
struct Decoding {
    media: Media,
    rx: mpsc::Receiver<Result<Vec<i16>>>,
    block: Vec<i16>,
    at: usize,
    /// Frames taken so far, counted from the start of the song.
    pos: u64,
    ended: bool,
    failed: Option<String>,
}

impl Decoding {
    fn start(media: Media, at_ms: i64) -> Self {
        let from = at_ms as u64 * RATE as u64 / 1000;
        let (tx, rx) = mpsc::channel(12);
        let (open, audio) = (media.open.clone(), media.audio.clone());
        std::thread::spawn(move || {
            let run = || -> Result<()> {
                let mut pcm = Pcm::open(&open, &audio.ext, RATE, from)?;
                let mut q = Quantizer::new(&audio, RATE, 16);
                let mut buf = Vec::new();
                loop {
                    pcm.read(4096, &mut buf)?;
                    if buf.is_empty() || tx.blocking_send(Ok(buf.iter().map(|s| q.get(*s) as i16).collect())).is_err() {
                        return Ok(());
                    }
                }
            };
            if let Err(e) = run() {
                let _ = tx.blocking_send(Err(e));
            }
        });
        Self { media, rx, block: vec![], at: 0, pos: from, ended: false, failed: None }
    }

    /// True when samples are at hand or none will come any more.
    fn ready(&mut self) -> bool {
        while self.at == self.block.len() && !self.ended {
            match self.rx.try_recv() {
                Ok(Ok(b)) => (self.block, self.at) = (b, 0),
                Ok(Err(e)) => (self.ended, self.failed) = (true, Some(e.to_string())),
                Err(mpsc::error::TryRecvError::Disconnected) => self.ended = true,
                Err(mpsc::error::TryRecvError::Empty) => return false,
            }
        }
        true
    }
}

/// Which song plays from a given point of the stream.
struct Mark {
    frame: u64,
    media: Media,
    at_ms: i64,
    /// A song that begins here, not one that goes on after a seek or a delay.
    begins: bool,
}

struct Driver {
    speaker: Speaker,
    target: Target,
    out: Out,
    ctl: mpsc::UnboundedSender<Request>,
    control: Arc<UdpSocket>,
    control_to: SocketAddr,
    data: UdpSocket,
    cipher: Option<Cipher>,
    ssrc: u32,
    seq: u16,
    /// The RTP time of frame zero.
    base: u32,
    recorded: bool,
    kept: VecDeque<(u16, Vec<u8>)>,
    /// The song being sent, and before the sound catches up with it, its place is in `marks`.
    songs: VecDeque<Decoding>,
    next: Option<Decoding>,
    playing: bool,
    /// When frame zero was sent.
    clock: Option<Instant>,
    /// Frames sent since then.
    sent: u64,
    synced: u64,
    marks: VecDeque<Mark>,
    /// The frame where the last song ends.
    ending: Option<u64>,
    _tasks: [Option<Task>; 2],
    rtsp: Option<JoinHandle<()>>,
}

fn decibels(v: f32) -> f32 {
    if v <= 0.0 { -144.0 } else { v * 30.0 - 30.0 }
}

fn from_decibels(d: f64) -> f32 {
    if d < -30.0 { 0.0 } else { (d as f32 / 30.0 + 1.0).min(1.0) }
}

impl Driver {
    async fn run(mut self, mut cmds: Cmds) {
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut buf = [0; 256];
        let mut rtsp = self.rtsp.take().unwrap();
        loop {
            let active = !self.songs.is_empty() || self.ending.is_some();
            let control = self.control.clone();
            tokio::select! {
                c = cmds.next() => match c {
                    Some(c) => self.command(c).await,
                    None => {
                        self.request("TEARDOWN", vec![], vec![]);
                        drop(self);
                        let _ = tokio::time::timeout(Duration::from_secs(3), &mut rtsp).await;
                        rtsp.abort();
                        return;
                    }
                },
                r = control.recv_from(&mut buf) => {
                    if let Ok((n, from)) = r && n >= 8 && buf[1] & 0x7F == 0x55 && from.ip() == self.control_to.ip() {
                        self.resend(u16::from_be_bytes([buf[4], buf[5]]), u16::from_be_bytes([buf[6], buf[7]]), from).await;
                    }
                },
                _ = &mut rtsp => {
                    self.out.idle();
                    self.out.event(Event::Lost { message: format!("The connection to {} was lost.", self.speaker.name) });
                    return;
                },
                _ = tick.tick(), if active && self.playing => self.stream().await,
            }
        }
    }

    fn request(&self, method: &'static str, headers: Vec<(&'static str, String)>, body: Vec<u8>) {
        let _ = self.ctl.send(Request { method, headers, body, done: None });
    }

    async fn request_and_wait(&self, method: &'static str, headers: Vec<(&'static str, String)>) {
        let (tx, rx) = oneshot::channel();
        let _ = self.ctl.send(Request { method, headers, body: vec![], done: Some(tx) });
        let _ = tokio::time::timeout(Duration::from_secs(3), rx).await;
    }

    fn volume(&self, v: f32) {
        let body = format!("volume: {:.6}\r\n", decibels(v));
        self.request("SET_PARAMETER", vec![("Content-Type", "text/parameters".into())], body.into_bytes());
    }

    async fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Play(m, at) => {
                self.next = None;
                self.begin(*m, at, true).await;
            }
            Cmd::Next(m) => {
                if self.next.as_ref().map(|n| n.media.id) == m.as_ref().map(|m| m.id) {
                    return;
                }
                // The next song may already be in the speaker although the current one still sounds. Then
                // go back to where the sound is.
                let early = self.marks.iter().skip(1).any(|k| k.begins) || (m.is_some() && self.ending.is_some());
                self.next = m.map(|m| Decoding::start(*m, 0));
                if early && let Some((media, at)) = self.current() {
                    self.begin(media, at, false).await;
                }
            }
            Cmd::Pause if self.playing => {
                if let Some((_, at)) = self.current() {
                    self.keep_next();
                    self.flush().await;
                    self.playing = false;
                    self.out.status(Status::Paused);
                    self.out.position(at, 0);
                }
            }
            Cmd::Resume if !self.playing => {
                if let Some(k) = self.marks.front() {
                    let (media, at) = (k.media.clone(), self.out.position_ms());
                    self.begin(media, at, false).await;
                }
            }
            Cmd::Seek(ms) => {
                let Some((media, _)) = self.current() else { return };
                self.keep_next();
                if self.playing {
                    self.begin(media, ms, false).await;
                } else {
                    self.out.position(ms, 0);
                }
            }
            Cmd::Stop => {
                self.flush().await;
                self.next = None;
                self.clear();
                self.out.idle();
            }
            Cmd::Volume(v) => {
                self.out.volume(v);
                self.volume(v);
            }
            _ => {}
        }
    }

    fn clear(&mut self) {
        self.songs.clear();
        self.marks.clear();
        self.ending = None;
        self.playing = false;
    }

    /// If the next song is already being sent, it becomes the next song again.
    fn keep_next(&mut self) {
        if self.next.is_none() && let Some(k) = self.marks.iter().skip(1).find(|k| k.begins) {
            self.next = Some(Decoding::start(k.media.clone(), 0));
        }
    }

    /// The song that sounds now, and its position.
    fn current(&self) -> Option<(Media, i64)> {
        self.marks.front().map(|k| (k.media.clone(), self.out.position_ms()))
    }

    /// Starts sending from a place in a song. The sound follows when the first samples are decoded.
    async fn begin(&mut self, media: Media, at: i64, fresh: bool) {
        let paused_next = self.next.take();
        self.flush().await;
        self.clear();
        self.next = paused_next;
        self.out.song(media.id, self.speaker.delivery(&media.audio), at, Status::Loading);
        self.marks.push_back(Mark { frame: LEAD, media: media.clone(), at_ms: at, begins: fresh });
        self.songs.push_back(Decoding::start(media, at));
        self.playing = true;
    }

    /// Makes the speaker drop what it has not played yet.
    async fn flush(&mut self) {
        if self.clock.take().is_some() {
            let info = format!("seq={};rtptime={}", self.seq, self.rtp(self.sent));
            self.request_and_wait("FLUSH", vec![("RTP-Info", info)]).await;
        }
        self.base = self.rtp(self.sent);
        self.sent = 0;
        self.kept.clear();
    }

    fn rtp(&self, frame: u64) -> u32 {
        self.base.wrapping_add(frame as u32)
    }

    async fn stream(&mut self) {
        let clock = match self.clock {
            Some(c) => c,
            None => {
                if !self.songs.front_mut().is_none_or(|s| s.ready()) {
                    return;
                }
                if !self.recorded {
                    self.recorded = true;
                    let info = format!("seq={};rtptime={}", self.seq, self.rtp(0));
                    self.request_and_wait("RECORD", vec![("Range", "npt=0-".into()), ("RTP-Info", info)]).await;
                }
                let now = Instant::now();
                self.clock = Some(now);
                self.synced = 0;
                self.sync(now, true).await;
                now
            }
        };
        let now = Instant::now();
        let frames = |t: Duration| (t.as_nanos() * RATE as u128 / 1_000_000_000) as u64;
        let due = frames(now - clock);
        if due.saturating_sub(self.sent) > LATENCY {
            // This device slept. Everything in the speaker is gone, so go on from here.
            if let Some((media, _)) = self.current() {
                let at = self.marks.front().map_or(0, |k| k.at_ms + (self.sent.saturating_sub(LATENCY + k.frame) * 1000 / RATE as u64) as i64);
                return self.begin(media, at, false).await;
            }
        }
        while self.sent <= due {
            self.packet().await;
        }
        // More often at first, because a speaker ignores this until it has asked for the time.
        if due >= self.synced + if due < 2 * RATE as u64 { RATE as u64 / 5 } else { RATE as u64 } {
            self.synced = due;
            self.sync(now, false).await;
        }
        self.advance(due.saturating_sub(LATENCY), due >= LATENCY);
    }

    /// Tells the speaker which frame belongs to which moment.
    async fn sync(&self, now: Instant, first: bool) {
        let due = ((now - self.clock.unwrap_or(now)).as_nanos() * RATE as u128 / 1_000_000_000) as u64;
        let next = self.rtp(due);
        // First version speakers add a quarter of a second to what they are told.
        let told = if self.target.v2 { LATENCY } else { LATENCY - 11_025 };
        let heard = next.wrapping_sub(told as u32);
        let head = [if first { 0x90 } else { 0x80 }, 0xD4, 0, 7];
        let p = [&head[..], &heard.to_be_bytes(), &ntp(now).to_be_bytes(), &next.to_be_bytes()].concat();
        let _ = self.control.send_to(&p, self.control_to).await;
    }

    async fn packet(&mut self) {
        let mut pcm = Vec::with_capacity(PACKET * 2);
        while pcm.len() < PACKET * 2 && self.sent >= LEAD {
            let frame = self.sent + pcm.len() as u64 / 2;
            let Some(s) = self.songs.front_mut() else { break };
            if !s.ready() {
                // The file arrives too slowly. Send silence, and note where the song goes on.
                let at_ms = (s.pos * 1000 / RATE as u64) as i64;
                let media = s.media.clone();
                pcm.resize(PACKET * 2, 0);
                self.marks.push_back(Mark { frame: self.sent + PACKET as u64, media, at_ms, begins: false });
                break;
            }
            if s.ended {
                let s = self.songs.pop_front().unwrap();
                if let Some(e) = s.failed {
                    tracing::warn!("{:?}: {e}", s.media.title);
                    if s.pos == 0 {
                        self.out.event(Event::Failed { media: s.media.id, message: e });
                        // It never sounded, so it does not finish either.
                        self.marks.retain(|k| k.media.id != s.media.id);
                    }
                }
                match self.next.take() {
                    Some(n) => {
                        self.marks.push_back(Mark { frame, media: n.media.clone(), at_ms: 0, begins: true });
                        self.songs.push_back(n);
                    }
                    None => self.ending = Some(frame),
                }
                continue;
            }
            let n = (PACKET * 2 - pcm.len()).min(s.block.len() - s.at);
            pcm.extend_from_slice(&s.block[s.at..s.at + n]);
            s.at += n;
            s.pos += n as u64 / 2;
        }
        pcm.resize(PACKET * 2, 0);
        let first = self.sent == 0;
        let mut p = vec![0x80, if first { 0xE0 } else { 0x60 }];
        p.extend(self.seq.to_be_bytes());
        p.extend(self.rtp(self.sent).to_be_bytes());
        p.extend(self.ssrc.to_be_bytes());
        let audio = alac(&pcm);
        match &mut self.cipher {
            Some(c) => {
                let (sealed, count) = c.seal(&audio, &p[4..12]);
                p.extend(sealed);
                p.extend(count);
            }
            None => p.extend(audio),
        }
        let _ = self.data.send(&p).await;
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back((self.seq, p));
        self.seq = self.seq.wrapping_add(1);
        self.sent += PACKET as u64;
    }

    async fn resend(&self, from: u16, count: u16, to: SocketAddr) {
        let Some((oldest, _)) = self.kept.front() else { return };
        for i in 0..count.min(KEPT as u16) {
            let seq = from.wrapping_add(i);
            if let Some((_, p)) = self.kept.get(seq.wrapping_sub(*oldest) as usize) {
                let r = [&[0x80, 0xD6], &p[2..4], p].concat();
                let _ = self.control.send_to(&r, to).await;
            }
        }
    }

    /// Follows the sound: reports songs as they begin and end.
    fn advance(&mut self, heard: u64, sounding: bool) {
        if !sounding {
            return;
        }
        // The first mark is the current song, and it stays until the next one is reached.
        while self.marks.get(1).is_some_and(|k| k.frame <= heard) {
            let old = self.marks.pop_front().unwrap();
            if self.marks[0].begins {
                self.out.event(Event::Finished { media: old.media.id });
            }
        }
        if let Some(k) = self.marks.front_mut().filter(|k| k.frame <= heard) {
            let at = k.at_ms + (heard.saturating_sub(k.frame) * 1000 / RATE as u64) as i64;
            if k.begins {
                k.begins = false;
                self.out.song(k.media.id, self.speaker.delivery(&k.media.audio), at, Status::Playing);
                self.out.event(Event::Started { media: k.media.id });
                self.describe();
            } else if self.out.status_is(Status::Loading) {
                self.out.status(Status::Playing);
                self.out.position(at, 0);
                self.describe();
            }
            self.out.position(at, 150);
        }
        if self.ending.is_some_and(|e| heard >= e) {
            let last = self.marks.pop_front();
            self.clear();
            self.clock = None;
            self.base = self.rtp(self.sent);
            self.sent = 0;
            self.out.idle();
            if let Some(k) = last {
                self.out.event(Event::Finished { media: k.media.id });
            }
        }
    }

    /// Sends what the speaker can show on a display.
    fn describe(&self) {
        let Some(k) = self.marks.front() else { return };
        let shows = |c| self.target.shows.split(',').any(|s| s.trim() == c);
        let m = &k.media;
        let info = ("RTP-Info", format!("rtptime={}", self.rtp(k.frame)));
        if shows("0") {
            let mut items = Vec::new();
            for (tag, v) in [(b"minm", &m.title), (b"asar", &m.artist), (b"asal", &m.album)] {
                items.extend(tag);
                items.extend((v.len() as u32).to_be_bytes());
                items.extend(v.as_bytes());
            }
            let body = [&b"mlit"[..], &(items.len() as u32).to_be_bytes(), &items].concat();
            self.request("SET_PARAMETER", vec![info.clone(), ("Content-Type", "application/x-dmap-tagged".into())], body);
        }
        if let (true, Some(c)) = (shows("1"), &m.cover) {
            self.request("SET_PARAMETER", vec![info, ("Content-Type", c.mime.clone())], c.bytes.to_vec());
        }
        if shows("2") {
            let begin = self.rtp(k.frame).wrapping_sub((k.at_ms * RATE as i64 / 1000) as u32);
            let end = begin.wrapping_add((m.audio.duration_ms * RATE as i64 / 1000) as u32);
            let body = format!("progress: {begin}/{}/{end}\r\n", self.rtp(k.frame));
            self.request("SET_PARAMETER", vec![("Content-Type", "text/parameters".into())], body.into_bytes());
        }
    }
}

/// Wraps samples as an Apple Lossless frame that is stored without compression.
fn alac(pcm: &[i16]) -> Vec<u8> {
    // Three bits for "stereo pair", then zeros, and the 23rd bit says "not compressed".
    let mut o = vec![0x20, 0];
    let mut last = 0x02u8;
    for s in pcm {
        // Everything after those 23 bits is shifted by one.
        let [hi, lo] = s.to_be_bytes();
        o.push(last | hi >> 7);
        o.push(hi << 1 | lo >> 7);
        last = lo << 1;
    }
    // Three set bits end the frame.
    o.push(last | 1);
    o.push(0xC0);
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(items: &[(&str, &str)]) -> HashMap<String, String> {
        items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn reads_announcements() {
        let addr = "10.0.0.9:7000".parse().unwrap();
        let t = Target::from_txt(true, "AABBCCDDEEFF@Living Room", &txt(&[("ft", "0x4A7FCA00,0x3C356BD0"), ("am", "AudioAccessory5,1")]), addr).unwrap();
        assert!(t.v2 && t.need.is_none());
        assert_eq!((t.id.as_str(), t.name.as_str()), ("airplay:AABBCCDDEEFF", "Living Room"));
        let t = Target::from_txt(true, "AABBCCDDEEFF@Old", &txt(&[("pw", "true"), ("et", "0,1")]), addr).unwrap();
        assert!(!t.v2 && t.need == Some(Need::Password));
        assert!(Target::from_txt(false, "iMac", &txt(&[("deviceid", "A:B"), ("model", "Mac14,3")]), addr).is_none());
    }

    #[test]
    fn frames_hold_the_samples() {
        let f = alac(&[0x1234, -2]);
        // 23 bits of header, then the samples, then 111.
        let bits: String = f.iter().map(|b| format!("{b:08b}")).collect();
        assert_eq!(&bits[..23], "00100000000000000000001");
        assert_eq!(&bits[23..39], format!("{:016b}", 0x1234));
        assert_eq!(&bits[39..55], format!("{:016b}", -2i16 as u16));
        assert_eq!(&bits[55..58], "111");
    }

    #[test]
    fn volume_scale() {
        assert_eq!(decibels(1.0), 0.0);
        assert_eq!(decibels(0.0), -144.0);
        assert!((from_decibels(-15.0) - 0.5).abs() < 0.001);
    }
}
