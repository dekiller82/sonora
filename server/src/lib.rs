//! The server without its start: `sonora-server` runs it in a terminal or as a service, `sonora-tray` with an icon.

mod api;
pub mod away;
mod backup;
mod calm;
mod cue;
mod db;
mod door;
mod feed;
pub mod hub;
mod invite;
mod logins;
mod lookup;
mod network;
mod podcasts;
pub mod scan;
mod small;
mod tempo;
mod unused;
pub mod update;

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct App {
    pub dir: PathBuf,
    pub port: u16,
    pub db: db::Db,
    pub hub: hub::Hub,
    pub scan_tx: Sender<scan::Msg>,
    pub scan_status: Mutex<scan::Status>,
    pub wave_lock: Mutex<()>,
    pub measuring: scan::Measuring,
    /// How long songs are to the sample, with the time of the file, for small copies.
    pub lengths: Mutex<HashMap<String, (i64, sonora_media::small::Length)>>,
    pub cues: Mutex<cue::Known>,
    pub link_key: [u8; 32],
    pub identity: sonora_trust::Identity,
    pub logins: logins::Logins,
    pub away: away::Away,
    pub invites: invite::Invites,
    pub lookup: lookup::Lookup,
    pub updates: update::Updates,
    pub backup: backup::Turn,
    pub podcasts: podcasts::Podcasts,
}

impl App {
    /// Whether nobody has an account yet, so the setup page is next.
    pub fn is_new(&self) -> bool {
        self.db.lock().query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0)).unwrap_or(false)
    }

    /// The receiver goes to the scanner.
    pub fn new(dir: PathBuf, port: u16, sites: lookup::Sites) -> Result<(Arc<Self>, Receiver<scan::Msg>)> {
        let (scan_tx, scan_rx) = std::sync::mpsc::channel();
        backup::apply(&dir)?;
        let db = db::Db::open(&dir.join("sonora.db"))?;
        // Before this server had a key, sign-ins crossed the network where others could read them, so they end here.
        let first = !dir.join("server.key").exists();
        let identity = sonora_trust::Identity::load(&dir.join("server.key"))?;
        if first {
            db.lock().execute("DELETE FROM sessions", [])?;
        }
        let app = Self {
            podcasts: podcasts::Podcasts::new(&dir, &db)?,
            db,
            link_key: secret(&dir, "link.key")?,
            identity,
            lookup: lookup::Lookup::new(sites)?,
            away: Default::default(),
            invites: Default::default(),
            dir,
            port,
            hub: Default::default(),
            scan_tx,
            scan_status: Default::default(),
            wave_lock: Default::default(),
            measuring: Default::default(),
            lengths: Default::default(),
            cues: Default::default(),
            logins: Default::default(),
            updates: Default::default(),
            backup: Default::default(),
        };
        Ok((Arc::new(app), scan_rx))
    }
}

/// Where the server listens unless told otherwise.
pub const LISTEN: &str = "0.0.0.0:4747";

/// How a program runs the server.
pub struct Options {
    /// Folder for the database and artwork
    pub data: PathBuf,
    pub listen: SocketAddr,
    /// Name of the running program in the downloads, so that an update replaces it with its own successor.
    pub program: &'static str,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn random_hex(bytes: usize) -> String {
    hex::encode(&rand::random::<[u8; 32]>()[..bytes])
}

/// Reads a private key from the data folder, making it on the first run.
pub fn secret(dir: &std::path::Path, name: &str) -> Result<[u8; 32]> {
    let path = dir.join(name);
    if let Ok(b) = std::fs::read(&path) {
        return b.try_into().map_err(|_| anyhow::anyhow!("{} is damaged", path.display()));
    }
    let key: [u8; 32] = rand::random();
    scan::write_atomic(&path, &key).with_context(|| format!("write {}", path.display()))?;
    Ok(key)
}

/// What happens after the server has let go of its port.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Next {
    #[default]
    Stop,
    /// Start again, as the new version.
    Updated,
    /// Start again, with the data of a backup.
    Restored,
}

/// Writes what the server reports to a terminal or a file.
pub fn log_to<W>(to: W, colors: bool)
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(tracing::Level::ERROR)
        .with_target("sonora_server", tracing::Level::INFO)
        .with_target("sonora_tray", tracing::Level::INFO)
        .with_target("sonora_away", tracing::Level::INFO);
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_ansi(colors).with_writer(to)).with(filter).init();
}

/// Runs the server until `stop` or Ctrl+C. Returns whether it should start again.
/// `ready` gets the server as soon as it listens.
pub fn run(options: Options, stop: impl Future<Output = ()>, ready: impl FnOnce(&Arc<App>)) -> Result<Next> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(serve(options, stop, ready));
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    result
}

async fn serve(args: Options, stop_asked: impl Future<Output = ()>, ready: impl FnOnce(&Arc<App>)) -> Result<Next> {
    let _ = update::PROGRAM.set(args.program);
    std::fs::create_dir_all(args.data.join("art")).with_context(|| format!("create {}", args.data.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&args.data, std::fs::Permissions::from_mode(0o700))?;
    }
    let listener =
        tokio::net::TcpListener::bind(args.listen).await.with_context(|| format!("cannot listen on {}", args.listen))?;
    let port = listener.local_addr()?.port();
    let elsewhere = !listener.local_addr()?.ip().is_loopback();
    // Earlier test versions kept small copies here.
    let _ = std::fs::remove_dir_all(args.data.join("small"));
    let (app, scan_rx) = App::new(args.data, port, Default::default())?;
    if app.db.setting("server_id").is_none() {
        app.db.set_setting("server_id", &random_hex(8))?;
    }
    let scanner = app.clone();
    scan::drop_old_waves(&app)?;
    std::thread::Builder::new().name("scanner".into()).spawn(move || scan::run(scanner, scan_rx))?;
    tokio::spawn(lookup::run(app.clone()));
    tokio::spawn(podcasts::run(app.clone()));
    tokio::spawn(unused::run(app.clone()));
    if elsewhere {
        tokio::spawn(network::answer(app.clone()));
    }
    tracing::info!("Sonora {} is ready: open http://localhost:{port} to set it up", env!("CARGO_PKG_VERSION"));
    tracing::info!("Security code of this server: {}", app.identity.pin().code());
    ready(&app);
    tokio::spawn(update::run(app.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let service = api::router(app.clone()).into_make_service_with_connect_info::<door::Peer>();
    let door = door::Door::new(listener, app.identity.server()?, app.clone())?;
    db::keep_migration();
    let server = axum::serve(door, service).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut server = tokio::spawn(async move { server.await });
    tokio::select! {
        r = &mut server => {
            r??;
            return Ok(Next::Stop);
        }
        _ = tokio::signal::ctrl_c() => {}
        _ = stop_asked => {}
        _ = app.updates.ready() => {}
    }
    let _ = stop.send(());
    // Apps keep a live link open, so waiting for every connection to end could take forever.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), &mut server).await;
    server.abort();
    away::close(&app);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await; // until that is sent
    Ok(app.updates.next())
}
