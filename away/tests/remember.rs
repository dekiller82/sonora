//! Finds a server with and without notes, over a public network that only exists on this computer.

use sonora_away::{Door, Guests, Host, Last, Peer, Spot};
use sonora_trust::{Identity, Pin};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Seen {
    here: Option<Spot>,
    know: HashMap<Door, String>,
    forgot: usize,
}

struct Home {
    door: Door,
    knock: Arc<Mutex<Door>>,
    seen: Arc<Mutex<Seen>>,
}

impl Host for Home {
    fn guests(&mut self) -> Guests {
        let know = self.seen.lock().unwrap().know.clone();
        // The device comes in when it knows the server already, so that there never was a note for it.
        let doors = if know.is_empty() && self.seen.lock().unwrap().forgot == 0 { vec![] } else { vec![self.door] };
        Guests { doors, knock: *self.knock.lock().unwrap(), know }
    }
    fn status(&mut self, _: bool, here: Option<&Spot>) {
        self.seen.lock().unwrap().here = here.cloned();
    }
    fn keep(&mut self, _: Last) {}
    fn forgot(&mut self, door: Door) {
        let mut s = self.seen.lock().unwrap();
        s.know.remove(&door);
        s.forgot += 1;
    }
}

struct Net {
    _nodes: mainline::Testnet,
    start: Vec<String>,
    door: Door,
    pin: Pin,
    knock: Arc<Mutex<Door>>,
    seen: Arc<Mutex<Seen>>,
}

impl Net {
    /// A server, and a device that knows where it is.
    async fn new() -> (Self, Spot) {
        let nodes = tokio::task::spawn_blocking(|| mainline::Testnet::builder(10).build().unwrap()).await.unwrap();
        let start = vec![nodes.bootstrap[0].clone()];
        let (id, door) = (Identity::new().unwrap(), Door(rand::random()));
        let (knock, seen) = (Arc::new(Mutex::new(Door(rand::random()))), Arc::new(Mutex::new(Seen::default())));
        let net = Self { start: start.clone(), _nodes: nodes, door, pin: id.pin(), knock: knock.clone(), seen: seen.clone() };
        let server = Peer::new(Some(&id), &start, None).unwrap();
        let visits = server.endpoint.clone();
        tokio::spawn(async move {
            while let Some(c) = visits.accept().await {
                tokio::spawn(async move {
                    let c = c.await?;
                    Peer::greet(&c, |d| (d == door).then_some(())).await?;
                    c.closed().await;
                    anyhow::Ok(())
                });
            }
        });
        tokio::spawn(async move { server.serve(&mut Home { door, knock, seen }).await });
        let here = loop {
            if let Some(h) = net.seen.lock().unwrap().here.clone() { break h }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        net.seen.lock().unwrap().know.insert(door, here.id());
        tokio::time::sleep(Duration::from_secs(7)).await; // two rounds of the server
        (net, here)
    }

    async fn connect(&self, known: Option<Spot>, secs: u64) -> Option<anyhow::Result<()>> {
        let app = Peer::new(None, &self.start, None).unwrap();
        let c = app.connect(&self.door, self.pin, known, |_| {});
        tokio::time::timeout(Duration::from_secs(secs), c).await.ok().map(|r| r.map(drop))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_remembers_needs_no_note() {
    let (net, here) = Net::new().await;
    assert!(net.connect(None, 8).await.is_none(), "there was a note");
    net.connect(Some(here), 20).await.expect("in time").unwrap();
    assert_eq!(net.seen.lock().unwrap().forgot, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_memory_brings_the_note_back() {
    let (net, mut here) = Net::new().await;
    here.at.iter_mut().for_each(|a| a.set_port(9));
    net.connect(Some(here), 40).await.expect("in time").unwrap();
    assert!(net.seen.lock().unwrap().forgot > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_meeting_place_is_announced() {
    let (net, here) = Net::new().await;
    // As when another device was removed while this one was away.
    *net.knock.lock().unwrap() = Door(rand::random());
    net.connect(Some(here), 40).await.expect("in time").unwrap();
}
