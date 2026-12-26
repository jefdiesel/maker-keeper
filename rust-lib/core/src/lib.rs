//! maker-keeper: operator automation for an atomic-swap maker on the Logos
//! stack (a maker that implements RFP-003, driven through its owner API).
//!
//! What it adds on top of the maker:
//! - keeps a target number of offers live on each route, republishing as
//!   offers expire or are taken;
//! - follows a reference price with a spread, replacing offers when it moves;
//! - stops offering when the maker cannot back its offers, when too many swaps
//!   are open, when a swap needs the operator, or when a dependency is down;
//! - writes a hash-chained journal of everything it saw and did, and turns it
//!   into an operating report.
//!
//! It never signs, never moves funds, and never touches a swap in progress.

pub mod clock;
pub mod config;
pub mod engine;
pub mod journal;
pub mod maker;
pub mod ratio;
pub mod report;
pub mod rpc;
pub mod service;
pub mod state;
pub mod types;

#[cfg(feature = "mock")]
pub mod mock;
#[cfg(feature = "mock")]
pub mod server;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Builds an engine from a configuration file, with the real transport and
/// the system clock.
pub fn open(config_path: &Path) -> Result<engine::Engine, String> {
    let cfg = config::Config::load(config_path)?;
    Ok(from_config(cfg))
}

pub fn from_config(cfg: config::Config) -> engine::Engine {
    let endpoint = match (&cfg.maker.socket, &cfg.maker.tcp) {
        (Some(path), _) => rpc::Endpoint::Unix(path.clone()),
        (None, Some(addr)) => rpc::Endpoint::Tcp(addr.clone()),
        (None, None) => unreachable!("validated: one endpoint is set"),
    };
    let transport = rpc::HttpTransport::new(
        endpoint,
        Duration::from_secs(cfg.maker.timeout_seconds),
        cfg.maker.max_response_bytes,
    );
    engine::Engine::new(cfg, Box::new(transport), Arc::new(clock::SystemClock))
}

/// Verifies the journal and renders the operating report for a window.
pub fn report(cfg: &config::Config, since: u64, until: u64) -> Result<String, String> {
    let (records, _) = journal::read_verified(&cfg.journal_path())?;
    Ok(report::build(
        &records,
        &report::ReportOptions {
            since,
            until,
            gap_seconds: cfg.keeper.heartbeat_seconds.saturating_mul(3).max(cfg.keeper.tick_seconds * 3),
            maker_public_key: cfg.maker.public_key.clone(),
        },
    ))
}
