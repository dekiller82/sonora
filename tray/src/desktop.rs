//! Starts the server, shows how it is doing, and does what is chosen in the menu.

use crate::tray::Tray;
use crate::{folder, log, login};
use anyhow::{Context, Result};
use clap::Parser;
use sonora_server::{App, Options, away, update};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, exit};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Self-hosted music server with an icon next to the clock. Everything else is set in the web interface.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Folder for the database and artwork, instead of the one chosen in the menu
    #[arg(long)]
    data: Option<PathBuf>,
    /// Address and port to listen on
    #[arg(long, default_value = sonora_server::LISTEN)]
    listen: SocketAddr,
    /// Do not open the settings page
    #[arg(long)]
    background: bool,
}

/// What the menu and the icon show.
#[derive(Clone, PartialEq, Debug)]
pub struct View {
    pub status: [String; 4],
    pub login: bool,
    /// Whether the menu can change the data folder. Not when it was given at the start.
    pub movable: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Open,
    Login,
    Log,
    Folder,
    Move,
    Quit,
}

pub enum Event {
    Click(Action),
    Status([String; 4]),
    Ready(u16),
    Ended(Result<bool>),
}

pub fn main() {
    let args = Args::try_parse().unwrap_or_else(|e| {
        if e.use_stderr() {
            tell(&e.to_string());
        }
        e.exit()
    });
    if let Err(e) = start(args) {
        tracing::error!("Sonora could not start: {e:#}");
        tell(&format!("The Sonora server could not start.\n\n{e:#}"));
        exit(1);
    }
}

fn start(args: Args) -> Result<()> {
    let data = match &args.data {
        Some(d) => std::path::absolute(d)?,
        None => loop {
            match folder::current()? {
                Ok(d) => break d,
                Err(gone) => {
                    let question = format!("The data folder of this server is not there:\n{}\n\nIs its drive connected? Choose OK to use another folder.", gone.display());
                    if !ask(&question) {
                        return Ok(());
                    }
                    choose_folder();
                }
            }
        },
    };
    std::fs::create_dir_all(&data).with_context(|| format!("Cannot create {}", data.display()))?;
    let log = data.join("sonora-server.log");
    sonora_server::log_to(std::sync::Mutex::new(log::File::open(&log)?), false);
    std::panic::set_hook(Box::new(|p| tracing::error!("{p}")));

    let mut options: Vec<String> = vec!["--background".into()];
    if args.data.is_some() {
        options.extend(["--data".into(), data.display().to_string()]);
    }
    if args.listen.to_string() != sonora_server::LISTEN {
        options.extend(["--listen".into(), args.listen.to_string()]);
    }
    let login = login::Login::new(&options)?;

    let (tx, rx) = channel();
    let mut view = View { status: ["Starting…".into(), String::new(), String::new(), String::new()], login: login.on(), movable: args.data.is_none() };
    let mut tray = Tray::new(tx.clone(), &view)?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut stop = Some(stop);
    let server = Options { data: data.clone(), listen: args.listen, program: "sonora-tray" };
    let ended = tx.clone();
    std::thread::Builder::new().name("server".into()).spawn(move || {
        let ready = |app: &Arc<App>| {
            let _ = tx.send(Event::Ready(app.port));
            let app = Arc::downgrade(app);
            std::thread::spawn(move || watch(app, tx));
        };
        let stopped = async { drop(stopped.await) };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sonora_server::run(server, stopped, ready)));
        let _ = ended.send(Event::Ended(result.unwrap_or_else(|_| Err(anyhow::anyhow!("The server stopped unexpectedly. The log has the details.")))));
    })?;

    let (mut port, mut start_over) = (None, false);
    let result = loop {
        match tray.next(&rx) {
            Event::Ready(p) => {
                port = Some(p);
                if !args.background && !update::just_updated() {
                    open_page(p);
                }
            }
            Event::Status(s) if stop.is_some() => view.status = s,
            Event::Status(_) => {}
            Event::Ended(r) => break r,
            Event::Click(Action::Open) => port.into_iter().for_each(open_page),
            Event::Click(Action::Log) => open(log.as_os_str()),
            Event::Click(Action::Folder) => open(data.as_os_str()),
            Event::Click(Action::Login) => {
                if let Err(e) = login.set(!login.on()) {
                    tell(&format!("This could not be changed.\n\n{e:#}"));
                }
                view.login = login.on();
            }
            Event::Click(Action::Move) => {
                if stop.is_some() && choose_folder() {
                    start_over = true;
                    view.status = stopping();
                    stop.take();
                }
            }
            Event::Click(Action::Quit) => {
                view.status = stopping();
                stop.take(); // dropping it stops the server
            }
        }
        tray.show(&view);
    };
    // Before anything else, or Windows keeps showing the icon of a program that is gone.
    drop(tray);
    match result {
        Ok(true) => Err(update::restart(true)),
        Ok(false) if start_over => Err(update::restart(false)),
        Ok(false) => Ok(()),
        Err(_) if !update::just_updated() && another(args.listen) => {
            open_page(args.listen.port());
            Ok(())
        }
        Err(e) => Err(update::roll_back(e)),
    }
}

fn stopping() -> [String; 4] {
    ["Stopping…".into(), String::new(), String::new(), String::new()]
}

/// Tells the menu how the server is doing. It runs apart from the menu, which must not wait for the database.
fn watch(app: Weak<App>, tx: Sender<Event>) {
    let mut last = None;
    while let Some(app) = app.upgrade() {
        let now = status(&app);
        drop(app);
        if last.as_ref() != Some(&now) {
            last = Some(now.clone());
            if tx.send(Event::Status(now)).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn status(app: &App) -> [String; 4] {
    let s = app.scan_status.lock().unwrap().clone();
    let library = if s.running {
        format!("Checking music: {} of {}", s.done, s.total)
    } else if s.waveforms_left > 0 {
        format!("Measuring waveforms: {} left", s.waveforms_left)
    } else if s.errors.is_empty() {
        "Library: up to date".into()
    } else {
        format!("Library: {} problems, see the log", s.errors.len())
    };
    let elsewhere = match away::choice(app).as_deref() {
        Some("direct") if app.away.ready.load(Relaxed) => "on",
        Some("direct") => "connecting…",
        Some("tailscale") => "through Tailscale",
        Some(_) => "off",
        None => "not set up",
    };
    let devices = match app.hub.online() {
        0 => "No devices connected".into(),
        1 => "1 device connected".into(),
        n => format!("{n} devices connected"),
    };
    [format!("Sonora {} is running", env!("CARGO_PKG_VERSION")), devices, format!("Away from home: {elsewhere}"), library]
}

/// Whether a Sonora server already answers there, for example after a second double-click.
fn another(listen: SocketAddr) -> bool {
    let ip = if listen.ip().is_unspecified() { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { listen.ip() };
    let ask = || -> Result<bool> {
        let mut s = TcpStream::connect_timeout(&(ip, listen.port()).into(), Duration::from_secs(2))?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        s.write_all(b"GET /api/v1/server HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut answer = String::new();
        s.take(1 << 16).read_to_string(&mut answer)?;
        let body = answer.split_once("\r\n\r\n").context("not a web server")?.1;
        Ok(serde_json::from_str::<serde_json::Value>(body)?.get("setupRequired").is_some())
    };
    ask().unwrap_or(false)
}

/// Lets the person pick a data folder and remembers it. False when they changed their mind.
fn choose_folder() -> bool {
    let title = "Choose the data folder of a Sonora server, or a place for a new one";
    let Some(picked) = rfd::FileDialog::new().set_title(title).pick_folder() else { return false };
    let (data, exists) = folder::inside(&picked);
    if !exists && !ask(&format!("There is no Sonora server in this folder. Start a new one, without accounts and music, in\n{}?", data.display())) {
        return false;
    }
    match folder::remember(&data) {
        Ok(()) => true,
        Err(e) => {
            tell(&format!("This folder cannot be used.\n\n{e:#}"));
            false
        }
    }
}

fn open_page(port: u16) {
    open(OsStr::new(&format!("http://localhost:{port}")));
}

fn open(what: &OsStr) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    match Command::new(program).arg(what).spawn() {
        // Someone has to collect the ended program.
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => tracing::warn!("cannot open {}: {e}", what.display()),
    }
}

fn tell(text: &str) {
    eprintln!("{text}");
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Sonora Server").set_description(text).show();
}

fn ask(question: &str) -> bool {
    let d = rfd::MessageDialog::new().set_level(rfd::MessageLevel::Warning).set_title("Sonora Server");
    d.set_description(question).set_buttons(rfd::MessageButtons::OkCancel).show() == rfd::MessageDialogResult::Ok
}
