//! `maker-keeper-mock`: the in-memory maker, served the way a real maker
//! serves its owner API, plus a tiny client for poking it in the demo.
//!
//!   maker-keeper-mock serve --socket /tmp/maker.sock
//!   maker-keeper-mock call  --socket /tmp/maker.sock maker_health '{}'
//!
//! It is a stand-in for local demos and tests. It moves no funds and talks to
//! no chain.

use clap::{Args, Parser, Subcommand};
use maker_keeper_core::clock::SystemClock;
use maker_keeper_core::mock::MockMaker;
use maker_keeper_core::rpc::{CallError, Endpoint, HttpTransport, Transport};
use maker_keeper_core::server;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "maker-keeper-mock", version, about = "An in-memory stand-in for a maker's owner API")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Where {
    /// Unix-domain socket path (Linux and macOS).
    #[arg(long, conflicts_with = "tcp")]
    socket: Option<PathBuf>,
    /// Loopback TCP address, e.g. 127.0.0.1:18990.
    #[arg(long)]
    tcp: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the mock owner API until stopped.
    Serve {
        #[command(flatten)]
        at: Where,
    },
    /// Send one call and print the result.
    Call {
        #[command(flatten)]
        at: Where,
        method: String,
        /// The single parameter object, as JSON.
        #[arg(default_value = "{}")]
        param: String,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("maker-keeper-mock: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Serve { at } => {
            let maker = Arc::new(MockMaker::new(Arc::new(SystemClock)));
            match (at.socket, at.tcp) {
                (Some(path), None) => serve_unix(path, maker),
                (None, Some(addr)) => {
                    let listener = std::net::TcpListener::bind(&addr)
                        .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
                    eprintln!("mock maker listening on {addr}");
                    server::serve_tcp(listener, maker);
                    Ok(())
                }
                _ => Err("give exactly one of --socket and --tcp".into()),
            }
        }
        Command::Call { at, method, param } => {
            let endpoint = match (at.socket, at.tcp) {
                (Some(path), None) => Endpoint::Unix(path),
                (None, Some(addr)) => Endpoint::Tcp(addr),
                _ => return Err("give exactly one of --socket and --tcp".into()),
            };
            let t = HttpTransport::new(endpoint, Duration::from_secs(30), 4 * 1024 * 1024);
            match t.call(&method, &param) {
                Ok(result) => {
                    println!("{result}");
                    Ok(())
                }
                Err(CallError::Rpc(e)) => Err(format!("error {}: {}", e.code, e.message)),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

#[cfg(unix)]
fn serve_unix(path: PathBuf, maker: Arc<MockMaker>) -> Result<(), String> {
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    eprintln!("mock maker listening on {}", path.display());
    server::serve_unix(listener, maker);
    Ok(())
}

#[cfg(not(unix))]
fn serve_unix(path: PathBuf, _maker: Arc<MockMaker>) -> Result<(), String> {
    Err(format!(
        "unix sockets are not available on this platform ({}); use --tcp",
        path.display()
    ))
}
