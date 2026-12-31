mod api;
mod away;
mod backup;
mod db;
mod door;
mod feed;
mod hub;
mod invite;
mod lookup;
mod network;
mod podcasts;
mod scan;
mod small;
mod update;

use anyhow::{Context, Result};
use clap::Parser;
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
    pub small_turn: tokio::sync::Mutex<()>,
    pub link_key: [u8; 32],
    pub identity: sonora_trust::Identity,
    pub logins: Mutex<HashMap<String, (u32, i64)>>,
    pub away: away::Away,
    pub invites: invite::Invites,
    pub lookup: lookup::Lookup,
    pub updates: update::Updates,
    pub backup: backup::Turn,
    pub podcasts: podcasts::Podcasts,
}

impl App {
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
            small_turn: Default::default(),
            logins: Default::default(),
            updates: Default::default(),
            backup: Default::default(),
        };
        Ok((Arc::new(app), scan_rx))
    }
}

/// Self-hosted music server. Everything except these two options is set in the web interface.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Folder for the database and artwork
    #[arg(long, default_value = "sonora-data")]
    data: PathBuf,
    /// Address and port to listen on
    #[arg(long, default_value = "0.0.0.0:4747")]
    listen: SocketAddr,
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

fn main() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(serve());
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    match result {
        Ok(Next::Stop) => Ok(()),
        Ok(next) => Err(update::restart(next == Next::Updated)),
        Err(e) => {
            let e = update::roll_back(e);
            // Started from its folder on Windows, the window would close before anyone can read this.
            #[cfg(windows)]
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                eprintln!("Sonora could not start: {e:#}\n\nPress Enter to close this window.");
                let _ = std::io::stdin().read_line(&mut String::new());
            }
            Err(e)
        }
    }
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

/// Runs the server until it is stopped.
async fn serve() -> Result<Next> {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::filter::Targets::new()
        .with_default(tracing::Level::ERROR)
        .with_target("sonora_server", tracing::Level::INFO)
        .with_target("sonora_away", tracing::Level::INFO);
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer()).with(filter).init();
    let args = Args::parse();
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
    let (app, scan_rx) = App::new(args.data, port, Default::default())?;
    if app.db.setting("server_id").is_none() {
        app.db.set_setting("server_id", &random_hex(8))?;
    }
    let scanner = app.clone();
    scan::drop_old_waves(&app)?;
    std::thread::Builder::new().name("scanner".into()).spawn(move || scan::run(scanner, scan_rx))?;
    tokio::spawn(lookup::run(app.clone()));
    tokio::spawn(podcasts::run(app.clone()));
    if elsewhere {
        tokio::spawn(network::answer(app.clone()));
    }
    tracing::info!("Sonora {} is ready: open http://localhost:{port} to set it up", env!("CARGO_PKG_VERSION"));
    tracing::info!("Security code of this server: {}", app.identity.pin().code());
    // On Windows people start the program from its folder, and see only a black window.
    #[cfg(windows)]
    if std::io::IsTerminal::is_terminal(&std::io::stdout())
        && app.db.lock().query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0)).unwrap_or(false)
    {
        let _ = std::process::Command::new("explorer").arg(format!("http://localhost:{port}")).spawn();
    }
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
        _ = app.updates.ready() => {}
    }
    let _ = stop.send(());
    // Apps keep a live link open, so waiting for every connection to end could take forever.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), &mut server).await;
    server.abort();
    Ok(app.updates.next())
}
