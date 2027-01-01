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
minimum_foreign_units = 100000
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
# The devnet gives the maker 2,000,000 LEZ units. At about 0.995 LEZ units per
# sat, an offer of up to 5,000,000 sat needs 4,975,000: more than it has.
# (Amounts stay in the hundreds of thousands of sat because the Taker refuses
# a Bitcoin lock whose fee is more than 5% of the amount.)
write_config 5000000
write_price 1000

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

say "the operator lowers the largest offer to 500,000 sat, which the balance covers"
write_config 500000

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
write_price 1050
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

say "a real swap: the Taker Node takes the keeper's offer (BTC for LEZ)"
TAKER="${TAKER_CONTAINER:-lez-taker-node}"
tk() { # tk METHOD PARAM_JSON, on the Taker's own socket
  docker exec "$TAKER" curl -sS --max-time 1440 --unix-socket /run/lez/taker/node.sock \
    -H 'content-type: application/json' \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":[$2]}" http://localhost/
}
route_json="{\"pair\":\"$ROUTE_PAIR\",\"direction\":\"$ROUTE_DIRECTION\"}"
tk taker_health '{"schema_version":1}' > "$OUT/raw/taker-health.json" 2>&1
echo "  taker_health: $(head -c 500 "$OUT/raw/taker-health.json")"
tk taker_wallet_balances_v1 '{"schema_version":1}' > "$OUT/raw/taker-balances.json" 2>&1
echo "  taker balances: $(head -c 500 "$OUT/raw/taker-balances.json")"
take_offer="$(echo "$after5" | head -1)"
take_units=500000
swap_id=""
swap_state="not started"
if [[ -z "$take_offer" || "${SKIP_SWAP:-0}" == 1 ]]; then
  bad "no keeper offer to take; the swap was not tried"
else
  offer_view=""
  for _ in $(seq 1 20); do
    tk taker_offer_list_v1 "{\"schema_version\":1,\"route\":$route_json}" > "$OUT/raw/taker-offer-list.json" 2>/dev/null
    offer_view="$(jq -c --arg id "$take_offer" '.result.offers[]? | select(.offer.id == $id)' "$OUT/raw/taker-offer-list.json" 2>/dev/null | head -1)"
    [[ -n "$offer_view" ]] && break
    sleep 3
  done
  if [[ -z "$offer_view" ]]; then
    bad "the Taker did not discover the keeper's offer $take_offer"
    head -c 600 "$OUT/raw/taker-offer-list.json"; echo
  else
    ok "the Taker discovered the keeper's offer $take_offer over the network"
    maker_identity="$(jq -c '.maker_identity' <<<"$offer_view")"
    envelope_sha="$(jq -c '.signed_envelope_sha256' <<<"$offer_view")"
    lez_units="$(jq -r --argjson u "$take_units" '.offer.price | ($u * .lez_units_per_lot / .foreign_units_per_lot | floor)' <<<"$offer_view")"
    echo "  the offer quotes $lez_units LEZ units for $take_units sat"
    tk taker_swap_initiate_v1 "{\"schema_version\":1,\"request_id\":\"mk-check-take-$(date +%s)\",\"offer_id\":\"$take_offer\",\"route\":$route_json,
      \"maker_identity\":$maker_identity,\"signed_envelope_sha256\":$envelope_sha,\"foreign_units\":$take_units,\"expected_lez_units\":$lez_units}" \
      > "$OUT/raw/taker-initiate.json" 2>&1
    swap_id="$(jq -r '.result.swap.swap_id // empty' "$OUT/raw/taker-initiate.json" 2>/dev/null)"
    if [[ -z "$swap_id" ]]; then
      bad "the Taker could not start the swap"
      head -c 900 "$OUT/raw/taker-initiate.json"; echo
      echo "  Taker log (its own lines, last 40):"
      docker logs "$TAKER" 2>&1 | grep -v -E 'delivery_module|chat_module|libp2p' | tail -n 40 | cut -c1-400
    else
      ok "swap started: $swap_id"
      tk taker_swap_lock_v1 "{\"schema_version\":1,\"swap_id\":\"$swap_id\"}" > "$OUT/raw/taker-lock.json" 2>&1
      head -c 300 "$OUT/raw/taker-lock.json"; echo
    fi
  fi
fi

if [[ -n "$swap_id" ]]; then
  say "the keeper keeps ticking while the two Nodes settle the swap"
  deadline=$(( $(date +%s) + ${SWAP_WAIT_SECONDS:-2400} ))
  claimed=0; n=0; saw_open=0; replacement=""
  : > "$OUT/swap-ticks.txt"
  while (( $(date +%s) < deadline )); do
    n=$((n + 1))
    tk taker_swap_monitor_v1 "{\"schema_version\":1,\"swap_id\":\"$swap_id\"}" > "$OUT/raw/taker-monitor-last.json" 2>/dev/null
    swap_state="$(jq -r '.result.state // "?"' "$OUT/raw/taker-monitor-last.json" 2>/dev/null)"
    generation="$(jq -r '.result.progress_generation // empty' "$OUT/raw/taker-monitor-last.json" 2>/dev/null)"
    maker_side="$(raw maker_actor_monitor_v1 "{\"id\":\"$swap_id\"}" | jq -r '.result | "\(.schedule_state // "?") \(.progress.observation // "-")"' 2>/dev/null)"
    maker_phase="$(raw swap_history '{}' | jq -r --arg id "$swap_id" '.result[]? | select(.id == $id) | .phase' 2>/dev/null)"
    { echo "---- tick during swap $n  $(date -u +%T)  taker: $swap_state  maker: $maker_side  phase: $maker_phase"; keeper tick 2>&1; } >> "$OUT/swap-ticks.txt"
    open_now="$(grep '^open swaps:' "$OUT/swap-ticks.txt" | tail -1 | awk '{print $3}')"
    [[ "${open_now:-0}" -ge 1 ]] && saw_open=1
    now_active="$(active_keeper_offers | head -1)"
    [[ -n "$now_active" && "$now_active" != "$take_offer" ]] && replacement="$now_active"
    echo "$(date -u +%T) taker: $swap_state | maker: $maker_side | phase: $maker_phase | keeper sees $open_now open, active offer: ${now_active:-none}"
    if [[ "$swap_state" == "claim_available" && "$claimed" == 0 && -n "$generation" ]]; then
      tk taker_swap_claim_v1 "{\"schema_version\":1,\"request_id\":\"mk-check-claim-$(date +%s)\",\"swap_id\":\"$swap_id\",\"expected_generation\":$generation}" | head -c 300; echo
      claimed=1
    fi
    case "$swap_state" in completed|refunded|attention_required) break ;; esac
    sleep 20
  done
  keeper tick > "$OUT/tick-after-swap.txt" 2>&1
  sleep 5
  keeper tick >> "$OUT/tick-after-swap.txt" 2>&1
  tail -n 25 "$OUT/tick-after-swap.txt"
  sudo chmod -R a+rX "$OUT/state" 2>/dev/null || true
  raw swap_history '{}' > "$OUT/raw/after-swap-swap_history.json"
  raw maker_wallet_balances_v1 '{}' > "$OUT/raw/after-swap-maker_wallet_balances_v1.json"
  raw maker_offer_list '{}' > "$OUT/raw/after-swap-maker_offer_list.json"
  echo "maker swap_history: $(head -c 600 "$OUT/raw/after-swap-swap_history.json")"
  echo "maker balances:     $(head -c 600 "$OUT/raw/after-swap-maker_wallet_balances_v1.json")"

  if [[ "$swap_state" == "completed" ]]; then ok "the swap completed on both chains"; else bad "the swap ended as: $swap_state"; fi
  if [[ "$saw_open" == 1 ]]; then ok "the keeper counted the open swap while it ran"; else bad "the keeper never reported an open swap"; fi
  if [[ -n "$replacement" ]]; then ok "the keeper published a fresh offer after the first was taken: $replacement"; else bad "no fresh keeper offer appeared after the first was taken"; fi
  if grep -q "\"swap_seen\".*$swap_id\|$swap_id.*\"swap_seen\"" "$OUT/state/journal.jsonl" 2>/dev/null; then ok "the journal recorded the swap"; else bad "the journal has no swap_seen record for $swap_id"; fi
  if [[ "$swap_state" == "completed" ]]; then
    if grep -q "swap_finished" "$OUT/state/journal.jsonl" 2>/dev/null; then ok "the journal recorded the swap's end"; else bad "the journal has no swap_finished record"; fi
  fi
fi

say "journal and report"
if keeper journal verify 2>&1 | tee "$OUT/journal-verify.txt"; then ok "journal chain verifies"; else bad "journal verify failed"; fi
keeper report --output /state/report.md > "$OUT/report.txt" 2>&1 || bad "report failed"
cp "$OUT/state/report.md" "$OUT/report.md" 2>/dev/null || true
sed -n '1,80p' "$OUT/report.md" 2>/dev/null || true
cp "$OUT/state/journal.jsonl" "$OUT/journal.jsonl" 2>/dev/null || true
if [[ -n "$swap_id" ]]; then
  if grep -q "$swap_id" "$OUT/report.md" 2>/dev/null; then ok "the operating report lists the swap"; else bad "the operating report does not list swap $swap_id"; fi
fi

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
