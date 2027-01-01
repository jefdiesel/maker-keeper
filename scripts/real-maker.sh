#!/usr/bin/env bash
# Drive maker-keeper against a real Gateway maker.
#
# Expects Gateway's swap stack to be running from its release bundle
# (./scripts/start.sh --quick): a private LEZ devnet, Bitcoin regtest and the
# Maker Node, whose owner socket lives in the Docker volume lez-maker-socket.
#
#   scripts/real-maker.sh BIN_DIR [OUT_DIR]
#
# BIN_DIR holds static builds of maker-keeper and maker-keeper-mock (the mock
# binary is used only as a plain JSON-RPC client, `call`). Everything the run
# prints and every raw answer of the maker is kept in OUT_DIR.
#
# The keeper runs in its own small container that mounts only the socket
# volume, as the maker's user (the socket is owner-only), with no network.
set -uo pipefail

BIN_DIR="$(cd "${1:?usage: real-maker.sh BIN_DIR [OUT_DIR]}" && pwd)"
OUT="${2:-real-maker-out}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)" # Docker only mounts absolute paths
MAKER="${MAKER_CONTAINER:-lez-maker-node}"
SOCK_VOL="${MAKER_SOCKET_VOLUME:-lez-maker-socket}"
SOCK=/run/lez/maker/node.sock
RUNNER_IMAGE="${RUNNER_IMAGE:-busybox:stable}"
ROUTE_PAIR=Bitcoin
ROUTE_DIRECTION=TakerSellsForeign

mkdir -p "$OUT/raw" "$OUT/state" "$OUT/kb"
chmod 0777 "$OUT/state"
cp "$BIN_DIR/maker-keeper" "$BIN_DIR/maker-keeper-mock" "$OUT/kb/"
chmod 0755 "$OUT/kb" "$OUT/kb/maker-keeper" "$OUT/kb/maker-keeper-mock"

failures=0
say() { printf '\n==== %s\n' "$*"; }
ok() { printf '  ok    %s\n' "$*"; }
bad() { printf '  FAIL  %s\n' "$*"; failures=$((failures + 1)); }

# The maker's own answer, fetched the way Gateway's scripts do it: curl inside
# the maker's container. This is the reference the keeper is compared with.
raw() { # raw METHOD PARAM_JSON
  docker exec "$MAKER" curl -sS --max-time 120 --unix-socket "$SOCK" \
    -H 'content-type: application/json' \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":[$2]}" http://localhost/
}

in_runner() {
  docker run --rm --user 4713:4713 --network none \
    -v "$SOCK_VOL":/run/lez/maker \
    -v "$OUT/kb":/kb:ro \
    -v "$OUT/state":/state \
    "$RUNNER_IMAGE" "$@"
}
keeper() { in_runner /kb/maker-keeper --config /kb/keeper.toml "$@"; }
client() { in_runner /kb/maker-keeper-mock call --socket "$SOCK" "$@"; }

write_price() {
  printf '{"lez_units": %s, "foreign_units": 1000, "observed_at_unix_seconds": %s}\n' \
    "$1" "$(date +%s)" > "$OUT/kb/btc-lez.json"
  chmod 0644 "$OUT/kb/btc-lez.json"
}

active_keeper_offers() { # ids of active offers the keeper owns on the route
  raw maker_offer_list '{"states":["active"]}' |
    jq -r --arg p "$ROUTE_PAIR" --arg d "$ROUTE_DIRECTION" \
      '.result[]? | select(.offer.pair_configuration.route.pair == $p and .offer.pair_configuration.route.direction == $d)
       | .offer.id | select(startswith("mk-"))'
}

write_config() { # write_config MAXIMUM_FOREIGN_UNITS
  cat > "$OUT/kb/keeper.toml" <<CFG
[maker]
socket = "$SOCK"
timeout_seconds = 120

[keeper]
state_dir = "/state"
tick_seconds = 30
heartbeat_seconds = 300
id_prefix = "mk"

[limits]
max_open_swaps = 3
pause_on_attention = true
pause_when_degraded = true

[[route]]
pair = "$ROUTE_PAIR"
direction = "$ROUTE_DIRECTION"
target_offers = 1
renew_before_seconds = 120
minimum_foreign_units = 1000
maximum_foreign_units = $1
offer_ttl_seconds = 600

[route.price]
reference_file = "/kb/btc-lez.json"
reference_max_age_seconds = 900
spread_bps = 50
foreign_units_per_lot = 1000
min_change_bps = 10
CFG
  chmod 0644 "$OUT/kb/keeper.toml"
}
# The devnet gives the maker 2,000,000 LEZ units. At about 99.5 LEZ units per
# 1000 sat, an offer of up to 100,000 sat needs 9,950,000: more than it has.
write_config 100000
write_price 100000

say "the maker's own answers before the keeper touches it (raw)"
for call in 'maker_health {}' 'maker_pair_list {}' 'maker_local_price_list {}' \
            'maker_offer_list {}' 'maker_wallet_balances_v1 {}' 'swap_history {}'; do
  method="${call%% *}"; param="${call#* }"
  raw "$method" "$param" > "$OUT/raw/before-$method.json" 2> "$OUT/raw/before-$method.err"
  printf '%-28s %s\n' "$method" "$(head -c 600 "$OUT/raw/before-$method.json")"
done

say "the same read through the keeper's own client, from the runner container"
if client maker_health '{}' > "$OUT/raw/client-maker_health.json" 2> "$OUT/raw/client-maker_health.err"; then
  ok "the keeper's transport reaches the real maker's socket"
  head -c 600 "$OUT/raw/client-maker_health.json"; echo
else
  bad "the keeper's transport could not call maker_health"
  cat "$OUT/raw/client-maker_health.err"
fi

say "keeper status (reads only)"
if keeper status 2>&1 | tee "$OUT/status-1.txt"; then ok "status"; else bad "status failed"; fi
keeper status --json > "$OUT/status-1.json" 2> "$OUT/status-1.err" || true

say "inventory guard: an offer larger than the maker's LEZ balance is not published"
keeper tick 2>&1 | tee "$OUT/tick-0-guard.txt"
guard=${PIPESTATUS[0]}
if grep -q "inventory_low" "$OUT/tick-0-guard.txt" && [[ -z "$(active_keeper_offers)" ]]; then
  ok "the keeper held the route back (inventory_low) and the maker lists no offer (exit $guard)"
else
  bad "the inventory guard did not hold the route back"
fi
raw maker_pair_list '{}' > "$OUT/raw/after-guard-maker_pair_list.json"

say "the operator lowers the largest offer to 10,000 sat, which the balance covers"
write_config 10000

say "tick 1: save the route's terms and publish one offer"
keeper tick 2>&1 | tee "$OUT/tick-1.txt"
tick1=${PIPESTATUS[0]}
keeper_offers="$(active_keeper_offers)"
raw maker_offer_list '{"states":["active"]}' > "$OUT/raw/after-tick1-offers.json"
if [[ $tick1 -eq 0 ]]; then ok "tick 1 exited 0"; else bad "tick 1 exited $tick1"; fi
if [[ -n "$keeper_offers" ]]; then
  ok "the maker lists an active offer published by the keeper: $(echo "$keeper_offers" | tr '\n' ' ')"
else
  bad "the maker lists no active offer from the keeper after tick 1"
fi
first_offer="$(echo "$keeper_offers" | head -1)"
raw maker_pair_list '{}' > "$OUT/raw/after-tick1-maker_pair_list.json"
raw maker_local_price_list '{}' > "$OUT/raw/after-tick1-maker_local_price_list.json"
raw maker_health '{}' > "$OUT/raw/after-tick1-maker_health.json"

say "tick 2: nothing to do"
keeper tick 2>&1 | tee "$OUT/tick-2.txt"
tick2=${PIPESTATUS[0]}
after2="$(active_keeper_offers)"
if [[ $tick2 -eq 0 && "$after2" == "$keeper_offers" && -n "$after2" ]]; then
  ok "the second tick left the same offer in place"
else
  bad "the second tick changed the offers (exit $tick2): before [$keeper_offers] after [$after2]"
fi

say "reprice: the reference price moves 5%, the keeper replaces the offer"
write_price 105000
keeper tick 2>&1 | tee "$OUT/tick-3.txt"
tick3=${PIPESTATUS[0]}
after3="$(active_keeper_offers)"
raw maker_offer_list '{}' > "$OUT/raw/after-reprice-offers.json"
raw maker_local_price_list '{}' > "$OUT/raw/after-reprice-maker_local_price_list.json"
if [[ $tick3 -eq 0 && -n "$after3" && "$after3" != "$keeper_offers" ]]; then
  ok "a new offer replaced $first_offer: $(echo "$after3" | tr '\n' ' ')"
else
  bad "repricing did not replace the offer (exit $tick3): before [$keeper_offers] after [$after3]"
fi

say "pause the route: the keeper withdraws its offer"
keeper pause --pair bitcoin --direction taker-sells-foreign --reason "real-maker check" 2>&1 | tee "$OUT/pause.txt"
keeper tick 2>&1 | tee "$OUT/tick-4.txt"
after4="$(active_keeper_offers)"
if [[ -z "$after4" ]]; then ok "no active keeper offer while paused"; else bad "still active while paused: $after4"; fi

say "resume: the keeper publishes again"
keeper resume --pair bitcoin --direction taker-sells-foreign 2>&1 | tee "$OUT/resume.txt"
keeper tick 2>&1 | tee "$OUT/tick-5.txt"
tick5=${PIPESTATUS[0]}
after5="$(active_keeper_offers)"
if [[ $tick5 -eq 0 && -n "$after5" ]]; then ok "active again: $(echo "$after5" | tr '\n' ' ')"; else bad "no active keeper offer after resume (exit $tick5)"; fi

say "journal and report"
if keeper journal verify 2>&1 | tee "$OUT/journal-verify.txt"; then ok "journal chain verifies"; else bad "journal verify failed"; fi
keeper report --output /state/report.md > "$OUT/report.txt" 2>&1 || bad "report failed"
cp "$OUT/state/report.md" "$OUT/report.md" 2>/dev/null || true
sed -n '1,60p' "$OUT/report.md" 2>/dev/null || true

say "the maker's own answers after the run (raw)"
for method in maker_health maker_pair_list maker_local_price_list maker_offer_list; do
  raw "$method" '{}' > "$OUT/raw/after-$method.json" 2>/dev/null
  printf '%-28s %s\n' "$method" "$(head -c 900 "$OUT/raw/after-$method.json")"
done
docker exec "$MAKER" sh -c 'cat /proc/1/cmdline 2>/dev/null | tr "\0" " "; echo' > "$OUT/maker-cmdline.txt" 2>/dev/null || true
docker inspect --format '{{.Config.Image}} {{.Image}}' "$MAKER" > "$OUT/maker-image.txt" 2>/dev/null || true

say "result"
if [[ $failures -eq 0 ]]; then
  echo "all checks passed against the real maker ($(cat "$OUT/maker-image.txt" 2>/dev/null))"
else
  echo "$failures check(s) failed"
fi
exit "$failures"
