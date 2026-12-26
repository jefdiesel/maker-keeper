//! The real HTTP transport against the mock maker served over a socket.

use maker_keeper_core::clock::ManualClock;
use maker_keeper_core::config::Config;
use maker_keeper_core::engine::Engine;
use maker_keeper_core::maker;
use maker_keeper_core::mock::{Fault, MockMaker};
use maker_keeper_core::rpc::{CallError, Endpoint, HttpTransport, Transport, METHOD_NOT_FOUND};
use maker_keeper_core::server;
use maker_keeper_core::state::State;
use maker_keeper_core::types::Route;
use std::sync::Arc;
use std::time::Duration;

const ROUTE: &str = r#"
[[route]]
pair = "Bitcoin"
direction = "TakerSellsForeign"
minimum_foreign_units = 10000
maximum_foreign_units = 100000
offer_ttl_seconds = 600
[route.price]
reference_lez_units = 100000
reference_foreign_units = 1000
spread_bps = 50
foreign_units_per_lot = 1000
"#;

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("mk-transport-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_engine(endpoint: Endpoint, maker: Arc<MockMaker>, clock: Arc<ManualClock>, dir: &std::path::Path) {
    let text = format!(
        "[maker]\ntcp = \"127.0.0.1:1\"\n[keeper]\nstate_dir = '{}'\n{ROUTE}",
        dir.display()
    );
    let cfg = Config::parse(&text).unwrap();
    let state_path = cfg.state_path();
    let transport = HttpTransport::new(endpoint, Duration::from_secs(5), 1024 * 1024);

    // Reads decode through the wire.
    let health = maker::health(&transport).unwrap();
    assert!(health.ready);
    assert_eq!(health.delivery, "available");
    let balances = maker::balances(&transport, false).unwrap();
    assert_eq!(balances.lez.unwrap().balance_atomic_units, 1_000_000_000_000);
    match transport.call("no_such_method", "{}") {
        Err(CallError::Rpc(e)) => assert_eq!(e.code, METHOD_NOT_FOUND),
        other => panic!("unexpected {other:?}"),
    }

    let mut engine = Engine::new(cfg, Box::new(transport), clock.clone());
    let route = Route::new("Bitcoin", "TakerSellsForeign");

    // A reply lost on the wire leaves the mutation pending, and the next tick
    // settles it without applying it twice.
    maker.set_fault(Some(Fault::LoseReplyAfterApplying));
    let rep = engine.tick(false);
    assert!(rep.error.unwrap().contains("outcome unclear"));
    assert!(State::load(&state_path).unwrap().pending.is_some());

    clock.advance(30);
    let rep = engine.tick(false);
    assert_eq!(rep.error, None);
    assert_eq!(rep.actions[0].outcome, "reconciled");
    assert_eq!(maker.active_offers(&route).len(), 1);
    assert_eq!(maker.active_offers(&route)[0].offer.price.lez_units_per_lot, 199);
    assert!(State::load(&state_path).unwrap().pending.is_none());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn over_tcp() {
    let dir = tmp("tcp");
    let clock = Arc::new(ManualClock::new(1_800_000_000));
    let maker = Arc::new(MockMaker::new(clock.clone()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let served = maker.clone();
    std::thread::spawn(move || server::serve_tcp(listener, served));
    run_engine(Endpoint::Tcp(addr), maker, clock, &dir);
}

/// The path a real maker uses: its owner Unix-domain socket.
#[cfg(unix)]
#[test]
fn over_a_unix_socket() {
    let dir = tmp("unix");
    let clock = Arc::new(ManualClock::new(1_800_000_000));
    let maker = Arc::new(MockMaker::new(clock.clone()));
    let sock = dir.join("node.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let served = maker.clone();
    std::thread::spawn(move || server::serve_unix(listener, served));
    run_engine(Endpoint::Unix(sock), maker, clock, &dir);
}

#[test]
fn an_unreachable_endpoint_is_a_transport_error() {
    // Bind then drop, so the port is known to be closed.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    drop(listener);
    let t = HttpTransport::new(Endpoint::Tcp(addr), Duration::from_secs(2), 1024);
    match t.call("maker_health", "{}") {
        Err(e @ CallError::Transport(_)) => assert!(e.is_ambiguous()),
        other => panic!("unexpected {other:?}"),
    }
}
