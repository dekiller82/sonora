use crate::calm::{Paced, low_priority};
use crate::{App, cue, db::next_rev, now_ms, random_hex, tempo};
use anyhow::{Context, Result, anyhow, bail};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag};
use notify::{RecursiveMode, Watcher};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, Duration, UNIX_EPOCH};

pub enum Msg {
    Scan,
    Changed,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub updated: usize,
    pub removed: usize,
    pub waveforms_left: usize,
    pub finished_at: i64,
    pub errors: Vec<String>,
}

pub struct Library {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
}

pub fn libraries(app: &App) -> Result<Vec<Library>> {
    let c = app.db.lock();
    let mut q = c.prepare("SELECT id,name,path FROM libraries ORDER BY name")?;
    let rows = q.query_map([], |r| {
        Ok(Library { id: r.get(0)?, name: r.get(1)?, path: PathBuf::from(r.get::<_, String>(2)?) })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Runs scans one at a time: at start, on request, after file changes, and every six hours.
pub fn run(app: Arc<App>, rx: Receiver<Msg>) {
    let mut watched: Vec<PathBuf> = Vec::new();
    let mut _watcher = None;
    if app.db.setting("find_art").is_some()
        && let Err(e) = find_art(&app)
    {
        report(&app, format!("cannot find the covers again: {e:#}"));
    }
    loop {
        scan_all(&app);
        let roots: Vec<PathBuf> = libraries(&app).unwrap_or_default().into_iter().map(|l| l.path).collect();
        if roots != watched {
            _watcher = watch(&app, &roots);
            watched = roots;
        }
        // Only songs from before a server update are left here, so this normally ends at once.
        let mut news = None;
        let mut stop = || {
            news = news.take().or_else(|| rx.try_recv().ok());
            news.is_some()
        };
        for (what, done) in [("tempo and key", tempo::fill(&app, &mut stop)), ("cue sheets", cue::look_inside(&app, &mut stop))] {
            match done {
                Ok(n) if n > 0 => app.hub.library_changed(),
                Ok(_) => {}
                Err(e) => report(&app, format!("{what}: {e:#}")),
            }
        }
        if let Some(m) = news {
            if matches!(m, Msg::Changed) {
                settle(&rx);
            }
            continue;
        }
        if !fill_waveforms(&app, &rx) {
            match rx.recv_timeout(Duration::from_secs(6 * 3600)) {
                Ok(Msg::Changed) => settle(&rx),
                Ok(Msg::Scan) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Waits until files stop changing, so half-copied albums are not indexed, but at most a minute.
fn settle(rx: &Receiver<Msg>) {
    let start = Instant::now();
    while start.elapsed().as_secs() < 60 && matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(Msg::Changed)) {}
}

fn watch(app: &Arc<App>, roots: &[PathBuf]) -> Option<notify::RecommendedWatcher> {
    let tx = app.scan_tx.clone();
    let mut w = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
        if e.map_or(true, |e| !e.kind.is_access()) {
            let _ = tx.send(Msg::Changed);
        }
    })
    .map_err(|e| tracing::warn!("file watching unavailable, using timed scans: {e}"))
    .ok()?;
    for r in roots {
        if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
            tracing::warn!("cannot watch {}, using timed scans: {e}", r.display());
        }
    }
    Some(w)
}

fn report(app: &App, msg: String) {
    tracing::warn!("scan: {msg}");
    let mut s = app.scan_status.lock().unwrap();
    if s.errors.len() < 200 {
        s.errors.push(msg);
    }
}

pub fn scan_all(app: &App) {
    *app.scan_status.lock().unwrap() = Status { running: true, ..Default::default() };
    match libraries(app) {
        Ok(libs) => {
            for l in libs {
                if let Err(e) = scan_library(app, &l) {
                    report(app, format!("{}: {e:#}", l.name));
                }
            }
        }
        Err(e) => report(app, format!("cannot read libraries: {e:#}")),
    }
    let mut s = app.scan_status.lock().unwrap();
    s.running = false;
    s.finished_at = now_ms();
    let changed = s.updated + s.removed > 0;
    drop(s);
    if changed {
        app.hub.library_changed();
        app.lookup.wake.notify_one();
    }
}

struct Found {
    rel: String,
    path: PathBuf,
    size: i64,
    mtime: i64,
}

fn scan_library(app: &App, lib: &Library) -> Result<()> {
    std::fs::read_dir(&lib.path).context("folder not readable, its tracks were left as they were")?;
    let mut known: HashMap<String, (String, i64, i64, bool)> = HashMap::new();
    {
        let c = app.db.lock();
        let mut q = c.prepare("SELECT relpath,id,size,mtime,missing FROM tracks WHERE library_id=?")?;
        let mut rows = q.query([lib.id])?;
        while let Some(r) = rows.next()? {
            known.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?));
        }
    }
    let (mut seen, mut todo, mut complete) = (HashSet::new(), Vec::new(), true);
    let mut sheets = Vec::new();
    let walk = walkdir::WalkDir::new(&lib.path).follow_links(true).into_iter();
    for entry in walk.filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.')) {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                complete = false;
                report(app, format!("{}: {e}", lib.name));
                continue;
            }
        };
        let ext = entry.path().extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let sheet = ext == "cue";
        if !entry.file_type().is_file() || !(sheet || sonora_media::EXTENSIONS.contains(&ext.as_str())) {
            continue;
        }
        let Some(rel) = entry.path().strip_prefix(&lib.path).ok().and_then(|p| p.to_str()) else {
            report(app, format!("{}: file name is not valid Unicode", entry.path().display()));
            continue;
        };
        let rel = rel.replace('\\', "/");
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            complete = false;
            continue;
        };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
        let size = meta.len() as i64;
        if sheet {
            sheets.push(cue::Found { rel, path: entry.into_path(), size, mtime });
            continue;
        }
        if !known.get(&rel).is_some_and(|k| !k.3 && k.1 == size && k.2 == mtime) {
            todo.push(Found { rel: rel.clone(), path: entry.into_path(), size, mtime });
        }
        seen.insert(rel);
    }
    if seen.is_empty() && known.values().any(|k| !k.3) {
        bail!("folder is empty but had tracks before, so they were kept (is the drive mounted?)");
    }
    // Mark missing tracks first, so a moved file can take over its old entry.
    if complete {
        for (rel, k) in &known {
            if !k.3 && !seen.contains(rel) {
                let c = app.db.lock();
                c.execute("UPDATE tracks SET missing=1, rev=? WHERE id=?", params![next_rev(&c)?, k.0])?;
                drop(c);
                app.scan_status.lock().unwrap().removed += 1;
            }
        }
    }
    app.scan_status.lock().unwrap().total += todo.len();
    let mut folder_art = HashMap::new();
    for f in todo {
        let result = index_file(app, lib, &f, &mut folder_art);
        let mut s = app.scan_status.lock().unwrap();
        s.done += 1;
        match result {
            Ok(()) => s.updated += 1,
            Err(e) => {
                drop(s);
                report(app, format!("{}: {e:#}", f.rel));
            }
        }
    }
    if complete {
        let changed = cue::apply(app, lib, sheets, &mut app.cues.lock().unwrap_or_else(|e| e.into_inner())).context("cue sheets")?;
        app.scan_status.lock().unwrap().updated += changed;
    }
    Ok(())
}

fn number(s: &str) -> i64 {
    s.split('/').next().unwrap_or("").trim().parse().unwrap_or(0)
}

fn year(s: &str) -> i64 {
    s.as_bytes().windows(4).find(|w| w.iter().all(u8::is_ascii_digit)).map_or(0, |w| number(std::str::from_utf8(w).unwrap()))
}

/// Splits "03 - Title" into its number and title.
fn split_name(stem: &str) -> (i64, &str) {
    let digits = stem.bytes().take_while(u8::is_ascii_digit).count();
    let rest = stem[digits..].trim_start_matches([' ', '.', '_', '-']);
    if (1..=3).contains(&digits) && rest.len() < stem.len() - digits && !rest.is_empty() {
        (number(&stem[..digits]), rest)
    } else {
        (0, stem)
    }
}

pub fn first_tag(tags: &[&Tag], keys: &[ItemKey]) -> String {
    keys.iter()
        .flat_map(|k| tags.iter().filter_map(move |t| t.get_string(*k)))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn index_file(app: &App, lib: &Library, f: &Found, folder_art: &mut HashMap<PathBuf, String>) -> Result<()> {
    let file = Probe::open(&f.path)?.options(ParseOptions::new()).guess_file_type()?.read()?;
    let props = file.properties();
    let tags: Vec<_> = file.primary_tag().into_iter().chain(file.tags()).collect();
    let get = |keys: &[ItemKey]| first_tag(&tags, keys);
    let stem = f.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let (name_no, name_title) = split_name(&stem);
    let or = |a: String, b: &str| if a.is_empty() { b.to_owned() } else { a };

    let title = or(get(&[ItemKey::TrackTitle]), name_title);
    let album_artist_tag = get(&[ItemKey::AlbumArtist]);
    let artist = or(or(get(&[ItemKey::TrackArtist]), &album_artist_tag), "Unknown artist");
    let folder = f.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let album = or(get(&[ItemKey::AlbumTitle]), &folder);
    let compilation = get(&[ItemKey::FlagCompilation]) == "1";
    let album_artist = or(album_artist_tag, if compilation { "Various Artists" } else { &artist });
    let mut track_no = number(&get(&[ItemKey::TrackNumber]));
    if track_no == 0 {
        track_no = name_no;
    }
    let gain = |k| get(&[k]).to_lowercase().trim_end_matches("db").trim().parse::<f64>().ok();

    let ext = f.path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let bits = props.bit_depth().unwrap_or(0) as i64;
    let codec = match file.file_type() {
        FileType::Flac => "flac",
        FileType::Mpeg => "mp3",
        FileType::Opus => "opus",
        FileType::Vorbis => "vorbis",
        FileType::Wav | FileType::Aiff => "pcm",
        FileType::Mp4 if bits > 0 => "alac", // AAC has no bit depth
        FileType::Mp4 | FileType::Aac => "aac",
        _ => &ext,
    };
    let lossless = matches!(codec, "flac" | "alac" | "pcm");
    let dir = f.path.parent().unwrap_or(&lib.path).to_owned();
    let mut art = folder_art.entry(dir.clone()).or_insert_with(|| folder_cover(app, &dir)).clone();
    if art.is_empty() {
        art = embedded_cover(app, &file);
    }

    let chapters = cue::chapters(&f.path);

    let c = app.db.lock();
    let mut id: Option<String> =
        c.query_row("SELECT id FROM tracks WHERE library_id=? AND relpath=?", params![lib.id, f.rel], |r| r.get(0)).optional()?;
    if id.is_none() {
        // A renamed or moved file keeps its id, so likes, playlists and history survive.
        id = c
            .query_row(
                "SELECT id FROM tracks WHERE missing=1 AND library_id=? AND size=? AND mtime=? LIMIT 1",
                params![lib.id, f.size, f.mtime],
                |r| r.get(0),
            )
            .optional()?;
    }
    let id = id.unwrap_or_else(|| random_hex(12));
    c.execute(
        "INSERT INTO tracks(id,library_id,relpath,size,mtime,title,artist,album,album_artist,track_no,disc_no,year,genre,duration_ms,
           codec,sample_rate,bit_depth,channels,bitrate,lossless,gain,album_gain,art,added,missing,rev,chapters)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,0,?25,?26)
         ON CONFLICT(id) DO UPDATE SET relpath=?3,size=?4,mtime=?5,title=?6,artist=?7,album=?8,album_artist=?9,track_no=?10,disc_no=?11,
           year=?12,genre=?13,duration_ms=?14,codec=?15,sample_rate=?16,bit_depth=?17,channels=?18,bitrate=?19,lossless=?20,gain=?21,
           album_gain=?22,art=?23,missing=0,rev=?25,peak=NULL,chapters=?26",
        params![
            id, lib.id, f.rel, f.size, f.mtime, title, artist, album, album_artist, track_no,
            number(&get(&[ItemKey::DiscNumber])),
            year(&get(&[ItemKey::OriginalReleaseDate, ItemKey::RecordingDate, ItemKey::ReleaseDate, ItemKey::Year])),
            get(&[ItemKey::Genre]),
            props.duration().as_millis() as i64,
            codec,
            props.sample_rate().unwrap_or(0),
            bits,
            props.channels().unwrap_or(0),
            props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0),
            lossless,
            gain(ItemKey::ReplayGainTrackGain),
            gain(ItemKey::ReplayGainAlbumGain),
            art,
            now_ms(),
            next_rev(&c)?,
            chapters
        ],
    )?;
    tempo::save(&c, &id, &tempo::from_tags(get))?;
    Ok(())
}

fn folder_cover(app: &App, dir: &Path) -> String {
    let mut best: Option<(usize, PathBuf)> = None;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let lower = |s: Option<&std::ffi::OsStr>| s.unwrap_or_default().to_string_lossy().to_lowercase();
        if !["jpg", "jpeg", "png", "webp"].contains(&lower(p.extension()).as_str()) {
            continue;
        }
        if let Some(rank) = ["cover", "folder", "front", "album"].iter().position(|n| *n == lower(p.file_stem()))
            && best.as_ref().is_none_or(|b| rank < b.0) {
                best = Some((rank, p));
            }
    }
    best.and_then(|(_, p)| std::fs::read(p).ok()).map(|b| save_art(app, &b)).unwrap_or_default()
}

fn embedded_cover(app: &App, file: &TaggedFile) -> String {
    let pictures = file.primary_tag().into_iter().chain(file.tags()).flat_map(|t| t.pictures());
    pictures.min_by_key(|p| p.pic_type() != PictureType::CoverFront).map(|p| save_art(app, p.data())).unwrap_or_default()
}

/// After a restore the pictures may be missing. Those from music files are read again, and the rest is looked up again.
fn find_art(app: &App) -> Result<()> {
    let gone = |id: &String| !app.dir.join("art").join(id).exists();
    let list = |sql: &str| -> Result<Vec<String>> { Ok(app.db.lock().prepare(sql)?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?) };
    let mut all_read = true;
    for id in list("SELECT DISTINCT art FROM tracks WHERE art<>'' AND missing=0")?.into_iter().filter(gone) {
        let paths: Vec<PathBuf> = app
            .db
            .lock()
            .prepare("SELECT l.path,t.relpath FROM tracks t JOIN libraries l ON l.id=t.library_id WHERE t.art=? AND t.missing=0 LIMIT 20")?
            .query_map([&id], |r| Ok(Path::new(&r.get::<_, String>(0)?).join(r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut read, mut found) = (false, String::new());
        for p in paths {
            let Ok(file) = Probe::open(&p).and_then(|f| f.guess_file_type().map_err(Into::into)).and_then(|f| f.read()) else { continue };
            read = true;
            let folder = folder_cover(app, p.parent().unwrap_or(&p));
            found = if folder.is_empty() { embedded_cover(app, &file) } else { folder };
            if !gone(&id) {
                break;
            }
        }
        if !read {
            all_read = false; // the drive may not be there yet
        } else if gone(&id) {
            let c = app.db.lock();
            c.execute("UPDATE tracks SET art=?, rev=? WHERE art=?", params![found, next_rev(&c)?, id])?;
        }
    }
    for id in list("SELECT DISTINCT art FROM lookups WHERE art<>''")?.into_iter().filter(gone) {
        app.db.lock().execute("DELETE FROM lookups WHERE art=?", [&id])?;
    }
    for id in list("SELECT DISTINCT art FROM podcasts WHERE art<>''")?.into_iter().filter(gone) {
        app.db.lock().execute("UPDATE podcasts SET art='',etag='',modified='',checked=0 WHERE art=?", [&id])?;
    }
    app.lookup.wake.notify_one();
    if all_read {
        app.db.lock().execute("DELETE FROM settings WHERE k='find_art'", [])?;
    }
    Ok(())
}

pub fn save_art(app: &App, bytes: &[u8]) -> String {
    if image::guess_format(bytes).is_err() {
        return String::new();
    }
    let id = hex::encode(&Sha256::digest(bytes)[..12]);
    let path = app.dir.join("art").join(&id);
    if !path.exists()
        && let Err(e) = write_atomic(&path, bytes) {
            tracing::warn!("cannot save artwork: {e}");
            return String::new();
        }
    id
}

pub fn embedded_lyrics(path: &Path) -> Option<String> {
    let file = Probe::open(path).ok()?.options(ParseOptions::new()).guess_file_type().ok()?.read().ok()?;
    let text = |k| file.tags().iter().find_map(|t| t.get_string(k)).map(str::trim).filter(|t| !t.is_empty());
    text(ItemKey::Lyrics).or(text(ItemKey::UnsyncLyrics)).map(str::to_owned)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", random_hex(4)));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

pub fn track_path(app: &App, id: &str) -> Result<Option<(PathBuf, i64, i64)>> {
    let row = app
        .db
        .lock()
        .query_row(
            "SELECT l.path,t.relpath,t.mtime,t.duration_ms FROM tracks t JOIN libraries l ON l.id=t.library_id WHERE t.id=? AND t.missing=0",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(row.map(|(root, rel, mtime, ms)| (Path::new(&root).join(rel), mtime, ms)))
}

pub const WAVE_POINTS: usize = 1000;
/// Raise this when `measure` draws songs differently. Servers then measure everything again, and apps
/// replace what they keep once `WAVE_VERSION` in the core is raised too.
pub const WAVE_VERSION: u32 = 3;

/// Forgets waveforms that an earlier version made.
pub fn drop_old_waves(app: &App) -> Result<()> {
    let version = WAVE_VERSION.to_string();
    if app.db.setting("wave_version").as_deref() == Some(&version) {
        return Ok(());
    }
    app.db.lock().execute("DELETE FROM waves", [])?;
    for f in std::fs::read_dir(app.dir.join("podcasts")).into_iter().flatten().flatten() {
        if f.path().extension().is_some_and(|e| e.to_string_lossy().starts_with("wave")) {
            std::fs::remove_file(f.path())?;
        }
    }
    app.db.set_setting("wave_version", &version)
}

/// Returns the stored waveform of a track, making it on first use. Blocking.
pub fn waveform(app: &App, id: &str) -> Result<Vec<u8>> {
    if let Some(p) = stored_wave(app, id)? {
        return Ok(p);
    }
    // Apps get one new song at a time, next to the ones that are measured in the background.
    let _one_at_a_time = app.wave_lock.lock().unwrap_or_else(|e| e.into_inner());
    make_wave(app, id)
}

fn stored_wave(app: &App, id: &str) -> rusqlite::Result<Option<Vec<u8>>> {
    app.db
        .lock()
        .query_row("SELECT w.wave FROM waves w JOIN tracks t ON t.id=w.track_id AND t.mtime=w.mtime WHERE t.id=?", [id], |r| r.get(0))
        .optional()
}

/// The songs that are being measured now, so that no two threads do the same one.
#[derive(Default)]
pub struct Measuring {
    ids: Mutex<HashSet<String>>,
    done: Condvar,
}

struct Claim<'a>(&'a Measuring, &'a str);

impl Measuring {
    /// Waits while another thread has this song.
    fn claim<'a>(&'a self, id: &'a str) -> Claim<'a> {
        let ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.done.wait_while(ids, |ids| !ids.insert(id.to_owned())).unwrap_or_else(|e| e.into_inner()));
        Claim(self, id)
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.ids.lock().unwrap_or_else(|e| e.into_inner()).remove(self.1);
        self.0.done.notify_all();
    }
}

fn make_wave(app: &App, id: &str) -> Result<Vec<u8>> {
    let _claim = app.measuring.claim(id);
    if let Some(p) = stored_wave(app, id)? {
        return Ok(p);
    }
    let (path, mtime, ms) = track_path(app, id)?.ok_or_else(|| anyhow!("no such track"))?;
    let (wave, loudness, peak) = measure(&path, ms)?;
    let c = app.db.lock();
    c.execute(
        "INSERT INTO waves VALUES(?1,?2,?3) ON CONFLICT(track_id) DO UPDATE SET mtime=?2, wave=?3",
        params![id, mtime, wave],
    )?;
    // Same reference as ReplayGain 2. Gain from the file's own tags wins.
    let gain = loudness.map(|l| ((-18.0 - l) * 100.0).round() / 100.0);
    let news = c.execute(
        "UPDATE tracks SET gain=COALESCE(gain,?2),peak=?3 WHERE id=?1 AND (peak IS NOT ?3 OR gain IS NOT COALESCE(gain,?2))",
        params![id, gain, peak],
    )?;
    // Apps fetch a track again only when it changed.
    if news > 0 {
        c.execute("UPDATE tracks SET rev=?2 WHERE id=?1", params![id, next_rev(&c)?])?;
    }
    Ok(wave)
}

/// How loud each of 1000 equal slices is, from 0 to 255. Also the loudness in LUFS, unless the file is
/// silent, and the loudest sample.
pub fn measure(path: &Path, duration_ms: i64) -> Result<(Vec<u8>, Option<f64>, f64)> {
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let mut dec = sonora_media::Decoder::open(Box::new(Paced::open(path)?), &ext)?;
    let total = (duration_ms.max(1) as f64 / 1000.0 * dec.rate as f64).max(1.0);
    let channels = dec.channels.max(1);
    // Energy of each band and number of samples, for each slice.
    let mut slices = vec![([0f64; BANDS], 0u64); WAVE_POINTS];
    let follow = SPLITS.map(|hz| 1.0 - (-std::f32::consts::TAU * hz / dec.rate as f32).exp());
    let mut lows = vec![[(0f32, 0f32); SPLITS.len()]; channels];
    let mut top = 1e-6f32;
    let mut frame = 0u64;
    let mut meter = ebur128::EbuR128::new(channels as u32, dec.rate, ebur128::Mode::I)?;
    while let Some(block) = dec.next()? {
        meter.add_frames_f32(block)?;
        for s in block.chunks_exact(channels) {
            let i = ((frame as f64 * WAVE_POINTS as f64 / total) as usize).min(WAVE_POINTS - 1);
            let (energy, samples) = &mut slices[i];
            for (v, lows) in s.iter().zip(&mut lows) {
                top = top.max(v.abs());
                let v = v + 1e-15; // Numbers that fade towards zero are very slow to calculate with.
                let mut below = 0.0;
                for (k, (a, b)) in lows.iter_mut().enumerate() {
                    *a += (v - *a) * follow[k];
                    *b += (*a - *b) * follow[k];
                    energy[k] += ((*b - below) * (*b - below)) as f64;
                    below = *b;
                }
                energy[BANDS - 1] += ((v - below) * (v - below)) as f64;
            }
            *samples += channels as u64;
            frame += 1;
        }
    }
    if frame == 0 {
        bail!("no audio decoded");
    }
    let loudness = meter.loudness_global().ok().filter(|l| l.is_finite());
    let levels: Vec<f64> = slices
        .iter()
        .map(|(e, n)| e.iter().zip(WEIGHTS).map(|(e, w)| w * (e / (*n).max(1) as f64).sqrt()).sum())
        .collect();
    let second = (1000.0 * WAVE_POINTS as f64 / duration_ms.max(1) as f64).round() as usize;
    Ok((shape(&hold(&levels, second.min(5))), loudness, top as f64))
}

/// A band counts by its own level, so a part where everything plays, such as a drop, comes out above a
/// build-up that is equally loud but has no bass. Bass and treble count more, because they are what is
/// missing from such parts.
const SPLITS: [f32; 4] = [100.0, 300.0, 1000.0, 4000.0];
const BANDS: usize = SPLITS.len() + 1;
const WEIGHTS: [f64; BANDS] = [2.0, 1.2, 1.0, 1.2, 1.5];

/// Leans towards the loudest levels within `near` slices, so that the gaps between the hits of a hard
/// beat do not make it lower than one long note.
fn hold(levels: &[f64], near: usize) -> Vec<f64> {
    (0..levels.len())
        .map(|i| {
            let around = &levels[i.saturating_sub(near)..(i + near + 1).min(levels.len())];
            (around.iter().map(|l| l.powi(4)).sum::<f64>() / around.len() as f64).powf(0.25)
        })
        .collect()
}

/// Scales levels to 0..255. Modern music is about equally loud all the way through, so its small
/// differences are stretched until the middle level is half as tall as the loudest.
fn shape(levels: &[f64]) -> Vec<u8> {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f64::total_cmp);
    // A single bang does not make the rest small.
    let top = sorted[sorted.len() * 99 / 100].max(sorted[sorted.len() - 1] / 4.0);
    if top < 1e-6 {
        return vec![0; levels.len()];
    }
    let heard = &sorted[sorted.partition_point(|l| *l < top * 0.05)..];
    // How much to stretch until the level at that place of the sorted ones has this height. Songs with a
    // quiet part have contrast already, and stretching those would make the quiet part vanish.
    let until = |place: usize, height: f64| height.ln() / (heard[place] / top).min(0.999).ln();
    let stretch = until(heard.len() / 2, 0.5).min(until(heard.len() / 4, 0.3)).clamp(1.0, 4.0);
    levels.iter().map(|l| ((l / top).min(1.0).powf(stretch) * 255.0).round() as u8).collect()
}

/// Builds missing waveforms. Returns true when it stopped early because a new scan is due.
fn fill_waveforms(app: &App, rx: &Receiver<Msg>) -> bool {
    let ids: Vec<String> = {
        let c = app.db.lock();
        let Ok(mut q) = c.prepare(
            "SELECT t.id FROM tracks t LEFT JOIN waves w ON w.track_id=t.id AND w.mtime=t.mtime
             WHERE t.missing=0 AND w.track_id IS NULL ORDER BY t.added DESC",
        ) else {
            return false;
        };
        q.query_map([], |r| r.get(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    };
    app.scan_status.lock().unwrap().waveforms_left = ids.len();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(ids.len());
    let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
    let work = || {
        low_priority();
        while !stop.load(Relaxed)
            && let Some(id) = ids.get(next.fetch_add(1, Relaxed))
        {
            // A damaged file must not end the measuring of the others.
            match std::panic::catch_unwind(AssertUnwindSafe(|| make_wave(app, id))) {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => report(app, format!("waveform: {e:#}")),
                Err(_) => {
                    let path = track_path(app, id).ok().flatten().map(|t| t.0).unwrap_or_default();
                    report(app, format!("waveform: {} could not be read", path.display()));
                }
            }
            app.scan_status.lock().unwrap().waveforms_left -= 1;
        }
    };
    let news = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        while !workers.iter().all(|w| w.is_finished()) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Err(RecvTimeoutError::Timeout) => {}
                news => {
                    stop.store(true, Relaxed);
                    return Some(news);
                }
            }
        }
        None
    });
    match news {
        Some(Ok(Msg::Changed)) => {
            settle(rx);
            return true;
        }
        Some(Ok(Msg::Scan)) => return true,
        Some(Err(_)) => return false,
        None => {}
    }
    app.scan_status.lock().unwrap().waveforms_left = 0;
    match fill_album_gain(app) {
        Ok(n) if n > 0 || !ids.is_empty() => app.hub.library_changed(),
        Ok(_) => {}
        Err(e) => report(app, format!("volume levels: {e:#}")),
    }
    false
}

/// Works out how loud whole albums are, so that quiet songs stay quiet next to loud ones.
fn fill_album_gain(app: &App) -> Result<usize> {
    let c = app.db.lock();
    let albums: Vec<(i64, String, String)> = c
        .prepare(
            "SELECT library_id,album_artist,album FROM tracks WHERE missing=0 AND album<>'' AND duration_ms>0
             GROUP BY library_id,album_artist,album HAVING SUM(album_gain IS NULL)>0 AND SUM(gain IS NULL)=0",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (lib, artist, album) in &albums {
        let (mut power, mut time) = (0.0, 0.0);
        let mut songs = c.prepare_cached("SELECT duration_ms,gain FROM tracks WHERE library_id=? AND album_artist=? AND album=? AND missing=0")?;
        for r in songs.query_map(params![lib, artist, album], |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)))? {
            let (ms, gain) = r?;
            power += ms * 10f64.powf(-gain / 10.0);
            time += ms;
        }
        let gain = -10.0 * (power / time).log10();
        c.execute(
            "UPDATE tracks SET album_gain=?4,rev=?5 WHERE library_id=?1 AND album_artist=?2 AND album=?3 AND album_gain IS NULL",
            params![lib, artist, album, (gain * 100.0).round() / 100.0, next_rev(&c)?],
        )?;
    }
    Ok(albums.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_numbers() {
        assert_eq!(split_name("03 - Song"), (3, "Song"));
        assert_eq!(split_name("99 Luftballons"), (99, "Luftballons"));
        assert_eq!(split_name("1999"), (0, "1999"));
        assert_eq!(split_name("7empest"), (0, "7empest"));
        assert_eq!(number("4/12"), 4);
        assert_eq!(year("2004-05-01"), 2004);
        assert_eq!(year(""), 0);
    }

    #[test]
    fn a_drop_stands_above_the_build_up() {
        // A long loud note, and then bass, drums and treble with gaps in between at the same average level.
        let rate = 44100;
        let file = std::env::temp_dir().join(format!("sonora-drop-{}.wav", crate::random_hex(8)));
        let samples: Vec<i16> = (0..rate * 60)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let tone = |hz: f32| (std::f32::consts::TAU * hz * t).sin();
                let on = if t % 0.5 < 0.3 { 1.0 } else { 0.0 };
                let v = if t < 30.0 { 0.5 * tone(600.0) } else { on * (0.5 * tone(50.0) + 0.25 * tone(600.0) + 0.15 * tone(8000.0)) };
                (v * 30000.0) as i16
            })
            .collect();
        let bytes = samples.len() as u32 * 2;
        let mut wav = [b"RIFF" as &[u8], &(36 + bytes).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &1u16.to_le_bytes()].concat();
        wav.extend([&(rate as u32).to_le_bytes() as &[u8], &(rate as u32 * 2).to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &bytes.to_le_bytes()].concat());
        wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        std::fs::write(&file, wav).unwrap();
        let w = measure(&file, 60_000).unwrap().0;
        std::fs::remove_file(file).unwrap();
        let average = |r: std::ops::Range<usize>| w[r.clone()].iter().map(|v| *v as usize).sum::<usize>() / r.len();
        assert!(average(550..950) > average(50..450) * 5 / 4, "{} {}", average(550..950), average(50..450));
    }

    #[test]
    fn waveform_shapes() {
        // Loud all the way through: verses at 85% of the chorus still look clearly smaller.
        let loud: Vec<f64> = (0..1000).map(|i| if i / 100 % 3 == 2 { 0.4 } else { 0.34 }).collect();
        let w = shape(&loud);
        assert!((120..150).contains(&w[0]) && w[250] == 255, "{} {}", w[0], w[250]);
        // How loud the file is makes no difference.
        assert_eq!(w, shape(&loud.iter().map(|l| l / 100.0).collect::<Vec<_>>()));
        // Music that already has contrast keeps its proportions.
        let calm: Vec<f64> = (0..1000).map(|i| if i < 800 { 0.1 } else { 0.4 }).collect();
        assert_eq!((shape(&calm)[0], shape(&calm)[900]), (64, 255));
        assert_eq!(shape(&[0.0; 1000]), [0; 1000]);
        assert_eq!(shape(&[0.3; 1000]), [255; 1000]);
    }
}
