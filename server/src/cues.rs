//! Hotcues and saved loops from DJ programs. They are only read: Sonora never writes to music files or DJ libraries.
//!
//! Serato keeps them in the tags of each file. Traktor does too, in a private frame called TRAKTOR4, unless that is
//! turned off, and always in its `collection.nml`. rekordbox writes them only into the XML file that it exports.

use crate::{App, db::next_rev, now_ms};
use anyhow::{Context, Result, bail};
use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{AudioFile, FileType};
use lofty::id3::v2::{Frame, GeneralEncapsulatedObject, Id3v2Tag};
use lofty::mp4::{AtomData, AtomIdent, Mp4File};
use lofty::ogg::tag::VorbisComments;
use lofty::probe::Probe;
use quick_xml::events::{BytesStart, Event};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cue {
    /// Number of the pad, from 0.
    pub slot: i64,
    pub start_ms: i64,
    /// Where a loop ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<i64>,
    #[serde(default)]
    pub name: String,
    /// Red, green and blue.
    pub color: u32,
}

/// What one DJ program knows about a song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Set {
    pub from: String,
    pub cues: Vec<Cue>,
}

const SERATO: &str = "Serato";
const TRAKTOR: &str = "Traktor";
const REKORDBOX: &str = "rekordbox";

fn set(from: &str, mut cues: Vec<Cue>) -> Option<Set> {
    cues.retain(|c| (0..64).contains(&c.slot));
    for c in &mut cues {
        c.start_ms = c.start_ms.max(0);
        c.end_ms = c.end_ms.filter(|e| *e > c.start_ms);
        c.name = c.name.chars().filter(|c| !c.is_control()).take(100).collect::<String>().trim().to_owned();
    }
    cues.sort_by_key(|c| c.slot);
    cues.dedup_by_key(|c| c.slot);
    (!cues.is_empty()).then(|| Set { from: from.into(), cues })
}

// ---- Serato ----

/// Reads base64 as DJ programs write it: in lines, without padding, and sometimes with a letter too many.
fn base64(text: &[u8]) -> Vec<u8> {
    let (mut out, mut bits, mut n) = (Vec::with_capacity(text.len() * 3 / 4), 0u32, 0);
    for c in text {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            0 => break,
            _ => continue,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    out
}

/// The content of `Serato Markers2`: two bytes for the version, and then base64 in lines.
fn markers2(b: &[u8]) -> Vec<Cue> {
    b.get(2..).map(|b| markers(&base64(b))).unwrap_or_default()
}

fn text_until_nul(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned()
}

/// Entries with a name, a length and content. Stops at damaged data.
fn markers(b: &[u8]) -> Vec<Cue> {
    let mut out = vec![];
    let mut b = b.get(2..).unwrap_or_default();
    let int = |b: &[u8], at: usize| b.get(at..at + 4).map(|x| u32::from_be_bytes(x.try_into().unwrap()));
    while let Some(end) = b.iter().position(|c| *c == 0).filter(|n| *n > 0) {
        let (kind, rest) = (&b[..end], &b[end + 1..]);
        let Some(d) = int(rest, 0).and_then(|len| rest.get(4..(len as usize).checked_add(4)?)) else { break };
        match kind {
            b"CUE" if d.len() >= 12 => out.push(Cue {
                slot: d[1] as i64,
                start_ms: int(d, 2).unwrap_or(0) as i64,
                end_ms: None,
                color: int(d, 6).unwrap_or(0) & 0xff_ffff,
                name: text_until_nul(&d[12..]),
            }),
            // Serato has its own row of pads for loops, which comes after the eight hotcues.
            b"LOOP" if d.len() >= 20 => out.push(Cue {
                slot: d[1] as i64 + 8,
                start_ms: int(d, 2).unwrap_or(0) as i64,
                end_ms: int(d, 6).map(|e| e as i64),
                color: int(d, 14).unwrap_or(0) & 0xff_ffff,
                name: text_until_nul(&d[20..]),
            }),
            _ => {}
        }
        b = &rest[4 + d.len()..];
    }
    out
}

/// In FLAC and MP4, the content is wrapped in base64 once more, after a file type and the name.
fn enveloped(text: &str) -> Vec<Cue> {
    let b = base64(text.as_bytes());
    b.strip_prefix(b"application/octet-stream\0\0Serato Markers2\0").map(markers2).unwrap_or_default()
}

// ---- Traktor ----

/// What the pads of Traktor look like for each type: cue, fade in, fade out, load, grid and loop.
const TRAKTOR_COLORS: [u32; 6] = [0x2f8fff, 0xff8a1f, 0xff8a1f, 0xffd91f, 0xe6e6e6, 0x2fd05a];

fn traktor_cue(kind: usize, slot: i64, start: f64, len: f64, name: String) -> Cue {
    // Traktor calls every cue without a name this.
    let name = if matches!(name.trim(), "n.n." | "AutoGrid" | "Beat Marker") { String::new() } else { name };
    let end = (kind == 5 && len > 0.0).then(|| (start + len).round() as i64);
    Cue { slot, start_ms: start.round() as i64, end_ms: end, name, color: TRAKTOR_COLORS[kind] }
}

/// Name, number of children, content, and what follows the frame.
type Piece<'a> = ([u8; 4], u32, &'a [u8], &'a [u8]);

/// One frame of Traktor's data: a name written backwards, the size, the number of frames inside, and the content.
fn frame(b: &[u8]) -> Option<Piece<'_>> {
    let int = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().unwrap()));
    let mut name: [u8; 4] = b.get(..4)?.try_into().unwrap();
    name.reverse();
    let end = 12usize.checked_add(int(4)? as usize)?;
    Some((name, int(8)?, b.get(12..end)?, &b[end..]))
}

fn traktor_frames(b: &[u8]) -> Option<Vec<Cue>> {
    let (name, _, content, _) = frame(b)?;
    if name != *b"TRMD" {
        return None;
    }
    let inside = |mut b| {
        std::iter::from_fn(move || {
            let (name, _, content, rest) = frame(b)?;
            b = rest;
            Some((name, content))
        })
    };
    let data = inside(content).find(|f| f.0 == *b"DATA")?.1;
    traktor_cues(inside(data).find(|f| f.0 == *b"CUEP")?.1)
}

/// The layout is not documented by its makers, so anything unexpected means that nothing is used.
fn traktor_cues(mut b: &[u8]) -> Option<Vec<Cue>> {
    fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        let (v, rest) = b.split_first_chunk::<N>()?;
        *b = rest;
        Some(*v)
    }
    let b = &mut b;
    let n = u32::from_le_bytes(take(b)?);
    let mut out = vec![];
    for _ in 0..n {
        take::<4>(b)?;
        let len = u32::from_le_bytes(take(b)?) as usize;
        let name = b.get(..len.checked_mul(2)?)?;
        let units: Vec<u16> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        *b = &b[name.len()..];
        take::<4>(b)?; // the order in lists
        let kind = u32::from_le_bytes(take(b)?) as usize;
        let (start, len) = (f64::from_le_bytes(take(b)?), f64::from_le_bytes(take(b)?));
        take::<4>(b)?; // repeats
        let slot = i32::from_le_bytes(take(b)?) as i64;
        let day = 86_400_000.0;
        if kind > 5 || !(-1..64).contains(&slot) || !(-day..day).contains(&start) || !(0.0..day).contains(&len) {
            return None;
        }
        out.push(traktor_cue(kind, slot, start, len, String::from_utf16_lossy(&units)));
    }
    b.is_empty().then_some(out)
}

/// Finds Traktor's data in anything that holds it, because only its place in MP3 files is known for sure.
fn traktor_within(b: &[u8]) -> Option<Vec<Cue>> {
    b.windows(4).enumerate().filter(|(_, w)| w == b"DMRT").find_map(|(i, _)| traktor_frames(&b[i..]))
}

/// The parts of a file beside the sound: blocks of FLAC, boxes of MP4, or chunks of WAV and AIFF.
fn beside_the_sound(path: &Path, kind: FileType) -> std::io::Result<Vec<u8>> {
    const MOST: u64 = 32 << 20;
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut at = match kind {
        FileType::Flac => 4,
        FileType::Wav | FileType::Aiff => 12,
        FileType::Mp4 => 0,
        _ => return Ok(vec![]),
    };
    let mut out = vec![];
    let mut head = [0; 16];
    if kind == FileType::Flac {
        f.read_exact(&mut head[..4])?;
        if &head[..4] != b"fLaC" {
            return Ok(out);
        }
    }
    while at + 8 < len {
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut head[..8])?;
        let int = |big: bool, at: usize| {
            let b = head[at..at + 4].try_into().unwrap();
            (if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }) as u64
        };
        let (skip, size, wanted, last) = match kind {
            FileType::Flac => (4, int(true, 0) & 0xff_ffff, !matches!(head[0] & 0x7f, 1 | 3 | 6), head[0] & 0x80 != 0),
            FileType::Mp4 => {
                let (head_size, all) = match int(true, 0) {
                    0 => (8, len - at),
                    1 => {
                        f.read_exact(&mut head[8..])?;
                        (16, u64::from_be_bytes(head[8..].try_into().unwrap()))
                    }
                    n => (8, n),
                };
                let Some(size) = all.checked_sub(head_size) else { break };
                (head_size, size, &head[4..8] != b"mdat", false)
            }
            _ => {
                let size = int(kind == FileType::Aiff, 4);
                (8, size, !matches!(&head[..4], b"data" | b"SSND"), false)
            }
        };
        if wanted && size <= MOST - out.len() as u64 {
            f.seek(SeekFrom::Start(at + skip))?;
            f.by_ref().take(size).read_to_end(&mut out)?;
        }
        let odd = matches!(kind, FileType::Wav | FileType::Aiff) as u64 & size;
        let Some(next) = (at + skip + odd).checked_add(size) else { break };
        at = next;
        if last {
            break;
        }
    }
    Ok(out)
}

// ---- Files ----

/// The cues that DJ programs wrote into a file.
pub fn read(path: &Path) -> Result<Vec<Set>> {
    let kind = Probe::open(path)?.guess_file_type()?.file_type();
    let mut f = BufReader::new(File::open(path)?);
    let options = ParseOptions::new().read_properties(false).read_cover_art(false).parsing_mode(ParsingMode::Relaxed);
    let (mut serato, mut traktor) = (vec![], None);
    let mut id3 = |t: Option<&Id3v2Tag>| {
        for frame in t.into_iter().flatten() {
            match frame {
                Frame::Private(p) if traktor.is_none() && p.owner == "TRAKTOR4" => traktor = traktor_within(&p.private_data),
                Frame::Binary(b) if b.id().as_str() == "GEOB" => {
                    if let Ok(o) = GeneralEncapsulatedObject::parse(&b.data, ParsingMode::Relaxed, b.flags())
                        && o.descriptor.as_deref() == Some("Serato Markers2")
                    {
                        serato = markers2(&o.data);
                    }
                }
                _ => {}
            }
        }
    };
    let mut comments = None;
    match kind {
        Some(FileType::Mpeg) => id3(lofty::mpeg::MpegFile::read_from(&mut f, options)?.id3v2()),
        Some(FileType::Aac) => id3(lofty::aac::AacFile::read_from(&mut f, options)?.id3v2()),
        Some(FileType::Wav) => id3(lofty::iff::wav::WavFile::read_from(&mut f, options)?.id3v2()),
        Some(FileType::Aiff) => id3(lofty::iff::aiff::AiffFile::read_from(&mut f, options)?.id3v2()),
        Some(FileType::Flac) => {
            let mut f = lofty::flac::FlacFile::read_from(&mut f, options)?;
            id3(f.id3v2());
            comments = f.remove_vorbis_comments();
        }
        Some(FileType::Vorbis) => comments = Some(std::mem::take(lofty::ogg::VorbisFile::read_from(&mut f, options)?.vorbis_comments_mut())),
        Some(FileType::Opus) => comments = Some(std::mem::take(lofty::ogg::OpusFile::read_from(&mut f, options)?.vorbis_comments_mut())),
        Some(FileType::Mp4) => {
            let f = Mp4File::read_from(&mut f, options)?;
            let name = AtomIdent::Freeform { mean: "com.serato.dj".into(), name: "markersv2".into() };
            if let Some(AtomData::UTF8(t)) = f.ilst().and_then(|t| t.get(&name)).and_then(|a| a.data().next()) {
                serato = enveloped(t);
            }
        }
        _ => {}
    }
    if let Some(c) = comments {
        serato = from_comments(&c);
        // The first letters are those of Traktor's own data in base64.
        traktor = traktor.or_else(|| c.items().filter(|(_, v)| v.starts_with("RE1SV")).find_map(|(_, v)| traktor_within(&base64(v.as_bytes()))));
    }
    if traktor.is_none() && let Some(kind) = kind {
        traktor = traktor_within(&beside_the_sound(path, kind)?);
    }
    Ok([set(SERATO, serato), set(TRAKTOR, traktor.unwrap_or_default())].into_iter().flatten().collect())
}

fn from_comments(c: &VorbisComments) -> Vec<Cue> {
    match (c.get("SERATO_MARKERS_V2"), c.get("serato_markers2")) {
        (Some(t), _) => enveloped(t),
        (_, Some(t)) => markers(&base64(t.as_bytes())), // Ogg
        _ => vec![],
    }
}

// ---- Collections ----

/// One song in the library of a DJ program.
#[derive(Debug, Default)]
struct Entry {
    /// Folders and file name, split.
    path: Vec<String>,
    seconds: Option<f64>,
    cues: Vec<Cue>,
}

/// Paths are compared without regard to case, because Windows and macOS do the same.
fn parts(path: &str) -> Vec<String> {
    path.split(['/', '\\']).filter(|p| !p.is_empty()).map(str::to_lowercase).collect()
}

fn number<T: std::str::FromStr>(s: Option<String>) -> Option<T> {
    s?.trim().parse().ok()
}

fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: Option<&u8>| (*c? as char).to_digit(16);
        if b[i] == b'%' && let (Some(x), Some(y)) = (hex(b.get(i + 1)), hex(b.get(i + 2))) {
            out.push((x * 16 + y) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads Traktor's `collection.nml` or the XML file that rekordbox exports. Gives the songs that have hotcues.
fn read_collection(path: &Path) -> Result<(&'static str, Vec<Entry>)> {
    let mut r = quick_xml::Reader::from_file(path).context("This file cannot be opened.")?;
    r.config_mut().check_end_names = false;
    let (mut from, mut out, mut entry) = (None, vec![], None::<Entry>);
    let mut buf = vec![];
    loop {
        buf.clear();
        let (e, closed) = match r.read_event_into(&mut buf).context("This file is damaged, or it is still being written.")? {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(e) => {
                if matches!(e.name().as_ref(), "ENTRY" | "TRACK") {
                    out.extend(entry.take().filter(|e| !e.cues.is_empty() && !e.path.is_empty()));
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = e.name();
        let name = name.as_ref();
        let Some(program) = from else {
            from = Some(match name {
                "NML" => TRAKTOR,
                "DJ_PLAYLISTS" => REKORDBOX,
                _ => bail!("This is not a Traktor collection or a rekordbox XML file."),
            });
            continue;
        };
        if matches!(name, "ENTRY" | "TRACK") {
            // Playlists have elements with the same names, but without a file.
            entry = (!closed).then(|| Entry {
                path: get(&e, "Location").map(|l| parts(&percent_decoded(l.strip_prefix("file://localhost").unwrap_or(&l)))).unwrap_or_default(),
                seconds: number(get(&e, "TotalTime")),
                cues: vec![],
            });
            continue;
        }
        let Some(x) = &mut entry else { continue };
        match (program, name) {
            (TRAKTOR, "LOCATION") => {
                let part = |k| get(&e, k).unwrap_or_default();
                // Folders are divided by "/:", as in "/:Music/:Album/:".
                x.path = parts(&format!("{}/{}", part("VOLUME"), part("DIR").replace("/:", "/")));
                x.path.push(part("FILE").to_lowercase());
            }
            (TRAKTOR, "INFO") => x.seconds = number(get(&e, "PLAYTIME_FLOAT")).or(number(get(&e, "PLAYTIME"))),
            (TRAKTOR, "CUE_V2") => {
                let (kind, slot) = (number(get(&e, "TYPE")).filter(|k| *k < 6), number(get(&e, "HOTCUE")));
                if let (Some(kind), Some(slot), Some(start)) = (kind, slot, number(get(&e, "START"))) {
                    let mut c = traktor_cue(kind, slot, start, number(get(&e, "LEN")).unwrap_or(0.0), get(&e, "NAME").unwrap_or_default());
                    if let Some(own) = get(&e, "COLOR").and_then(|c| u32::from_str_radix(c.strip_prefix('#')?.get(..6)?, 16).ok()) {
                        c.color = own;
                    }
                    x.cues.push(c);
                }
            }
            (REKORDBOX, "POSITION_MARK") => {
                if let (Some(slot), Some(start)) = (number(get(&e, "Num")), number::<f64>(get(&e, "Start"))) {
                    let ms = |s: f64| (s * 1000.0).round() as i64;
                    let light = |k, or| number::<u8>(get(&e, k)).unwrap_or(or) as u32;
                    x.cues.push(Cue {
                        slot,
                        start_ms: ms(start),
                        end_ms: number(get(&e, "End")).map(ms),
                        name: get(&e, "Name").unwrap_or_default(),
                        color: light("Red", 0x28) << 16 | light("Green", 0xe2) << 8 | light("Blue", 0x14),
                    });
                }
            }
            _ => {}
        }
    }
    for e in &mut out {
        e.cues.retain(|c| c.slot >= 0);
    }
    out.retain(|e| !e.cues.is_empty());
    Ok((from.context("This file is empty.")?, out))
}

fn get(e: &BytesStart, key: &str) -> Option<String> {
    let a = e.attributes().with_checks(false).flatten().find(|a| a.key.as_ref() == key)?;
    Some(a.normalized_value(Default::default()).map_or_else(|_| a.value.to_string(), |v| v.into_owned()))
}

/// A song of this server, to be found by its place or name.
struct Known {
    id: String,
    path: Vec<String>,
    ms: i64,
}

/// Finds the song that an entry means: the same place, or else the same file name and length, which also works when
/// the DJ program runs on another computer. Nothing when several songs fit equally well.
fn find<'a>(by_name: &HashMap<&str, Vec<&'a Known>>, e: &Entry) -> Option<&'a Known> {
    let found = by_name.get(e.path.last()?.as_str())?;
    let same = |k: &Known| k.path.iter().rev().zip(e.path.iter().rev()).take_while(|(a, b)| a == b).count();
    if let Some(k) = found.iter().find(|k| k.path == e.path) {
        return Some(k);
    }
    let fits = |k: &&&Known| e.seconds.is_some_and(|s| (s * 1000.0 - k.ms as f64).abs() < 2000.0);
    let mut close: Vec<_> = found.iter().filter(fits).map(|k| (same(k), *k)).collect();
    close.sort_by_key(|c| std::cmp::Reverse(c.0));
    match &close[..] {
        [one] => Some(one.1),
        [a, b, ..] if a.0 > b.0 => Some(a.1),
        _ => None,
    }
}

/// The DJ libraries that an administrator chose.
pub fn collections(app: &App) -> rusqlite::Result<Vec<PathBuf>> {
    let c = app.db.lock();
    let mut q = c.prepare("SELECT path FROM collections ORDER BY id")?;
    q.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect()
}

/// Reads the DJ libraries that changed, or all of them when the songs did. Returns whether apps have to know.
pub fn match_collections(app: &App, songs_changed: bool) -> Result<bool> {
    let list: Vec<(i64, String, i64, i64)> = {
        let c = app.db.lock();
        let mut q = c.prepare("SELECT id,path,size,mtime FROM collections ORDER BY id")?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let mut news = false;
    for (id, path, size, mtime) in list {
        let now = std::fs::metadata(&path).ok().map(|m| {
            (m.len() as i64, m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64))
        });
        if now == Some((size, mtime)) && !songs_changed {
            continue;
        }
        match read_collection(Path::new(&path)) {
            Ok((from, entries)) => news |= save_collection(app, id, now.unwrap_or_default(), from, entries)?,
            // What was read before stays: the drive may be away, or the DJ program is writing.
            Err(e) => {
                tracing::warn!("DJ library {path}: {e:#}");
                app.db.lock().execute("UPDATE collections SET error=? WHERE id=?", params![e.to_string(), id])?;
            }
        }
    }
    Ok(news)
}

fn save_collection(app: &App, id: i64, (size, mtime): (i64, i64), from: &str, entries: Vec<Entry>) -> Result<bool> {
    let known: Vec<Known> = {
        let c = app.db.lock();
        let mut q = c.prepare("SELECT t.id,l.path,t.relpath,t.duration_ms FROM tracks t JOIN libraries l ON l.id=t.library_id WHERE t.missing=0")?;
        q.query_map([], |r| {
            Ok(Known { id: r.get(0)?, path: parts(&format!("{}/{}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)), ms: r.get(3)? })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut by_name: HashMap<&str, Vec<&Known>> = HashMap::new();
    for k in &known {
        by_name.entry(k.path.last().map_or("", String::as_str)).or_default().push(k);
    }
    let songs = entries.len();
    let mut new: HashMap<&str, String> = HashMap::new();
    for e in entries {
        if let (Some(k), Some(s)) = (find(&by_name, &e), set(from, e.cues.clone())) {
            new.insert(&k.id, serde_json::to_string(&s)?);
        }
    }
    let mut c = app.db.lock();
    let c = c.transaction()?;
    let old: HashMap<String, String> = c
        .prepare("SELECT track_id,cues FROM collection_cues WHERE collection_id=?")?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let changed: HashSet<&str> = new
        .iter()
        .filter(|(k, v)| old.get(**k) != Some(v))
        .map(|(k, _)| *k)
        .chain(old.keys().map(String::as_str).filter(|k| !new.contains_key(k)))
        .collect();
    // It may have been removed from the list while it was read.
    if c.execute(
        "UPDATE collections SET program=?,size=?,mtime=?,songs=?,matched=?,error='',at=? WHERE id=?",
        params![from, size, mtime, songs as i64, new.len() as i64, now_ms(), id],
    )? == 0
    {
        return Ok(false);
    }
    for t in &changed {
        match new.get(t) {
            // A song can be removed with its library in the meantime.
            Some(cues) => c.execute(
                "INSERT INTO collection_cues SELECT id,?2,?3 FROM tracks WHERE id=?1 ON CONFLICT DO UPDATE SET cues=?3",
                params![t, id, cues],
            )?,
            None => c.execute("DELETE FROM collection_cues WHERE track_id=? AND collection_id=?", params![t, id])?,
        };
        touch(&c, t)?;
    }
    let news = !changed.is_empty();
    c.commit()?;
    Ok(news)
}

/// Makes apps fetch a song again.
fn touch(c: &Connection, track: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE tracks SET rev=? WHERE id=?", params![next_rev(c)?, track]).map(drop)
}

pub fn add_collection(app: &App, path: &Path) -> Result<()> {
    read_collection(path)?;
    app.db.lock().execute("INSERT OR IGNORE INTO collections(path) VALUES(?)", [path.to_string_lossy()])?;
    Ok(())
}

pub fn remove_collection(app: &App, id: i64) -> Result<()> {
    let mut c = app.db.lock();
    let c = c.transaction()?;
    let tracks: Vec<String> =
        c.prepare("SELECT track_id FROM collection_cues WHERE collection_id=?")?.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for t in tracks {
        touch(&c, &t)?;
    }
    c.execute("DELETE FROM collections WHERE id=?", [id])?;
    Ok(c.commit()?)
}

/// Traktor collections in the usual place of this computer, the newest first.
pub fn suggestions() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    let mut out: Vec<_> = ["Documents", "OneDrive/Documents"]
        .iter()
        .filter_map(|d| std::fs::read_dir(home.join(d).join("Native Instruments")).ok())
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("Traktor"))
        .filter_map(|e| {
            let p = e.path().join("collection.nml");
            Some((p.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    out.sort();
    out.into_iter().rev().map(|x| x.1).collect()
}

// ---- Database ----

/// Remembers what a file says, also when that is nothing, so that it is read only once.
pub fn save(c: &Connection, track: &str, sets: &[Set]) -> Result<()> {
    c.prepare_cached("INSERT INTO cues VALUES(?1,?2) ON CONFLICT(track_id) DO UPDATE SET sets=?2")?
        .execute(params![track, serde_json::to_string(sets)?])?;
    Ok(())
}

/// What apps get: the sets from the file, and those of other programs from the DJ libraries.
pub fn combined(file: Option<String>, collections: Option<String>) -> Value {
    let list = |s: Option<String>| -> Vec<Value> { s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() };
    let mut out = list(file);
    for s in list(collections) {
        if !out.iter().any(|o| o["from"] == s["from"]) {
            out.push(s);
        }
    }
    Value::Array(out)
}

/// Reads the songs that were indexed before Sonora knew about cues. Returns how many had some.
/// Ends early when `stop` says so, and goes on from there the next time.
pub fn fill(app: &App, mut stop: impl FnMut() -> bool) -> Result<usize> {
    let left: Vec<(String, String, String)> = {
        let c = app.db.lock();
        let mut q = c.prepare(
            "SELECT t.id,l.path,t.relpath FROM tracks t JOIN libraries l ON l.id=t.library_id
             WHERE t.missing=0 AND NOT EXISTS(SELECT 1 FROM cues WHERE track_id=t.id) ORDER BY l.id,t.relpath",
        )?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let mut found = 0;
    for (id, root, rel) in left {
        if stop() {
            break;
        }
        let path = Path::new(&root).join(rel);
        let sets = match read(&path) {
            Ok(s) => s,
            // The drive may be away. A damaged file does not get better by reading it again.
            Err(_) if !path.exists() => continue,
            Err(_) => vec![],
        };
        let mut c = app.db.lock();
        let c = c.transaction()?;
        // The song may be gone by now, with its library.
        if c.query_row("SELECT EXISTS(SELECT 1 FROM tracks WHERE id=?)", [&id], |r| r.get(0))? {
            save(&c, &id, &sets)?;
            if !sets.is_empty() {
                touch(&c, &id)?;
                found += 1;
            }
        }
        c.commit()?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{BinaryFrame, FrameId, PrivateFrame};
    use lofty::mp4::{Atom, Ilst};
    use lofty::tag::TagExt;

    const ORANGE: u32 = 0xcc8800;

    fn cue(slot: i64, start_ms: i64, end_ms: Option<i64>, name: &str, color: u32) -> Cue {
        Cue { slot, start_ms, end_ms, name: name.into(), color }
    }

    fn encode(b: &[u8], line: usize) -> String {
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for (i, c) in b.chunks(3).enumerate() {
            if i > 0 && i * 4 % line == 0 {
                out.push('\n');
            }
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            (0..=c.len()).for_each(|k| out.push(LETTERS[(n >> (18 - 6 * k) & 63) as usize] as char));
        }
        out
    }

    /// The entries of a song with a colour, a hotcue with a name, one without, and a loop.
    fn serato_entries() -> Vec<u8> {
        let mut b = vec![1, 1];
        let mut add = |kind: &str, content: &[&[u8]]| {
            let content = content.concat();
            b.extend([kind.as_bytes(), &[0], &(content.len() as u32).to_be_bytes(), &content].concat());
        };
        let int = |n: u32| n.to_be_bytes();
        add("COLOR", &[&[0, 0x99, 0xff, 0x99]]);
        add("CUE", &[&[0, 0], &int(218_456), &[0, 0xcc, 0, 0], &[0, 0], "Drop é\0".as_bytes()]);
        add("CUE", &[&[0, 4], &int(1_000), &[0, 0xcc, 0x88, 0], &[0, 0], &[0]]);
        add("LOOP", &[&[0, 1], &int(2_000), &int(7_517), &[0xff; 4], &[0, 0x27, 0xaa, 0xe1], &[0, 0], b"Roll\0"]);
        add("BPMLOCK", &[&[1]]);
        b.push(0);
        b
    }

    fn serato_cues() -> Vec<Cue> {
        vec![cue(0, 218_456, None, "Drop é", 0xcc0000), cue(4, 1_000, None, "", ORANGE), cue(9, 2_000, Some(7_517), "Roll", 0x27aae1)]
    }

    fn serato_tag() -> Vec<u8> {
        let mut b = [&[1, 1], encode(&serato_entries(), 72).as_bytes()].concat();
        b.resize(b.len().max(470), 0);
        b
    }

    fn serato_envelope() -> String {
        encode(&[b"application/octet-stream\0\0Serato Markers2\0", &serato_tag()[..]].concat(), 72)
    }

    fn traktor_frame(name: &[u8; 4], count: u32, content: &[u8]) -> Vec<u8> {
        let name: Vec<u8> = name.iter().rev().copied().collect();
        [&name, &(content.len() as u32).to_le_bytes()[..], &count.to_le_bytes(), content].concat()
    }

    fn traktor_tag() -> Vec<u8> {
        let mut c = 4u32.to_le_bytes().to_vec();
        for (name, kind, start, len, slot) in [("AutoGrid", 4u32, 52.4f64, 0f64, 0i32), ("Début", 0, 11_034.6, 0.0, 2), ("n.n.", 5, 22_000.0, 5_517.2, 7), ("n.n.", 0, 9.0, 0.0, -1)] {
            c.extend(1u32.to_le_bytes());
            let units: Vec<u16> = name.encode_utf16().collect();
            c.extend((units.len() as u32).to_le_bytes());
            units.iter().for_each(|u| c.extend(u.to_le_bytes()));
            c.extend(0u32.to_le_bytes());
            c.extend(kind.to_le_bytes());
            c.extend(start.to_le_bytes());
            c.extend(len.to_le_bytes());
            c.extend((-1i32).to_le_bytes());
            c.extend(slot.to_le_bytes());
        }
        let data = [traktor_frame(b"BITR", 0, &[0; 4]), traktor_frame(b"CUEP", 0, &c)].concat();
        let head = traktor_frame(b"HDR ", 1, &traktor_frame(b"CHKS", 0, &[1, 2, 3, 4]));
        traktor_frame(b"TRMD", 2, &[head, traktor_frame(b"DATA", 2, &data)].concat())
    }

    fn traktor_cues_wanted() -> Vec<Cue> {
        vec![cue(0, 52, None, "", 0xe6e6e6), cue(2, 11_035, None, "Début", 0x2f8fff), cue(7, 22_000, Some(27_517), "", 0x2fd05a)]
    }

    fn folder() -> PathBuf {
        let d = std::env::temp_dir().join(format!("sonora-cues-{}", crate::random_hex(4)));
        std::fs::create_dir_all(d.join("music/Set")).unwrap();
        std::fs::create_dir_all(d.join("art")).unwrap();
        d
    }

    fn copy(from: &str, to: PathBuf) -> PathBuf {
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/audio").join(from), &to).unwrap();
        to
    }

    #[test]
    fn cues_come_out_of_every_kind_of_file() {
        let dir = folder();
        let both = vec![set(SERATO, serato_cues()).unwrap(), set(TRAKTOR, traktor_cues_wanted()).unwrap()];
        let write = WriteOptions::default();

        let mut t = Id3v2Tag::new();
        let object = GeneralEncapsulatedObject::new(lofty::TextEncoding::Latin1, Some("application/octet-stream".into()), None, Some("Serato Markers2".into()), serato_tag());
        t.insert(Frame::Binary(BinaryFrame::new(FrameId::new("GEOB").unwrap(), object.as_bytes(write).unwrap())));
        t.insert(Frame::Private(PrivateFrame::new("TRAKTOR4", traktor_tag())));
        let mp3 = copy("a.mp3", dir.join("a.mp3"));
        t.save_to_path(&mp3, write).unwrap();
        assert_eq!(read(&mp3).unwrap(), both);

        let flac = copy("a.flac", dir.join("a.flac"));
        let mut c = VorbisComments::new();
        c.push("SERATO_MARKERS_V2".into(), serato_envelope());
        c.push("TRAKTOR4".into(), encode(&traktor_tag(), usize::MAX));
        c.save_to_path(&flac, write).unwrap();
        assert_eq!(read(&flac).unwrap(), both);

        // The same in a block of its own, before the others.
        let b = std::fs::read(copy("a.flac", dir.join("b.flac"))).unwrap();
        let info = 4 + 4 + 34;
        let block = traktor_tag();
        let size = (block.len() as u32 + 4).to_be_bytes();
        std::fs::write(dir.join("b.flac"), [&b[..info], &[2, size[1], size[2], size[3]], b"NITR", &block, &b[info..]].concat()).unwrap();
        assert_eq!(read(&dir.join("b.flac")).unwrap(), both[1..]);

        let m4a = copy("a.m4a", dir.join("a.m4a"));
        let mut t = Ilst::new();
        t.insert(Atom::new(AtomIdent::Freeform { mean: "com.serato.dj".into(), name: "markersv2".into() }, AtomData::UTF8(serato_envelope())));
        t.save_to_path(&m4a, write).unwrap();
        assert_eq!(read(&m4a).unwrap(), both[..1]);

        for plain in ["b.mp3", "b.opus", "b.m4a"] {
            assert_eq!(read(&copy(plain, dir.join(plain))).unwrap(), vec![], "{plain}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_tags_give_no_wrong_cues() {
        let (s, t) = (serato_entries(), traktor_tag());
        for n in 0..s.len() {
            assert!(serato_cues().starts_with(&markers(&s[..n])), "{n}");
        }
        for n in 0..t.len() {
            assert_eq!(traktor_within(&t[..n]), None, "{n}");
        }
        // Any changed byte either makes no difference to the layout or is noticed. Nothing may crash.
        for i in 0..t.len() {
            for v in [0, 1, 0x7f, 0xff] {
                let mut x = t.clone();
                x[i] = v;
                let _ = traktor_within(&x);
            }
        }
        assert_eq!(markers2(&[]), vec![]);
        assert_eq!(enveloped("not a tag"), vec![]);
    }

    const NML: &str = r##"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<NML VERSION="19"><HEAD COMPANY="www.native-instruments.com" PROGRAM="Traktor"></HEAD><COLLECTION ENTRIES="4">
<ENTRY TITLE="Moved &amp; found" ARTIST="X"><LOCATION DIR="/:Old/:Set/:" FILE="One &amp; Two.FLAC" VOLUME="C:" VOLUMEID="1"></LOCATION><INFO PLAYTIME="1" PLAYTIME_FLOAT="1.0"></INFO>
<CUE_V2 NAME="Drop" DISPL_ORDER="0" TYPE="0" START="250.4" LEN="0.000000" REPEATS="-1" HOTCUE="1"></CUE_V2>
<CUE_V2 NAME="n.n." DISPL_ORDER="0" TYPE="5" START="500.000000" LEN="250.0" REPEATS="-1" HOTCUE="3" COLOR="#FF00AA"></CUE_V2>
<CUE_V2 NAME="AutoGrid" DISPL_ORDER="0" TYPE="4" START="10.0" LEN="0.000000" REPEATS="-1" HOTCUE="-1"><GRID BPM="174.0"></GRID></CUE_V2></ENTRY>
<ENTRY TITLE="Same name, other length"><LOCATION DIR="/:Old/:" FILE="two.flac" VOLUME="C:"></LOCATION><INFO PLAYTIME_FLOAT="300.0"></INFO><CUE_V2 TYPE="0" START="1.0" LEN="0" HOTCUE="0"></CUE_V2></ENTRY>
<ENTRY TITLE="No hotcue"><LOCATION DIR="/:Old/:" FILE="three.flac" VOLUME="C:"></LOCATION><CUE_V2 TYPE="0" START="1.0" LEN="0" HOTCUE="-1"></CUE_V2></ENTRY>
</COLLECTION><PLAYLISTS><NODE><PLAYLIST><ENTRY><PRIMARYKEY TYPE="TRACK" KEY="C:/:Old/:two.flac"></PRIMARYKEY></ENTRY></PLAYLIST></NODE></PLAYLISTS></NML>"##;

    #[test]
    fn rekordbox_files_are_read() {
        let dir = folder();
        let xml = dir.join("rekordbox.xml");
        std::fs::write(&xml, r#"<?xml version="1.0"?><DJ_PLAYLISTS Version="1.0.0"><PRODUCT Name="rekordbox"/><COLLECTION Entries="2">
<TRACK TrackID="1" Name="A" TotalTime="200" Location="file://localhost/C:/Music/Caf%c3%a9%20100%25.wav"><TEMPO Inizio="0.1" Bpm="174.00"/>
<POSITION_MARK Name="In" Type="0" Start="1.250" Num="0" Red="40" Green="226" Blue="20"/><POSITION_MARK Name="" Type="4" Start="10" End="15.517" Num="1" Red="255" Green="0" Blue="0"/>
<POSITION_MARK Name="memory" Type="0" Start="3" Num="-1"/></TRACK><TRACK TrackID="2" Location="file://localhost/C:/b.wav"/></COLLECTION>
<PLAYLISTS><NODE><TRACK Key="1"/></NODE></PLAYLISTS></DJ_PLAYLISTS>"#).unwrap();
        let (from, songs) = read_collection(&xml).unwrap();
        assert_eq!((from, songs.len(), songs[0].path.join("/")), (REKORDBOX, 1, "c:/music/café 100%.wav".into()));
        assert_eq!(songs[0].cues, [cue(0, 1_250, None, "In", 0x28e214), cue(1, 10_000, Some(15_517), "", 0xff0000)]);
        std::fs::write(&xml, "<html></html>").unwrap();
        assert!(read_collection(&xml).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn sent(app: &App) -> Vec<(String, Value, i64)> {
        let c = app.db.lock();
        let mut q = c
            .prepare("SELECT relpath,(SELECT sets FROM cues WHERE track_id=t.id),(SELECT json_group_array(json(cues)) FROM collection_cues WHERE track_id=t.id),rev FROM tracks t ORDER BY relpath")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, combined(r.get(1)?, r.get(2)?), r.get(3)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    #[test]
    fn a_traktor_collection_fills_in_what_files_do_not_have() {
        let dir = folder();
        let music = dir.join("music");
        copy("a.flac", music.join("Set/one & two.flac"));
        copy("b.flac", music.join("two.flac"));
        let mp3 = copy("a.mp3", music.join("tagged.mp3"));
        let mut t = Id3v2Tag::new();
        t.insert(Frame::Private(PrivateFrame::new("TRAKTOR4", traktor_tag())));
        t.save_to_path(&mp3, WriteOptions::default()).unwrap();
        let nml = dir.join("collection.nml");
        std::fs::write(&nml, NML).unwrap();

        let (app, _rx) = App::new(dir.clone(), 0, Default::default()).unwrap();
        app.db.lock().execute("INSERT INTO libraries(name,path) VALUES('Music',?)", [music.to_str().unwrap()]).unwrap();
        add_collection(&app, &nml).unwrap();
        crate::scan::scan_all(&app);
        let first = sent(&app);
        assert_eq!(first[0].1, serde_json::json!([{"from": "Traktor", "cues": [
            {"slot": 1, "startMs": 250, "name": "Drop", "color": 0x2f8fff}, {"slot": 3, "startMs": 500, "endMs": 750, "name": "", "color": 0xff00aa}]}]));
        assert_eq!(first[1].1[0]["cues"].as_array().unwrap().len(), 3, "from the file");
        assert_eq!(first[2].1, serde_json::json!([]), "another song with the same name");
        let row = |app: &App| app.db.lock().query_row("SELECT songs,matched,error FROM collections", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).unwrap();
        assert_eq!(row(&app), (2, 1, String::new()));

        // Only the song whose cues changed is fetched again.
        std::fs::write(&nml, NML.replace("250.4", "3000.25")).unwrap();
        crate::scan::scan_all(&app);
        let second = sent(&app);
        assert_eq!(second[0].1[0]["cues"][0]["startMs"], 3000);
        assert_eq!(first.iter().zip(&second).map(|(a, b)| b.2 > a.2).collect::<Vec<_>>(), [true, false, false]);
        assert!(!match_collections(&app, true).unwrap(), "the same again is no news");

        // A half-written file keeps what was there.
        std::fs::write(&nml, &NML[..700]).unwrap();
        crate::scan::scan_all(&app);
        std::fs::write(&nml, "").unwrap();
        crate::scan::scan_all(&app);
        assert_eq!(sent(&app), second);
        assert!(!row(&app).2.is_empty());

        // As a library looks that an earlier version made.
        app.db.lock().execute("DELETE FROM cues", []).unwrap();
        assert_eq!(fill(&app, || true).unwrap(), 0);
        assert_eq!(fill(&app, || false).unwrap(), 1);
        assert_eq!(fill(&app, || false).unwrap(), 0);
        remove_collection(&app, 1).unwrap();
        let last = sent(&app);
        assert_eq!((&last[0].1, last[0].2 > second[0].2), (&serde_json::json!([]), true));
        assert_eq!(last[1].1, second[1].1);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
