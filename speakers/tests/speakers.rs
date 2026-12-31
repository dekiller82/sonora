//! Plays on pretend speakers in real time. The songs last a few seconds, so all tests run side by side.

mod fakes;

use fakes::upnp::Traits;
use fakes::{RATE, airplay, cast, expect, near, noise, song, until, upnp};
use sonora_speakers::{Event::*, Kind, Session, Speakers, Status};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

type Connected = (Speakers, Session, UnboundedReceiver<sonora_speakers::Event>);

async fn connect(address: &str, password: Option<&str>) -> Connected {
    let speakers = Speakers::without_search().await.unwrap();
    let id = speakers.add_address(address).await.unwrap().remove(0);
    let (session, events) = speakers.connect(&id, password).await.unwrap();
    (speakers, session, events)
}

const LONG: usize = RATE as usize * 5;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dlna_plays_songs_in_a_row_without_changing_them() {
    let fake = upnp::start(Traits { next: true, ..Default::default() }).await;
    let (_s, session, mut events) = connect(&format!("{}/desc.xml", fake.base), None).await;
    assert_eq!((session.speaker.kind, session.speaker.name.as_str(), session.speaker.gapless), (Kind::Dlna, "Den & Bar", true));
    let state = session.state();
    assert_eq!(state.borrow().volume, Some(0.3));
    let (a, b, c) = (noise(1, LONG), noise(2, LONG + 777), noise(3, LONG));
    session.play(song(1, &a, RATE, 16), 0);
    expect(&mut events, Started { media: 1 }).await;
    session.set_next(Some(song(3, &c, RATE, 16)));
    session.set_next(Some(song(2, &b, RATE, 24))); // the queue changed
    session.set_volume(0.55);
    expect(&mut events, Finished { media: 1 }).await;
    expect(&mut events, Started { media: 2 }).await;
    assert!(state.borrow().delivery.as_ref().is_some_and(|d| d.lossless));
    expect(&mut events, Finished { media: 2 }).await;
    assert_eq!(state.borrow().status, Status::Idle);
    assert_eq!(fake.volume().await, 55);
    let played = fake.played.lock().unwrap();
    assert_eq!(played.len(), 2);
    assert!(played[0].as_bits(16) == a && played[1].as_bits(24) == b);
    assert_eq!(played[0].mime, "audio/x-wav");
    assert_eq!(fake.log.lock().unwrap().iter().filter(|a| *a == "Play").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dlna_song_that_ends_between_two_questions_is_finished() {
    let fake = upnp::start(Traits { ends_unseen: true, ..Default::default() }).await;
    let (_s, session, mut events) = connect(&format!("{}/desc.xml", fake.base), None).await;
    session.play(song(1, &noise(1, LONG), RATE, 16), 0);
    expect(&mut events, Started { media: 1 }).await;
    expect(&mut events, Finished { media: 1 }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dlna_pauses_seeks_and_stops() {
    let fake = upnp::start(Traits::default()).await;
    let (_s, session, mut events) = connect(&format!("{}/desc.xml", fake.base), None).await;
    let mut state = session.state();
    let a = noise(1, RATE as usize * 60);
    session.play(song(1, &a, RATE, 16), 20_000);
    expect(&mut events, Started { media: 1 }).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    near(&state, 21_500, 900);
    session.pause();
    until(&mut state, Status::Paused).await;
    session.seek(40_000);
    session.resume();
    until(&mut state, Status::Playing).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    near(&state, 41_200, 1500);
    session.stop();
    until(&mut state, Status::Idle).await;
    drop(session);
    assert_eq!(events.recv().await, None);
    assert!(fake.log.lock().unwrap().iter().any(|a| a == "Stop"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dlna_falls_back_to_a_simpler_format() {
    // One device turns the file down at once. The other accepts it and then stops.
    for traits in [Traits { refuses: Some(".flac"), ..Default::default() }, Traits { max_rate: Some(48_000), ..Default::default() }] {
        let fake = upnp::start(traits).await;
        let (_s, session, mut events) = connect(&format!("{}/desc.xml", fake.base), None).await;
        let a = noise(1, 96_000 * 4);
        let mut m = song(1, &a, 96_000, 24);
        if traits.refuses.is_some() {
            m.audio.channels = 3; // cannot be passed on, so it becomes FLAC
        }
        session.play(m, 0);
        expect(&mut events, Started { media: 1 }).await;
        let d = session.state().borrow().delivery.clone().unwrap();
        assert_eq!((d.original, d.lossless, d.rate, d.bits), (false, false, 48_000, 16));
        // Without help from the device the next song starts when this one ends.
        session.set_next(Some(song(2, &a[..96_000 * 2 * 2], 96_000, 24)));
        expect(&mut events, Finished { media: 1 }).await;
        expect(&mut events, Started { media: 2 }).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sonos_uses_its_queue() {
    let fake = upnp::start(Traits { sonos: true, ..Default::default() }).await;
    let (speakers, session, mut events) = connect(&format!("{}/desc.xml", fake.base), None).await;
    assert_eq!((session.speaker.kind, session.speaker.name.as_str()), (Kind::Sonos, "Den"));
    assert_eq!(speakers.sonos_rooms().len(), 1);
    let (a, b, c) = (noise(1, LONG), noise(2, LONG), noise(3, LONG));
    session.play(song(1, &a, RATE, 24), 0);
    expect(&mut events, Started { media: 1 }).await;
    let d = session.state().borrow().delivery.clone().unwrap();
    assert_eq!((d.codec.as_str(), d.original, d.lossless), ("flac", false, true));
    session.set_next(Some(song(3, &c, RATE, 16)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    session.set_next(Some(song(2, &b, RATE, 16)));
    expect(&mut events, Finished { media: 1 }).await;
    expect(&mut events, Started { media: 2 }).await;
    expect(&mut events, Finished { media: 2 }).await;
    let played = fake.played.lock().unwrap();
    assert!(played.len() == 2 && played[0].as_bits(24) == a && played[1].as_bits(16) == b);
    assert_eq!(played[0].mime, "audio/flac");
    assert!(fake.log.lock().unwrap().iter().any(|a| a == "RemoveTrackFromQueue"));
}

async fn connect_cast(fake: &cast::Device) -> Connected {
    connect(&format!("cast://127.0.0.1:{}", fake.port), None).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cast_plays_a_queue() {
    let fake = cast::start(None, false).await;
    let (_s, session, mut events) = connect_cast(&fake).await;
    let mut state = session.state();
    let (a, b, c) = (noise(1, LONG), noise(2, LONG), noise(3, LONG));
    session.play(song(1, &a, RATE, 24), 0);
    expect(&mut events, Started { media: 1 }).await;
    assert!((state.borrow().volume.unwrap() - 0.4).abs() < 0.01);
    session.set_next(Some(song(3, &c, RATE, 16)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.set_next(Some(song(2, &b, RATE, 16)));
    session.pause();
    until(&mut state, Status::Paused).await;
    session.seek(3_000);
    session.resume();
    until(&mut state, Status::Playing).await;
    near(&state, 3_000, 400);
    expect(&mut events, Finished { media: 1 }).await;
    expect(&mut events, Started { media: 2 }).await;
    expect(&mut events, Finished { media: 2 }).await;
    {
        let played = fake.played.lock().unwrap();
        assert!(played.len() == 2 && played[0].as_bits(24) == a && played[1].as_bits(16) == b);
        assert_eq!((played[0].mime.as_str(), played[1].mime.as_str()), ("audio/flac", "audio/wav"));
    }
    // The player stays open, so a new song needs no new launch.
    session.play(song(4, &a, RATE, 16), 2_000);
    expect(&mut events, Started { media: 4 }).await;
    near(&state, 2_000, 400);
    assert_eq!(fake.log.lock().unwrap().iter().filter(|l| *l == "LAUNCH").count(), 1);
    fake.take_over.notify_one();
    expect(&mut events, Stopped { media: 4 }).await;
}

#[tokio::test]
async fn cast_copes_with_short_reports_and_other_senders() {
    let fake = cast::start(None, true).await;
    let (_s, session, mut events) = connect_cast(&fake).await;
    let (a, b, c) = (noise(1, LONG), noise(2, LONG), noise(3, LONG));
    session.play(song(1, &a, RATE, 16), 0);
    // Replaced at once, before the device has told the number of the first choice.
    session.set_next(Some(song(3, &c, RATE, 16)));
    expect(&mut events, Started { media: 1 }).await;
    session.set_next(Some(song(2, &b, RATE, 16)));
    expect(&mut events, Finished { media: 1 }).await;
    expect(&mut events, Started { media: 2 }).await;
    assert_eq!(fake.log.lock().unwrap().iter().filter(|l| *l == "QUEUE_LOAD").count(), 1, "the queue went on by itself");
    // Commands reach the new media session.
    let mut state = session.state();
    session.pause();
    until(&mut state, Status::Paused).await;
    session.resume();
    until(&mut state, Status::Playing).await;
    fake.intrude.notify_one();
    expect(&mut events, Stopped { media: 2 }).await;
    assert!(fake.played.lock().unwrap()[0].as_bits(16) == a);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cast_falls_back_and_then_gives_up() {
    let fake = cast::start(Some(48_000), false).await;
    let (_s, session, mut events) = connect_cast(&fake).await;
    session.play(song(1, &noise(1, 96_000 * 2), 96_000, 24), 0);
    expect(&mut events, Started { media: 1 }).await;
    assert_eq!(session.state().borrow().delivery.as_ref().unwrap().rate, 48_000);
    let fake = cast::start(Some(8_000), false).await;
    let (_s, session, mut events) = connect_cast(&fake).await;
    session.play(song(1, &noise(1, 9600), 96_000, 24), 0);
    assert!(matches!(events.recv().await, Some(Failed { media: 1, .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn airplay_sends_one_unbroken_stream() {
    let fake = airplay::start(false, 300).await;
    let (_s, session, mut events) = connect(&format!("raop://127.0.0.1:{}", fake.port), None).await;
    let (a, b) = (noise(1, RATE as usize * 3 + 123), noise(2, RATE as usize * 2));
    let mut state = session.state();
    session.play(song(1, &a, RATE, 16), 0);
    expect(&mut events, Started { media: 1 }).await;
    near(&state, 0, 100);
    session.set_next(Some(song(2, &b, RATE, 16)));
    expect(&mut events, Finished { media: 1 }).await;
    expect(&mut events, Started { media: 2 }).await;
    expect(&mut events, Finished { media: 2 }).await;
    let heard = fake.heard();
    let first = a.iter().position(|s| *s != 0).unwrap() / 2 * 2;
    let sent = [&a[first..], &b].concat();
    assert!(heard.len() >= sent.len() && heard[..sent.len()] == sent[..]);
    assert!(heard[sent.len()..].iter().all(|s| *s == 0));
    assert_eq!(*fake.resent.lock().unwrap(), 1);

    session.play(song(3, &noise(3, RATE as usize * 60), RATE, 16), 30_000);
    expect(&mut events, Started { media: 3 }).await;
    near(&state, 30_000, 100);
    session.pause();
    until(&mut state, Status::Paused).await;
    session.set_volume(0.5);
    session.seek(10_000);
    session.resume();
    until(&mut state, Status::Playing).await;
    near(&state, 10_000, 100);
    let log = fake.log.lock().unwrap().clone();
    assert!(log.contains(&"SET_PARAMETER volume: -15.000000".into()) && log.contains(&"FLUSH".into()), "{log:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn airplay_asks_for_a_password() {
    let fake = airplay::start(true, 0).await;
    let speakers = Speakers::without_search().await.unwrap();
    let id = speakers.add_address(&format!("raop://127.0.0.1:{}?pw=true", fake.port)).await.unwrap().remove(0);
    assert!(speakers.connect(&id, None).await.is_err());
    assert!(speakers.connect(&id, Some("geheim")).await.is_ok());
}
