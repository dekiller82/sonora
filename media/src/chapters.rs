//! Chapter marks inside audiobook files.

use crate::Decoder;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::meta::{Chapter as Mark, ChapterGroup, ChapterGroupItem, StandardTag};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub start_ms: i64,
    pub title: String,
}

/// Chapters of a file in order. Empty when it has fewer than two.
pub fn chapters(path: &Path) -> Vec<Chapter> {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut out = if ["m4a", "m4b", "mp4"].contains(&ext.as_str()) {
        File::open(path).and_then(|mut f| mp4(&mut f)).unwrap_or_default()
    } else {
        let dec = File::open(path).ok().and_then(|f| Decoder::open(Box::new(f), &ext).ok());
        let mut v = vec![];
        if let Some(g) = dec.as_ref().and_then(|d| d.format.chapters()) {
            flatten(g, &mut v);
        }
        v
    };
    out.sort_by_key(|c| c.start_ms);
    out.dedup_by_key(|c| c.start_ms);
    for (i, c) in out.iter_mut().enumerate() {
        c.title = c.title.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_owned();
        if c.title.is_empty() {
            c.title = format!("Chapter {}", i + 1);
        }
    }
    if out.len() < 2 { vec![] } else { out }
}

fn flatten(g: &ChapterGroup, out: &mut Vec<Chapter>) {
    for i in &g.items {
        match i {
            ChapterGroupItem::Group(g) => flatten(g, out),
            ChapterGroupItem::Chapter(c) => out.push(Chapter { start_ms: (c.start_time.as_secs_f64() * 1000.0) as i64, title: title(c) }),
        }
    }
}

fn title(c: &Mark) -> String {
    c.tags
        .iter()
        .find_map(|t| match &t.std {
            Some(StandardTag::ChapterTitle(s) | StandardTag::TrackTitle(s)) => Some(s.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, x| n << 8 | *x as u64)
}

/// Boxes directly inside `b`, as name and content. Stops at damaged data.
fn boxes(mut b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = be(b.get(..4)?) as usize;
        let name = b.get(4..8)?;
        let (head, size) = match size {
            0 => (8, b.len()),
            1 => (16, usize::try_from(be(b.get(8..16)?)).ok()?),
            n => (8, n),
        };
        let content = b.get(head..size)?;
        b = &b[size..];
        Some((name, content))
    })
}

fn find<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(b, |b, name| boxes(b).find(|(n, _)| n == name).map(|(_, c)| c))
}

fn mp4(f: &mut File) -> io::Result<Vec<Chapter>> {
    let end = f.metadata()?.len();
    let mut at = 0;
    let moov = loop {
        let mut head = [0; 16];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut head[..8])?;
        let (size, skip) = match be(&head[..4]) {
            0 => (end - at, 8),
            1 => {
                f.read_exact(&mut head[8..])?;
                (be(&head[8..]), 16)
            }
            n => (n, 8),
        };
        if size < skip || size > end - at {
            return Ok(vec![]);
        }
        if &head[4..8] == b"moov" {
            if size > 256 << 20 {
                return Ok(vec![]);
            }
            let mut b = vec![0; (size - skip) as usize];
            f.read_exact(&mut b)?;
            break b;
        }
        at += size;
    };
    let track = text_track(f, &moov)?.unwrap_or_default();
    Ok(if track.is_empty() { chapter_list(&moov).unwrap_or_default() } else { track })
}

/// The list that Nero introduced. It holds at most 255 chapters.
fn chapter_list(moov: &[u8]) -> Option<Vec<Chapter>> {
    let b = find(moov, &[b"udta", b"chpl"])?;
    let mut b = b.get(if *b.first()? == 0 { 4 } else { 8 }..)?;
    let n = *b.first()?;
    b = &b[1..];
    let mut out = vec![];
    for _ in 0..n {
        let (start, len) = (be(b.get(..8)?), *b.get(8)? as usize);
        out.push(Chapter { start_ms: (start / 10_000) as i64, title: String::from_utf8_lossy(b.get(9..9 + len)?).into_owned() });
        b = &b[9 + len..];
    }
    Some(out)
}

/// The kind that Apple uses: a text track that the audio track points to.
fn text_track(f: &mut File, moov: &[u8]) -> io::Result<Option<Vec<Chapter>>> {
    let Some((scale, samples)) = text_samples(moov) else { return Ok(None) };
    let mut out = vec![];
    let mut time = 0u64;
    for (offset, size, duration) in samples {
        let mut b = vec![0; size.min(4096)];
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut b)?;
        let len = be(b.get(..2).unwrap_or_default()) as usize;
        let text = b.get(2..2 + len).unwrap_or_default();
        let utf16 = |from: fn([u8; 2]) -> u16| String::from_utf16_lossy(&text[2..].as_chunks().0.iter().map(|c| from(*c)).collect::<Vec<_>>());
        let title = match text {
            [0xfe, 0xff, ..] => utf16(u16::from_be_bytes),
            [0xff, 0xfe, ..] => utf16(u16::from_le_bytes),
            t => String::from_utf8_lossy(t).into_owned(),
        };
        out.push(Chapter { start_ms: (time as u128 * 1000 / scale as u128) as i64, title });
        time += duration;
    }
    Ok(Some(out))
}

/// Place in the file, size and duration.
type Sample = (u64, usize, u64);

/// Time scale and samples of the chapter track.
fn text_samples(moov: &[u8]) -> Option<(u64, Vec<Sample>)> {
    let traks = || boxes(moov).filter(|(n, _)| n == b"trak").map(|(_, c)| c);
    let id = traks().find_map(|t| find(t, &[b"tref", b"chap"])).map(|c| be(c.get(..4).unwrap_or_default()))?;
    let trak = traks().find(|t| {
        find(t, &[b"tkhd"]).is_some_and(|h| h.get(if h.first() == Some(&1) { 20..24 } else { 12..16 }).map(be) == Some(id))
    })?;
    let mdhd = find(trak, &[b"mdia", b"mdhd"])?;
    let scale = be(mdhd.get(if mdhd[0] == 1 { 20..24 } else { 12..16 })?).max(1);
    let stbl = find(trak, &[b"mdia", b"minf", b"stbl"])?;
    // Skips version, flags and the number of rows, which the length of the box already tells.
    let rows = |name: &[u8; 4], width: usize| find(stbl, &[name]).and_then(|b| b.get(8..)).map(|b| b.chunks_exact(width));
    let stsz = find(stbl, &[b"stsz"])?;
    let (same, n) = (be(stsz.get(4..8)?) as usize, be(stsz.get(8..12)?) as usize);
    let n = n.min(20_000);
    let sizes: Vec<usize> = if same > 0 { vec![same; n] } else { stsz[12..].as_chunks::<4>().0.iter().take(n).map(|b| be(b) as usize).collect() };
    let durations = rows(b"stts", 8)?.flat_map(|r| std::iter::repeat_n(be(&r[4..]), (be(&r[..4]) as usize).min(20_000)));
    let chunks: Vec<u64> = match rows(b"co64", 8) {
        Some(r) => r.map(be).collect(),
        None => rows(b"stco", 4)?.map(be).collect(),
    };
    let per_chunk: Vec<(u64, u64)> = rows(b"stsc", 12)?.map(|r| (be(&r[..4]), be(&r[4..8]))).collect();
    let mut offsets = Vec::with_capacity(sizes.len());
    'all: for (i, start) in chunks.iter().enumerate() {
        let count = per_chunk.iter().rfind(|(first, _)| *first <= i as u64 + 1).map_or(1, |(_, n)| *n);
        let mut at = *start;
        for _ in 0..count {
            let Some(size) = sizes.get(offsets.len()) else { break 'all };
            offsets.push(at);
            at += *size as u64;
        }
    }
    Some((scale, offsets.into_iter().zip(sizes).zip(durations).map(|((o, s), d)| (o, s, d)).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        [&(content.len() as u32 + 8).to_be_bytes(), &name[..], content].concat()
    }

    fn read(file: &[u8]) -> Vec<Chapter> {
        let path = std::env::temp_dir().join(format!("sonora-chapters-{}-{}.m4b", std::process::id(), file.len()));
        std::fs::write(&path, file).unwrap();
        let c = chapters(&path);
        std::fs::remove_file(path).unwrap();
        c
    }

    fn n(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    fn expected() -> Vec<Chapter> {
        vec![Chapter { start_ms: 0, title: "Opening".into() }, Chapter { start_ms: 61_500, title: "Chapter 2".into() }]
    }

    #[test]
    fn nero_list() {
        let mut c = vec![1, 0, 0, 0, 0, 0, 0, 0, 2];
        for (start, title) in [(0u64, "Opening"), (615_000_000, "")] {
            c.extend(start.to_be_bytes());
            c.push(title.len() as u8);
            c.extend(title.as_bytes());
        }
        let file = [boxed(b"ftyp", b"M4B "), boxed(b"moov", &boxed(b"udta", &boxed(b"chpl", &c)))].concat();
        assert_eq!(read(&file), expected());
        assert_eq!(read(&file[..file.len() - 6]), vec![]);
    }

    #[test]
    fn text_track() {
        // Two samples in one chunk, right after the header of `mdat` at offset 8.
        let mdat = boxed(b"mdat", b"\x00\x07Opening\x00\x00");
        let stbl = [
            boxed(b"stts", &n(&[0, 2, 1, 61_500, 1, 9_000])),
            boxed(b"stsz", &n(&[0, 0, 2, 9, 2])),
            boxed(b"stsc", &n(&[0, 1, 1, 2, 1])),
            boxed(b"stco", &n(&[0, 1, 8])),
        ]
        .concat();
        let mdia = [boxed(b"mdhd", &n(&[0, 0, 0, 1000, 70_500, 0])), boxed(b"minf", &boxed(b"stbl", &stbl))].concat();
        let text = [boxed(b"tkhd", &n(&[0, 0, 0, 2, 0])), boxed(b"mdia", &mdia)].concat();
        let sound = [boxed(b"tkhd", &n(&[0, 0, 0, 1, 0])), boxed(b"tref", &boxed(b"chap", &n(&[2])))].concat();
        let moov = boxed(b"moov", &[boxed(b"trak", &sound), boxed(b"trak", &text)].concat());
        assert_eq!(read(&[mdat, moov].concat()), expected());
    }
}
