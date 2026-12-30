//! Checks that the sound device plays in real time: `cargo run --example clock -- 96000`
use ringbuf::traits::{Observer, Producer};
use sonora_core::output::{Shared, open_device};
use std::sync::{Arc, atomic::Ordering::Relaxed};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let rate = std::env::args().nth(1).and_then(|r| r.parse().ok()).unwrap_or(44100);
    let shared = Arc::new(Shared::default());
    shared.volume.store(1f32.to_bits(), Relaxed);
    let (mut ring, out) = open_device(None, rate, shared.clone())?;
    out.set_running(true);
    let start = Instant::now();
    let mut n = 0;
    while start.elapsed() < Duration::from_secs(12) {
        n += 1;
        if n % 12 == 0 {
            println!("{:.2} s: played {:.2} s", start.elapsed().as_secs_f64(), shared.played.load(Relaxed) as f64 / out.rate() as f64);
        }
        let room = ring.vacant_len();
        ring.push_slice(&vec![0.0; room]);
        std::thread::sleep(Duration::from_millis(40));
    }
    println!("device rate {}, played {:.2} s in {:.2} s", out.rate(), shared.played.load(Relaxed) as f64 / out.rate() as f64, start.elapsed().as_secs_f64());
    Ok(())
}
