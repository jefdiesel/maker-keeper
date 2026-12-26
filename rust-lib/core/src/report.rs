//! Turns the journal into an operating report: how long each route was
//! offering, every interruption with its cause, and every swap the keeper
//! saw. Everything is "as observed by the keeper": time it was not running
//! is listed as unobserved, never counted as up or down.

use crate::clock::{human_duration, utc};
use crate::journal::Record;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub struct ReportOptions {
    pub since: u64,
    pub until: u64,
    /// Two records further apart than this mean the keeper was not running.
    pub gap_seconds: u64,
    pub maker_public_key: Option<String>,
}

struct Segment {
    start: u64,
    end: Option<u64>,
    live: bool,
    reasons: BTreeSet<String>,
}

#[derive(Default)]
struct Swap {
    pair: String,
    direction: String,
    offer: Option<String>,
    first_seen: u64,
    phase: String,
    finished: Option<u64>,
    outcome: Option<String>,
    late: bool,
    txs: Vec<String>,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn overlap(a: (u64, u64), b: (u64, u64)) -> u64 {
    let lo = a.0.max(b.0);
    let hi = a.1.min(b.1);
    hi.saturating_sub(lo)
}

/// Seconds of `span` that are not covered by any gap.
fn observed(span: (u64, u64), gaps: &[(u64, u64)]) -> u64 {
    let total = span.1.saturating_sub(span.0);
    let hidden: u64 = gaps.iter().map(|g| overlap(span, *g)).sum();
    total.saturating_sub(hidden)
}

fn pct(part: u64, whole: u64) -> String {
    if whole == 0 {
        "n/a".into()
    } else {
        format!("{:.2}%", part as f64 * 100.0 / whole as f64)
    }
}

pub fn build(records: &[Record], opt: &ReportOptions) -> String {
    let mut out = String::new();
    let records: Vec<&Record> = records.iter().filter(|r| r.at <= opt.until).collect();
    let first_at = records.first().map(|r| r.at);
    let last_at = records.last().map(|r| r.at);

    // Unobserved gaps in the keeper's own record.
    let mut gaps: Vec<(u64, u64)> = Vec::new();
    for pair in records.windows(2) {
        if pair[1].at.saturating_sub(pair[0].at) > opt.gap_seconds {
            gaps.push((pair[0].at, pair[1].at));
        }
    }

    let mut routes: BTreeMap<String, Vec<Segment>> = BTreeMap::new();
    let mut swaps: BTreeMap<String, Swap> = BTreeMap::new();
    let mut swap_order: Vec<String> = Vec::new();
    let mut published: BTreeMap<String, u64> = BTreeMap::new();
    let mut withdrawn: BTreeMap<String, u64> = BTreeMap::new();
    let mut repriced: BTreeMap<String, u64> = BTreeMap::new();
    let mut alerts: Vec<(u64, String, String, String)> = Vec::new();
    let mut cleared: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    let mut heartbeats = 0u64;
    let in_window = |at: u64| at >= opt.since && at <= opt.until;

    for r in &records {
        let d = &r.data;
        match r.kind.as_str() {
            "route_live" | "route_down" => {
                let live = r.kind == "route_live";
                let segs = routes.entry(s(d, "route").to_string()).or_default();
                let reasons: BTreeSet<String> = d
                    .get("reasons")
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                match segs.last_mut() {
                    // Still down, for a changed reason: one interruption.
                    Some(last) if last.end.is_none() && !last.live && !live => {
                        last.reasons.extend(reasons);
                    }
                    Some(last) if last.end.is_none() && last.live == live => {}
                    other => {
                        if let Some(last) = other {
                            last.end.get_or_insert(r.at);
                        }
                        segs.push(Segment {
                            start: r.at,
                            end: None,
                            live,
                            reasons,
                        });
                    }
                }
            }
            "swap_seen" => {
                let id = s(d, "swap_id").to_string();
                if !swaps.contains_key(&id) {
                    swap_order.push(id.clone());
                }
                swaps.insert(
                    id,
                    Swap {
                        pair: s(d, "pair").into(),
                        direction: s(d, "direction").into(),
                        offer: d.get("offer_id").and_then(|x| x.as_str()).map(String::from),
                        first_seen: r.at,
                        phase: s(d, "phase").into(),
                        ..Default::default()
                    },
                );
            }
            "swap_phase" => {
                if let Some(sw) = swaps.get_mut(s(d, "swap_id")) {
                    sw.phase = s(d, "to").into();
                }
            }
            "swap_finished" => {
                if let Some(sw) = swaps.get_mut(s(d, "swap_id")) {
                    sw.finished = Some(r.at);
                    sw.outcome = Some(s(d, "outcome").into());
                    sw.late = d.get("observed_late").and_then(|x| x.as_bool()).unwrap_or(false);
                    if sw.offer.is_none() {
                        sw.offer = d.get("offer_id").and_then(|x| x.as_str()).map(String::from);
                    }
                    sw.txs = d
                        .get("effects")
                        .and_then(|x| x.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|e| {
                                    let tx = e.get("transaction_id")?.as_str()?;
                                    Some(format!("{} {}: `{tx}`", s(e, "chain"), s(e, "kind")))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                }
            }
            "offer_published" if in_window(r.at) => {
                *published.entry(s(d, "route").into()).or_default() += 1
            }
            "offer_withdrawn" if in_window(r.at) => {
                *withdrawn.entry(s(d, "route").into()).or_default() += 1
            }
            "route_saved" if in_window(r.at) => {
                *repriced.entry(s(d, "route").into()).or_default() += 1
            }
            "alert_raised" if in_window(r.at) => alerts.push((
                r.at,
                s(d, "key").into(),
                s(d, "severity").into(),
                s(d, "message").into(),
            )),
            "alert_cleared" => cleared.entry(s(d, "key").into()).or_default().push(r.at),
            "heartbeat" if in_window(r.at) => heartbeats += 1,
            _ => {}
        }
    }

    // The part of the window the keeper has any record for.
    let span = match (first_at, last_at) {
        (Some(a), Some(b)) => (a.max(opt.since), b.min(opt.until)),
        _ => (opt.since, opt.since),
    };

    let _ = writeln!(out, "# Maker operating report\n");
    let _ = writeln!(out, "- Window: {} to {}", utc(opt.since), utc(opt.until));
    if let Some(k) = &opt.maker_public_key {
        let _ = writeln!(out, "- Maker public key: `{k}`");
    }
    let _ = writeln!(
        out,
        "- Source: the maker-keeper journal, hash chain verified ({} records up to the end of the window)",
        records.len()
    );
    let _ = writeln!(
        out,
        "- All times are UTC and are the keeper's observations. Time the keeper was not running is listed as unobserved and counted as neither up nor down.\n"
    );

    let _ = writeln!(out, "## Availability\n");
    if routes.is_empty() {
        let _ = writeln!(out, "No route activity was recorded in this window.\n");
    } else {
        let _ = writeln!(
            out,
            "| Route | Offering | Not offering | Unobserved | Offering share of observed time | Offers published | Offers withdrawn | Term changes |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|");
        for (route, segs) in &routes {
            let mut up = 0u64;
            let mut down = 0u64;
            for seg in segs {
                let end = seg.end.unwrap_or(span.1);
                let clipped = (seg.start.max(span.0), end.min(span.1));
                let t = observed(clipped, &gaps);
                if seg.live {
                    up += t;
                } else {
                    down += t;
                }
            }
            let hidden: u64 = gaps.iter().map(|g| overlap(span, *g)).sum();
            let _ = writeln!(
                out,
                "| {route} | {} | {} | {} | {} | {} | {} | {} |",
                human_duration(up),
                human_duration(down),
                human_duration(hidden),
                pct(up, up + down),
                published.get(route).copied().unwrap_or(0),
                withdrawn.get(route).copied().unwrap_or(0),
                repriced.get(route).copied().unwrap_or(0),
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Interruptions\n");
    let mut rows = Vec::new();
    for (route, segs) in &routes {
        for seg in segs.iter().filter(|x| !x.live) {
            let end = seg.end.unwrap_or(span.1);
            if end < opt.since || seg.start > opt.until {
                continue;
            }
            let reasons: Vec<&str> = seg.reasons.iter().map(|x| x.as_str()).collect();
            rows.push((
                seg.start,
                format!(
                    "| {route} | {} | {} | {} | {} |",
                    utc(seg.start),
                    match seg.end {
                        Some(e) => utc(e),
                        None => "ongoing at the end of the record".into(),
                    },
                    human_duration(end.saturating_sub(seg.start)),
                    if reasons.is_empty() { "not recorded".into() } else { reasons.join(", ") },
                ),
            ));
        }
    }
    rows.sort();
    if rows.is_empty() {
        let _ = writeln!(out, "None recorded.\n");
    } else {
        let _ = writeln!(out, "| Route | From | To | Duration | Cause |");
        let _ = writeln!(out, "|---|---|---|---|---|");
        for (_, row) in rows {
            let _ = writeln!(out, "{row}");
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Swap attempts\n");
    let shown: Vec<&String> = swap_order
        .iter()
        .filter(|id| {
            let sw = &swaps[*id];
            in_window(sw.first_seen) || sw.finished.map(in_window).unwrap_or(false)
        })
        .collect();
    if shown.is_empty() {
        let _ = writeln!(out, "None recorded.\n");
    } else {
        let _ = writeln!(
            out,
            "| Reference | Offer | Pair | Direction | Outcome | First observed | Finished | Transactions |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|");
        for id in &shown {
            let sw = &swaps[*id];
            let outcome = match &sw.outcome {
                Some(o) if sw.late => format!("{o} (already finished when first observed)"),
                Some(o) => o.clone(),
                None => format!("pending ({})", sw.phase),
            };
            let _ = writeln!(
                out,
                "| `{id}` | {} | {} | {} | {outcome} | {} | {} | {} |",
                sw.offer.as_deref().map(|o| format!("`{o}`")).unwrap_or_else(|| "not linked".into()),
                sw.pair,
                sw.direction,
                utc(sw.first_seen),
                sw.finished.map(utc).unwrap_or_else(|| "-".into()),
                if sw.txs.is_empty() { "none recorded".into() } else { sw.txs.join("; ") },
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Swap totals\n");
    let mut totals: BTreeMap<(String, String), u64> = BTreeMap::new();
    for id in &shown {
        let sw = &swaps[*id];
        let outcome = sw.outcome.clone().unwrap_or_else(|| "pending".into());
        *totals.entry((sw.pair.clone(), outcome)).or_default() += 1;
    }
    if totals.is_empty() {
        let _ = writeln!(out, "None recorded.\n");
    } else {
        let _ = writeln!(out, "| Pair | Outcome | Count |");
        let _ = writeln!(out, "|---|---|---|");
        for ((pair, outcome), n) in &totals {
            let _ = writeln!(out, "| {pair} | {outcome} | {n} |");
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Alerts\n");
    if alerts.is_empty() {
        let _ = writeln!(out, "None raised.\n");
    } else {
        let _ = writeln!(out, "| Raised | Cleared | Severity | Alert | Detail |");
        let _ = writeln!(out, "|---|---|---|---|---|");
        for (at, key, severity, message) in &alerts {
            let end = cleared
                .get(key)
                .and_then(|v| v.iter().find(|t| **t >= *at))
                .map(|t| utc(*t))
                .unwrap_or_else(|| "open".into());
            let _ = writeln!(
                out,
                "| {} | {end} | {severity} | `{key}` | {} |",
                utc(*at),
                message.replace('|', "/")
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Keeper record\n");
    let _ = writeln!(
        out,
        "- First record: {}",
        first_at.map(utc).unwrap_or_else(|| "none".into())
    );
    let _ = writeln!(
        out,
        "- Last record in the window: {}",
        last_at.map(utc).unwrap_or_else(|| "none".into())
    );
    let _ = writeln!(out, "- Heartbeats in the window: {heartbeats}");
    let visible: Vec<&(u64, u64)> = gaps
        .iter()
        .filter(|g| g.1 >= opt.since && g.0 <= opt.until)
        .collect();
    if visible.is_empty() {
        let _ = writeln!(
            out,
            "- Unobserved periods (no record for more than {}): none",
            human_duration(opt.gap_seconds)
        );
    } else {
        let _ = writeln!(
            out,
            "- Unobserved periods (no record for more than {}):",
            human_duration(opt.gap_seconds)
        );
        for g in visible {
            let _ = writeln!(
                out,
                "  - {} to {} ({})",
                utc(g.0),
                utc(g.1),
                human_duration(g.1 - g.0)
            );
        }
    }
    out
}
