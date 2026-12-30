//! Reads podcast feeds (RSS 2.0 with the iTunes additions), including the untidy ones.

use anyhow::{Context, Result, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Default)]
pub struct Feed {
    pub title: String,
    pub author: String,
    pub description: String,
    pub link: String,
    pub image: String,
    pub categories: Vec<String>,
    pub explicit: bool,
    pub items: Vec<Item>,
}

#[derive(Debug, Default)]
pub struct Item {
    pub guid: String,
    pub title: String,
    pub description: String,
    /// Milliseconds since 1970, or 0 when the feed does not say.
    pub published: i64,
    pub duration_ms: i64,
    pub url: String,
    pub ext: String,
    pub season: i64,
    pub number: i64,
    /// full, trailer or bonus
    pub kind: String,
    pub explicit: bool,
}

pub fn parse(bytes: &[u8]) -> Result<Feed> {
    let text = decode(bytes);
    let mut r = Reader::from_str(&text);
    let c = r.config_mut();
    c.check_end_names = false;
    c.allow_unmatched_ends = true;
    c.allow_dangling_amp = true;
    let (mut feed, mut item): (Feed, Option<Item>) = Default::default();
    let mut path: Vec<String> = vec![];
    let mut text = String::new();
    let mut is_rss = false;
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_owned();
                match name.as_str() {
                    "channel" => is_rss = true,
                    "item" => item = Some(Item::default()),
                    _ => attributes(&name, &path, &e, &mut feed, item.as_mut()),
                }
                path.push(name);
                text.clear();
            }
            Ok(Event::Empty(e)) => attributes(e.name().as_ref(), &path, &e, &mut feed, item.as_mut()),
            Ok(Event::Text(t)) => text.push_str(&t),
            Ok(Event::CData(t)) => text.push_str(&t),
            Ok(Event::GeneralRef(e)) => push_entity(&mut text, &e),
            Ok(Event::End(e)) => {
                let name = e.name().as_ref().to_owned();
                // Skip back over elements that were never closed.
                let Some(at) = path.iter().rposition(|p| *p == name) else { continue };
                path.truncate(at);
                if name == "item" {
                    feed.items.extend(item.take().filter(|i| !i.url.is_empty() && !i.ext.is_empty()).map(finish));
                } else {
                    let value = text.trim();
                    match (path.last().map(String::as_str), item.as_mut()) {
                        (Some("item"), Some(i)) => item_field(&name, value, i),
                        (Some("channel"), None) => channel_field(&name, value, &mut feed),
                        (Some("image"), None) if name == "url" && feed.image.is_empty() => feed.image = value.to_owned(),
                        _ => {}
                    }
                }
                text.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) if feed.items.is_empty() => return Err(e).context("the feed is damaged"),
            Err(_) => break, // keep what came before the damage
            Ok(_) => {}
        }
    }
    if !is_rss {
        bail!("not a podcast feed");
    }
    feed.title = plain(&feed.title);
    feed.author = plain(&feed.author);
    feed.description = plain(&feed.description);
    Ok(feed)
}

/// Feeds are UTF-8 with few exceptions, and those name their encoding in the first line.
fn decode(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{feff}').into();
    }
    let first = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
    let label = first.split_once("encoding=").and_then(|(_, r)| r[1..].split(['"', '\'']).next()).unwrap_or("utf-8").to_owned();
    encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8).decode(bytes).0
}

fn attributes(name: &str, path: &[String], e: &BytesStart, feed: &mut Feed, item: Option<&mut Item>) {
    let get = |key: &str| -> String {
        let a = e.attributes().with_checks(false).flatten().find(|a| a.key.as_ref() == key);
        a.map(|a| entities(&a.value).trim().to_owned()).unwrap_or_default()
    };
    match (name, item) {
        ("enclosure", Some(i)) if i.url.is_empty() => {
            i.url = get("url");
            i.ext = extension(&get("type"), &i.url);
        }
        ("itunes:image", None) if path.last().is_some_and(|p| p == "channel") => feed.image = get("href"),
        ("itunes:category", None) => {
            let c = get("text");
            if !c.is_empty() && !feed.categories.contains(&c) {
                feed.categories.push(c);
            }
        }
        _ => {}
    }
}

fn channel_field(name: &str, v: &str, f: &mut Feed) {
    match name {
        "title" => f.title = v.to_owned(),
        "itunes:author" => f.author = v.to_owned(),
        "description" => f.description = v.to_owned(),
        "itunes:summary" if f.description.is_empty() => f.description = v.to_owned(),
        "link" if !v.is_empty() => f.link = v.to_owned(),
        "itunes:explicit" => f.explicit = yes(v),
        _ => {}
    }
}

fn item_field(name: &str, v: &str, i: &mut Item) {
    match name {
        "guid" => i.guid = v.to_owned(),
        "title" => i.title = v.to_owned(),
        "itunes:title" if i.title.is_empty() => i.title = v.to_owned(),
        // The longest text is the one with the show notes.
        "description" | "content:encoded" | "itunes:summary" if v.len() > i.description.len() => i.description = v.to_owned(),
        "pubDate" => i.published = date(v).unwrap_or(0),
        "itunes:duration" => i.duration_ms = duration(v),
        "itunes:season" => i.season = v.parse().unwrap_or(0),
        "itunes:episode" => i.number = v.parse().unwrap_or(0),
        "itunes:episodeType" => i.kind = v.to_lowercase(),
        "itunes:explicit" => i.explicit = yes(v),
        _ => {}
    }
}

fn finish(mut i: Item) -> Item {
    i.title = plain(&i.title);
    i.description = plain(&i.description);
    if i.guid.is_empty() {
        i.guid = i.url.clone();
    }
    if !["trailer", "bonus"].contains(&i.kind.as_str()) {
        i.kind = "full".into();
    }
    i
}

fn yes(v: &str) -> bool {
    matches!(v.to_lowercase().as_str(), "yes" | "true" | "explicit")
}

/// The file type, or nothing for enclosures that hold no sound, such as PDF files.
fn extension(mime: &str, url: &str) -> String {
    let mime = mime.split(';').next().unwrap_or_default().trim().to_lowercase();
    let known = match mime.as_str() {
        "audio/mpeg" | "audio/mp3" | "audio/x-mp3" | "audio/mpeg3" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" | "video/mp4" | "video/x-m4v" | "video/quicktime" => "m4a",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let ext = path.rsplit('/').next().and_then(|f| f.rsplit_once('.')).map_or(String::new(), |(_, e)| e.to_lowercase());
    match ext.as_str() {
        e if sonora_media::EXTENSIONS.contains(&e) => ext,
        "mp4" | "m4v" => "m4a".into(),
        _ if mime.starts_with("audio/") => "mp3".into(),
        _ => String::new(),
    }
}

/// "3725", "62:05" and "1:02:05" are all in use.
fn duration(v: &str) -> i64 {
    let mut s = 0.0;
    for part in v.trim().split(':') {
        let Ok(n) = part.trim().parse::<f64>() else { return 0 };
        s = s * 60.0 + n;
    }
    if s.is_finite() && (0.0..1e7).contains(&s) { (s * 1000.0) as i64 } else { 0 }
}

/// Chapters written in the notes: at least three lines that begin with a time, in order.
pub fn chapters(notes: &str, duration_ms: i64) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = vec![];
    for line in notes.lines() {
        let line = line.trim_start_matches(|c: char| c.is_whitespace() || "•-–*([".contains(c));
        let end = line.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(line.len());
        let (time, title) = line.split_at(end);
        let title = title.trim_start_matches(|c: char| c.is_whitespace() || "-–—:|)].".contains(c)).trim();
        if !(4..=8).contains(&time.len()) || !time.contains(':') || title.is_empty() {
            continue;
        }
        let at = duration(time);
        if out.last().is_some_and(|(last, _)| at <= *last) || (duration_ms > 0 && at >= duration_ms) {
            return vec![];
        }
        out.push((at, title.chars().take(200).collect()));
    }
    if out.len() < 3 { vec![] } else { out }
}

fn date(v: &str) -> Option<i64> {
    // The day name is often wrong or in another language, and is not needed.
    let v = v.split_once(',').map_or(v, |(_, rest)| rest).trim();
    let v = v.split_whitespace().collect::<Vec<_>>().join(" ").replace("Sept ", "Sep ");
    chrono::DateTime::parse_from_rfc2822(&v)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(&v))
        .ok()
        .map(|d| d.timestamp_millis().max(0))
}

fn push_entity(out: &mut String, name: &str) {
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "rsquo" | "lsquo" => '\'',
        "ldquo" | "rdquo" => '"',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "bull" => '•',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "euro" => '€',
        "eacute" => 'é',
        "egrave" => 'è',
        "uuml" => 'ü',
        "ouml" => 'ö',
        "auml" => 'ä',
        "szlig" => 'ß',
        _ => {
            let n = name.strip_prefix('#').and_then(|n| match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => n.parse().ok(),
            });
            match n.and_then(char::from_u32) {
                Some('\u{a0}') => ' ',
                Some(c) => c,
                None => {
                    out.push('&');
                    out.push_str(name);
                    ';'
                }
            }
        }
    };
    out.push(c);
}

fn entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        match rest.find(';').filter(|e| *e > 0 && *e < 12 && rest[..*e].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#')) {
            Some(e) => {
                push_entity(&mut out, &rest[..e]);
                rest = &rest[e + 1..];
            }
            None => out.push('&'),
        }
    }
    out + rest
}

/// Turns HTML into plain text with line breaks. The app never shows HTML from a feed.
pub fn plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut href = String::new();
    let mut link_from = 0;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let is_tag = rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let Some(end) = rest.find('>').filter(|_| is_tag) else {
            out.push('<');
            rest = &rest[1..];
            continue;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let name: String = tag.chars().take_while(|c| !c.is_whitespace()).collect::<String>().trim_end_matches('/').to_lowercase();
        match name.as_str() {
            "br" | "/li" | "/tr" => out.push('\n'),
            "p" | "/p" | "div" | "/div" | "ul" | "/ul" | "ol" | "/ol" | "h1" | "h2" | "h3" | "h4" | "/h1" | "/h2" | "/h3" | "/h4" => {
                if !out.ends_with("\n\n") {
                    out.push('\n');
                }
            }
            "li" => out.push_str("• "),
            "a" => {
                let after = tag.split_once("href=").map_or("", |(_, a)| a);
                let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
                href = quote.and_then(|q| after[1..].split(q).next()).unwrap_or_default().to_owned();
                link_from = out.len();
            }
            // Keep the address when the text does not show it.
            "/a" if href.starts_with("http") => {
                let shown = out.get(link_from..).unwrap_or_default().trim().to_owned();
                let bare = |s: &str| s.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_end_matches('/').to_owned();
                if bare(&shown) != bare(&href) {
                    out.push_str(&format!(" ({href})"));
                }
                href.clear();
            }
            "script" | "style" => rest = rest.find("</").map_or("", |e| &rest[e..]),
            _ => {}
        }
    }
    out.push_str(rest);
    let text = entities(&out);
    let mut lines: Vec<String> = vec![];
    for l in text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")) {
        if !l.is_empty() || lines.last().is_some_and(|p| !p.is_empty()) {
            lines.push(l);
        }
    }
    lines.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0"?><rss xmlns:itunes="x"><channel>
      <title>Night &amp; Day</title><link>https://example.com</link><itunes:author>Ada</itunes:author>
      <image><url>https://example.com/small.png</url><title>Other title</title></image><itunes:image href="https://example.com/a.png?x=1&amp;y=2"/>
      <itunes:category text="Society &amp; Culture"><itunes:category text="Documentary"/></itunes:category>
      <description><![CDATA[<p>About <b>nights</b></p>]]></description>
      <item><title>One &#8211; first</title><guid>g1</guid><pubDate>Xyz, 02 Jan 2026 10:00:00 GMT</pubDate><itunes:duration>1:02:05</itunes:duration>
        <description>short</description><content:encoded><![CDATA[<p>Hi&nbsp;there</p><ul><li>00:10 Start</li><li><a href="https://e.com/x">site</a></li></ul>]]></content:encoded>
        <enclosure url="https://example.com/1.mp3?a=1&amp;b=2" type="audio/mpeg" length="0"/><itunes:episode>7</itunes:episode></item>
      <item><title>Paper</title><enclosure url="https://example.com/p.pdf" type="application/pdf"/></item>
      <item><title>Two</title><enclosure url="https://example.com/2.m4a" type=""/><itunes:episodeType>Trailer</itunes:episodeType></item>
    </channel></rss>"#;

    #[test]
    fn reads_a_feed() {
        let f = parse(FEED.as_bytes()).unwrap();
        assert_eq!((f.title.as_str(), f.author.as_str(), f.description.as_str()), ("Night & Day", "Ada", "About nights"));
        assert_eq!(f.image, "https://example.com/a.png?x=1&y=2");
        assert_eq!(f.categories, ["Society & Culture", "Documentary"]);
        assert_eq!(f.items.len(), 2);
        let i = &f.items[0];
        assert_eq!((i.title.as_str(), i.guid.as_str(), i.url.as_str()), ("One – first", "g1", "https://example.com/1.mp3?a=1&b=2"));
        assert_eq!((i.published, i.duration_ms, i.number, i.ext.as_str()), (1767348000000, 3725000, 7, "mp3"));
        assert_eq!(i.description, "Hi there\n\n• 00:10 Start\n• site (https://e.com/x)");
        let i = &f.items[1];
        assert_eq!((i.guid.as_str(), i.ext.as_str(), i.kind.as_str()), ("https://example.com/2.m4a", "m4a", "trailer"));
    }

    #[test]
    fn keeps_what_comes_before_damage_and_refuses_web_pages() {
        let cut = FEED.find("<item><title>Two").unwrap();
        assert_eq!(parse(&FEED.as_bytes()[..cut + 20]).unwrap().items.len(), 1);
        assert!(parse(b"<html><body>Hello</body></html>").is_err());
    }

    #[test]
    fn chapters_from_notes() {
        let notes = "Hello\n00:00 Intro\n• (12:30) - The guest\n1:02:03 Goodbye\nCall us";
        let found = chapters(notes, 4_000_000);
        assert_eq!(found, [(0, "Intro".into()), (750_000, "The guest".into()), (3_723_000, "Goodbye".into())]);
        assert!(chapters(notes, 3_000_000).is_empty(), "times beyond the end are not chapters");
        assert!(chapters("10:00 Doors open\n12:00 Lunch", 0).is_empty());
    }

    #[test]
    fn odd_values() {
        assert_eq!((duration("90"), duration("02:30"), duration("soon")), (90_000, 150_000, 0));
        assert_eq!(plain("1 < 2 &amp; R&D <br/>x"), "1 < 2 & R&D\nx");
    }
}
