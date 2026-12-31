use anyhow::Result;
use clap::Parser;
use sonora_server::{Next, Options, update};
use std::net::SocketAddr;
use std::path::PathBuf;

/// Self-hosted music server. Everything except these two options is set in the web interface.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Folder for the database and artwork
    #[arg(long, default_value = "sonora-data")]
    data: PathBuf,
    /// Address and port to listen on
    #[arg(long, default_value = sonora_server::LISTEN)]
    listen: SocketAddr,
}

fn main() -> Result<()> {
    let args = Args::parse();
    sonora_server::log_to(std::io::stdout, true);
    let options = Options { data: args.data, listen: args.listen, program: "sonora-server" };
    let result = sonora_server::run(options, std::future::pending(), |_app| {
        // On Windows people start the program from its folder, and see only a black window.
        #[cfg(windows)]
        if std::io::IsTerminal::is_terminal(&std::io::stdout()) && _app.is_new() {
            let _ = std::process::Command::new("explorer").arg(format!("http://localhost:{}", _app.port)).spawn();
        }
    });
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
