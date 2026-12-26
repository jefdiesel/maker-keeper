#!/usr/bin/env bash
# A complete local walk-through against the bundled mock maker. No chain, no
# funds, no network. It shows every feature once and ends with the journal
# check and the operating report.
#
#   ./demo.sh                          # Linux/macOS: over a Unix socket, like a real maker
#   DEMO_TCP=127.0.0.1:18990 ./demo.sh # anywhere: over loopback TCP
set -euo pipefail
cd "$(dirname "$0")"

DIR=demo-run
rm -rf "$DIR" && mkdir -p "$DIR"

cargo build --quiet --workspace --features mock
KEEPER="target/debug/maker-keeper --config $DIR/keeper.toml"
MOCK=target/debug/maker-keeper-mock

if [ -n "${DEMO_TCP:-}" ]; then
  WHERE="--tcp $DEMO_TCP"
  ENDPOINT="tcp = \"$DEMO_TCP\""
else
  WHERE="--socket $DIR/maker.sock"
  ENDPOINT="socket = \"$DIR/maker.sock\""
fi

$MOCK serve $WHERE &
MOCK_PID=$!
trap 'kill $MOCK_PID 2>/dev/null || true' EXIT
for _ in $(seq 50); do $MOCK call $WHERE maker_health >/dev/null 2>&1 && break; sleep 0.1; done

reference() { # LEZ units per 1000 sat
  printf '{"lez_units": %s, "foreign_units": 1000, "observed_at_unix_seconds": %s}\n' "$1" "$(date +%s)" > "$DIR/btc-lez.json"
}
say() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

cat > "$DIR/keeper.toml" <<EOF
[maker]
$ENDPOINT
public_key = "02demo-maker-public-key"

[keeper]
state_dir = "$DIR/state"
heartbeat_seconds = 300

[limits]
max_open_swaps = 1

[[route]]
pair = "Bitcoin"
direction = "TakerSellsForeign"
minimum_foreign_units = 10000
maximum_foreign_units = 100000
offer_ttl_seconds = 3600

[route.price]
reference_file = "$DIR/btc-lez.json"
reference_max_age_seconds = 900
spread_bps = 50
foreign_units_per_lot = 1000
min_change_bps = 10

[route.inventory]
warn_below = 50000000
fee_reserve = 50000
EOF

reference 100000
say "1. status: what the keeper would do (nothing is changed)"
$KEEPER status

say "2. tick: save the terms and publish the first offer"
$KEEPER tick

say "3. tick again: nothing to do"
$KEEPER tick

say "4. the reference price moves 5%: reprice, replace the offer"
reference 105000
$KEEPER tick

say "5. a taker accepts the offer: the open-swap limit holds new offers back"
$MOCK call $WHERE mock_take_first '{"pair":"Bitcoin","direction":"TakerSellsForeign"}'
$KEEPER tick

say "6. the swap completes: offering resumes"
$MOCK call $WHERE mock_set_swap_phase '{"swap_id":"swap-0001","phase":"Completed"}' >/dev/null
$KEEPER tick

say "7. the LEZ balance drops below what an offer needs: withdraw and alert"
$MOCK call $WHERE mock_set_lez_balance '{"units": 1000000}' >/dev/null
$KEEPER tick || true

say "8. the balance is topped up: offering resumes, the alert clears"
$MOCK call $WHERE mock_set_lez_balance '{"units": 1000000000000}' >/dev/null
$KEEPER tick

say "9. manual pause and resume"
$KEEPER pause --pair bitcoin --direction taker-sells-foreign --reason "demo maintenance"
$KEEPER tick
$KEEPER resume --pair bitcoin --direction taker-sells-foreign
$KEEPER tick

say "10. the evidence: journal check and operating report"
$KEEPER journal verify
$KEEPER report --output "$DIR/report.md"
cat "$DIR/report.md"
