//! The server for people who do not use a terminal: it runs behind an icon next to the clock.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "linux"))]
mod desktop;
#[cfg(any(windows, target_os = "linux"))]
mod folder;
#[cfg(any(windows, target_os = "linux"))]
mod login;
#[cfg(any(windows, target_os = "linux"))]
mod log;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod tray;
#[cfg(windows)]
#[path = "windows.rs"]
mod tray;

#[cfg(any(windows, target_os = "linux"))]
fn main() {
    desktop::main();
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("The icon is only made for Windows and Linux so far. Use sonora-server on this system.");
    std::process::exit(1);
}
