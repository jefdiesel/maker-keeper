use clap::{Parser, Subcommand};
use maker_keeper_core::clock::{human_duration, utc, Clock, SystemClock};
use maker_keeper_core::config::{Config, STARTER};
use maker_keeper_core::engine::{self, TickReport};
use maker_keeper_core::journal;
use maker_keeper_core::service::parse_route;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "maker-keeper",
    version,
    about = "Keeps an atomic-swap maker's offers live, priced and backed, and records the evidence"
)]
struct Cli {
    /// Configuration file.
    #[arg(short, long, global = true, env = "MAKER_KEEPER_CONFIG", default_value = "maker-keeper.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a commented starter configuration.
    Init {
        #[arg(short, long, default_value = "maker-keeper.toml")]
        output: PathBuf,
    },
    /// Show what the keeper sees and what it would do now. Changes nothing.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Run one tick: apply the configuration to the maker once.
    Tick {
        #[arg(long)]
        json: bool,
    },
    /// Keep running: one tick every `tick_seconds`.
    Run,
    /// Stop offering on a route until `resume`.
    Pause {
        #[arg(long)]
        pair: String,
        #[arg(long)]
        direction: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Lift a manual pause.
    Resume {
        #[arg(long)]
        pair: String,
        #[arg(long)]
        direction: String,
    },
    /// Render the operating report from the journal (Markdown).
    Report {
        /// Start of the window, as Unix seconds.
        #[arg(long, conflicts_with = "days")]
        since: Option<u64>,
        /// Window length ending now, in days.
        #[arg(long)]
        days: Option<u64>,
        /// End of the window, as Unix seconds. Defaults to now.
        #[arg(long)]
        until: Option<u64>,
        /// Write to a file instead of standard output.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Inspect the evidence journal.
    Journal {
        #[command(subcommand)]
        command: JournalCommand,
    },
}

#[derive(Subcommand)]
enum JournalCommand {
    /// Check sequence numbers and the hash chain of every record.
    Verify,
    /// Print the last records.
    Tail {
        #[arg(short, default_value_t = 20)]
        n: usize,
    },
}

fn print_report(rep: &TickReport) {
    println!(
        "maker-keeper {}  {}{}",
        maker_keeper_core::VERSION,
        rep.utc,
        if rep.dry_run { "  (dry run: nothing was changed)" } else { "" }
    );
    if !rep.reachable {
        println!("maker: NOT REACHABLE");
    } else {
        println!(
            "maker: reachable, {}{}",
            if rep.ready { "ready" } else { "NOT READY" },
            if rep.degraded.is_empty() {
                String::new()
            } else {
                format!(", degraded: {}", rep.degraded.join(", "))
            }
        );
        println!("open swaps: {}", rep.open_swaps);
    }
    for r in &rep.routes {
        let state = if r.live {
            "LIVE"
        } else if r.paused {
            "PAUSED"
        } else {
            "DOWN"
        };
        let price = r
            .price
            .map(|p| format!("  price {}/{} (LEZ units per foreign lot)", p[0], p[1]))
            .unwrap_or_default();
        let expiry = match r.next_expiry {
            Some(t) if t > rep.at => format!("  next expiry in {}", human_duration(t - rep.at)),
            _ => String::new(),
        };
        println!(
            "{:<26} {:<6} {}/{} offers{price}{expiry}",
            r.route, state, r.active_offers, r.target_offers
        );
        if !r.reasons.is_empty() {
            println!("    why: {}", r.reasons.join(", "));
        }
        match (&r.inventory.available, &r.inventory.required) {
            (Some(a), Some(need)) => {
                println!("    inventory: {} {a} available, {need} needed", r.inventory.asset)
            }
            (None, Some(_)) => println!(
                "    inventory: {} not checked ({})",
                r.inventory.asset,
                r.inventory.note.as_deref().unwrap_or("not reported")
            ),
            _ => {}
        }
    }
    if !rep.actions.is_empty() {
        println!("actions:");
        for a in &rep.actions {
            println!(
                "    {:<10} {:<26} {:<22} {}  [{}]",
                a.kind,
                a.route,
                a.offer_id.as_deref().unwrap_or("-"),
                a.detail,
                a.outcome
            );
        }
    }
    if !rep.alerts_active.is_empty() {
        println!("alerts:");
        for a in &rep.alerts_active {
            println!("    [{}] {}: {}", a.severity, a.key, a.message);
        }
    }
    for k in &rep.alerts_cleared {
        println!("cleared: {k}");
    }
    for w in &rep.warnings {
        println!("warning: {w}");
    }
    if let Some(e) = &rep.error {
        println!("error: {e}");
    }
}

fn emit(rep: &TickReport, json: bool) -> ExitCode {
    if json {
        println!("{}", serde_json::to_string_pretty(rep).expect("report serializes"));
    } else {
        print_report(rep);
    }
    if rep.error.is_some() {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("maker-keeper: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    if let Command::Init { output } = &cli.command {
        if output.exists() {
            return Err(format!("{} already exists; not overwriting it", output.display()));
        }
        std::fs::write(output, STARTER).map_err(|e| format!("cannot write {}: {e}", output.display()))?;
        println!("wrote {}", output.display());
        println!("edit it, then run `maker-keeper --config {} status`", output.display());
        return Ok(ExitCode::SUCCESS);
    }

    let cfg = Config::load(&cli.config)?;
    let now = SystemClock.now();
    match cli.command {
        Command::Init { .. } => unreachable!("handled above"),
        Command::Status { json } => {
            let mut engine = maker_keeper_core::from_config(cfg);
            Ok(emit(&engine.tick(true), json))
        }
        Command::Tick { json } => {
            let mut engine = maker_keeper_core::from_config(cfg);
            Ok(emit(&engine.tick(false), json))
        }
        Command::Run => {
            let every = std::time::Duration::from_secs(cfg.keeper.tick_seconds);
            let routes: Vec<String> = cfg.routes.iter().map(|r| r.route().key()).collect();
            let mut engine = maker_keeper_core::from_config(cfg);
            engine.note(
                "keeper_start",
                serde_json::json!({ "version": maker_keeper_core::VERSION, "routes": routes }),
            )?;
            eprintln!(
                "maker-keeper {} running, one tick every {}s (Ctrl-C to stop)",
                maker_keeper_core::VERSION,
                every.as_secs()
            );
            loop {
                let rep = engine.tick(false);
                // Print only when something happened, so the log stays readable.
                if !rep.actions.is_empty()
                    || !rep.alerts_raised.is_empty()
                    || !rep.alerts_cleared.is_empty()
                    || rep.error.is_some()
                {
                    print_report(&rep);
                }
                std::thread::sleep(every);
            }
        }
        Command::Pause { pair, direction, reason } => {
            let route = parse_route(&pair, &direction)?;
            engine::pause(&cfg, &route, &reason, now)?;
            println!("{route} paused; it stops offering at the next tick");
            Ok(ExitCode::SUCCESS)
        }
        Command::Resume { pair, direction } => {
            let route = parse_route(&pair, &direction)?;
            if engine::resume(&cfg, &route)? {
                println!("{route} resumed; it offers again at the next tick if nothing else holds it");
            } else {
                println!("{route} was not paused by hand");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Report { since, days, until, output } => {
            let until = until.unwrap_or(now);
            let since = match (since, days) {
                (Some(s), _) => s,
                (None, Some(d)) => until.saturating_sub(d.saturating_mul(86_400)),
                (None, None) => 0,
            };
            if since > until {
                return Err("the window starts after it ends".into());
            }
            let text = maker_keeper_core::report(&cfg, since, until)?;
            match output {
                Some(path) => {
                    std::fs::write(&path, text)
                        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                    println!("wrote {}", path.display());
                }
                None => print!("{text}"),
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Journal { command } => {
            let path = cfg.journal_path();
            match command {
                JournalCommand::Verify => {
                    let v = journal::verify(&path)?;
                    println!(
                        "{}: {} records, hash chain intact{}",
                        path.display(),
                        v.records,
                        match (v.first_at, v.last_at) {
                            (Some(a), Some(b)) => format!(", {} to {}", utc(a), utc(b)),
                            _ => String::new(),
                        }
                    );
                }
                JournalCommand::Tail { n } => {
                    let (records, _) = journal::read_verified(&path)?;
                    for r in records.iter().skip(records.len().saturating_sub(n)) {
                        println!("{} {:<18} {}", r.utc, r.kind, r.data);
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_examples_are_valid() {
        let starter = Config::parse(include_str!("../../examples/keeper.toml")).unwrap();
        assert_eq!(starter.routes.len(), 1);
        assert_eq!(include_str!("../../examples/keeper.toml"), STARTER, "regenerate with `maker-keeper init`");
        let both = Config::parse(include_str!("../../examples/btc-zec.toml")).unwrap();
        let keys: Vec<String> = both.routes.iter().map(|r| r.route().key()).collect();
        assert_eq!(
            keys,
            ["Bitcoin/TakerSellsForeign", "Bitcoin/TakerSellsLez", "Zcash/TakerSellsForeign", "Zcash/TakerSellsLez"]
        );
    }

    #[test]
    fn the_command_line_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
