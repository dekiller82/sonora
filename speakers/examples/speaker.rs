//! Lists the speakers in the home, or plays files on one of them.
//!
//! ```sh
//! cargo run -p sonora-speakers --example speaker
//! cargo run -p sonora-speakers --example speaker -- "Living room" first.flac second.flac
//! ```
//! The speaker is a name, an IP address or the address of a UPnP description.
//! While it plays, type p to pause, r to resume, s and a number to seek to a second, v and a percentage
//! for the volume, and q to stop.

use sonora_speakers::{Audio, Event, Media, Speakers};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

fn media(id: u64, path: &str) -> anyhow::Result<Media> {
    let ext = Path::new(path).extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let dec = sonora_media::Decoder::open(Box::new(std::fs::File::open(path)?), &ext)?;
    let codec = match ext.as_str() {
        "wav" | "aif" | "aiff" => "pcm",
        "m4a" | "m4b" => "aac",
        "ogg" | "oga" => "vorbis",
        e => e,
    };
    let lossless = matches!(codec, "flac" | "pcm");
    let audio = Audio {
        codec: codec.into(),
        rate: dec.rate,
        // Enough for this tool. The app knows the exact depth from the server.
        bits: if lossless { std::env::var("BITS").map_or(16, |b| b.parse().unwrap_or(16)) } else { 0 },
        channels: dec.channels as u32,
        duration_ms: dec.frames().map_or(0, |f| (f * 1000 / dec.rate as u64) as i64),
        lossless,
        ext,
    };
    let title = Path::new(path).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    Ok(Media::file(id, &title, audio, path.into()))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let speakers = Speakers::start().await?;
    let Some(name) = args.first() else {
        tokio::time::sleep(Duration::from_secs(6)).await;
        for s in speakers.list() {
            println!("{:<30} {:?} {} {}", s.name, s.kind, s.address, s.model);
            println!("    {}{}{}", s.id, if s.preferred { "" } else { "  (also found in a better way)" }, if s.gapless { "  gapless" } else { "" });
            for l in &s.limits {
                println!("    {} up to {} Hz{}", l.codec, l.max_rate, if l.max_bits > 0 { format!(", {} bits", l.max_bits) } else { String::new() });
            }
        }
        return Ok(());
    };
    let id = if name.starts_with("http://") || name.parse::<std::net::IpAddr>().is_ok() {
        speakers.add_address(name).await?.remove(0)
    } else {
        let mut list = speakers.watch();
        let found = list.wait_for(|l| l.iter().any(|s| s.name == *name || s.id == *name));
        let list = tokio::time::timeout(Duration::from_secs(12), found).await.map_err(|_| anyhow::anyhow!("no speaker called {name}"))??;
        list.iter().find(|s| s.name == *name || s.id == *name).unwrap().id.clone()
    };
    let (session, mut events) = speakers.connect(&id, std::env::var("PASSWORD").ok().as_deref()).await?;
    let songs: Vec<Media> = args[1..].iter().enumerate().map(|(i, p)| media(i as u64, p)).collect::<anyhow::Result<_>>()?;
    for s in &songs {
        println!("{}: {:?}", s.title, session.speaker.delivery(&s.audio));
    }
    let Some(first) = songs.first() else { return Ok(()) };
    session.play(first.clone(), 0);
    let state = session.state();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut typing = true;
    let t = std::time::Instant::now();
    let mut show = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            Some(e) = events.recv() => {
                println!("[{:.2}] {e:?}", t.elapsed().as_secs_f32());
                match e {
                    Event::Started { media } => session.set_next(songs.get(media as usize + 1).cloned()),
                    Event::Finished { media } if media as usize + 1 < songs.len() => {}
                    _ => return Ok(()),
                }
            }
            line = lines.next_line(), if typing => match line?.as_deref().map(str::trim) {
                Some("p") => session.pause(),
                Some("r") => session.resume(),
                Some("q") => return Ok(()),
                Some(l) if l.starts_with('s') => session.seek(l[1..].trim().parse::<f64>().unwrap_or(0.0) as i64 * 1000),
                Some(l) if l.starts_with('v') => session.set_volume(l[1..].trim().parse::<f32>().unwrap_or(30.0) / 100.0),
                Some(_) => {}
                None => typing = false,
            },
            _ = show.tick() => {
                let s = state.borrow().clone();
                println!("[{:.2}] {:?} {:.1} s, volume {:?}", t.elapsed().as_secs_f32(), s.status, s.position_ms() as f64 / 1000.0, s.volume);
            }
        }
    }
}
