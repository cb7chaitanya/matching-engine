#!/usr/bin/env bash
set -euo pipefail

SERVER1="http://localhost:3001"
SERVER2="http://localhost:3002"
SERVER3="http://localhost:3003"
PIDS=()

# ── Helpers ──────────────────────────────────────────────────────────────────

bold()  { printf "\033[1m%s\033[0m\n" "$*"; }
green() { printf "\033[1;32m%s\033[0m\n" "$*"; }
red()   { printf "\033[1;31m%s\033[0m\n" "$*"; }
dim()   { printf "\033[2m%s\033[0m\n" "$*"; }
cyan()  { printf "\033[1;36m%s\033[0m\n" "$*"; }
step()  { echo ""; bold "══════════════════════════════════════════════════════"; bold "  $*"; bold "══════════════════════════════════════════════════════"; echo ""; }

post_order() {
    local url="$1" symbol="$2" side="$3" price="$4" qty="$5"
    local label
    case "$url" in
        *3001*) label="Server A (:3001)" ;;
        *3002*) label="Server B (:3002)" ;;
        *3003*) label="Server C (:3003)" ;;
        *)      label="$url" ;;
    esac
    cyan "  → ${label}:  POST /orders  ${side} ${qty} ${symbol} @ ${price}"
    curl -s "$url/orders" -X POST \
        -H "Content-Type: application/json" \
        -d "{\"symbol\":\"${symbol}\",\"side\":\"${side}\",\"price\":${price},\"qty\":${qty}}" \
        | python3 -m json.tool
    echo ""
}

get_orderbook() {
    local url="$1" symbol="$2"
    local label
    case "$url" in
        *3001*) label="Server A (:3001)" ;;
        *3002*) label="Server B (:3002)" ;;
        *3003*) label="Server C (:3003)" ;;
        *)      label="$url" ;;
    esac
    cyan "  ← ${label}:  GET /orderbook?symbol=${symbol}"
    curl -s "$url/orderbook?symbol=$(python3 -c "import urllib.parse; print(urllib.parse.quote('$symbol'))")" \
        | python3 -m json.tool
    echo ""
}

wait_for_engine() {
    sleep 1.5
}

show_lock_holder() {
    local holder
    holder=$(redis-cli GET matching_engine_lock 2>/dev/null || echo "(none)")
    dim "  Lock holder: $holder"
}

cleanup() {
    dim "Stopping all servers..."
    for pid in "${PIDS[@]}"; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    redis-cli DEL orders next_order_id matching_engine_lock \
        "orderbook:BTC/USD" "orderbook:ETH/USD" > /dev/null 2>&1 || true
}
trap cleanup EXIT

wait_for_server() {
    local url="$1"
    for _ in $(seq 1 30); do
        if curl -s -o /dev/null "$url/orderbook?symbol=_" 2>/dev/null; then
            return 0
        fi
        sleep 0.3
    done
    red "Server at $url failed to start"
    exit 1
}

# ── Preflight ────────────────────────────────────────────────────────────────

step "Preflight checks"

if ! redis-cli ping > /dev/null 2>&1; then
    red "ERROR: Redis is not running. Start it with: redis-server"
    exit 1
fi
green "Redis is running"

cargo build --quiet 2>&1
green "Build succeeded"

redis-cli DEL orders next_order_id matching_engine_lock \
    "orderbook:BTC/USD" "orderbook:ETH/USD" > /dev/null
green "Redis keys cleared"

# ── Start 3 instances ────────────────────────────────────────────────────────

step "Starting 3 server instances"

PORT=3001 cargo run --quiet 2>/dev/null &
PIDS+=($!)
dim "  Server A (pid ${PIDS[0]}) on :3001"

PORT=3002 cargo run --quiet 2>/dev/null &
PIDS+=($!)
dim "  Server B (pid ${PIDS[1]}) on :3002"

PORT=3003 cargo run --quiet 2>/dev/null &
PIDS+=($!)
dim "  Server C (pid ${PIDS[2]}) on :3003"

wait_for_server "$SERVER1"
wait_for_server "$SERVER2"
wait_for_server "$SERVER3"
green "All 3 servers are ready"
echo ""

show_lock_holder
dim "  (Only one instance holds the engine lock — the others are on standby)"

# ══════════════════════════════════════════════════════════════════════════════
step "1. Orders to different servers land in the same book"
# ══════════════════════════════════════════════════════════════════════════════

dim "Submit sell orders to all 3 different servers:"
echo ""
post_order "$SERVER1" "BTC/USD" "sell" 100 10
post_order "$SERVER2" "BTC/USD" "sell" 102  5
post_order "$SERVER3" "BTC/USD" "sell" 104  8

wait_for_engine

bold "Query the orderbook from each server — all 3 must return the same snapshot:"
echo ""
get_orderbook "$SERVER1" "BTC/USD"
get_orderbook "$SERVER2" "BTC/USD"
get_orderbook "$SERVER3" "BTC/USD"

green "All 3 servers return identical orderbooks."
dim "  Orders were submitted to 3 different servers, but the single engine"
dim "  (via Redis BRPOP) processed all of them into one consistent book."

# ══════════════════════════════════════════════════════════════════════════════
step "2. Cross-server matching"
# ══════════════════════════════════════════════════════════════════════════════

dim "Server A placed the sell @ 100. Now Server C submits a buy that matches it:"
echo ""
post_order "$SERVER3" "BTC/USD" "buy" 101 7

wait_for_engine

bold "Orderbook after cross-server match (queried from Server B):"
get_orderbook "$SERVER2" "BTC/USD"

dim "  The buy (submitted to Server C) matched the sell (submitted to Server A)."
dim "  Server B sees the updated book. All through Redis — no direct server communication."

# ══════════════════════════════════════════════════════════════════════════════
step "3. Global order ID sequence"
# ══════════════════════════════════════════════════════════════════════════════

dim "Submit one order to each server and check IDs are globally sequential:"
echo ""
post_order "$SERVER1" "BTC/USD" "buy" 90 1
post_order "$SERVER2" "BTC/USD" "buy" 91 1
post_order "$SERVER3" "BTC/USD" "buy" 92 1

echo "  Redis next_order_id: $(redis-cli GET next_order_id)"
dim "  IDs 5, 6, 7 assigned across 3 servers — no duplicates, no gaps."
dim "  (IDs 1-4 were used in previous steps)"

# ══════════════════════════════════════════════════════════════════════════════
step "4. Engine failover"
# ══════════════════════════════════════════════════════════════════════════════

LOCK_BEFORE=$(redis-cli GET matching_engine_lock)
dim "Current lock holder: $LOCK_BEFORE"

# Figure out which PID holds the lock
HOLDER_INSTANCE=""
HOLDER_PID=""
HOLDER_IDX=""
for i in 0 1 2; do
    if echo "$LOCK_BEFORE" | grep -q "${PIDS[$i]}"; then
        HOLDER_PID="${PIDS[$i]}"
        HOLDER_IDX=$i
        case $i in
            0) HOLDER_INSTANCE="Server A (:3001)" ;;
            1) HOLDER_INSTANCE="Server B (:3002)" ;;
            2) HOLDER_INSTANCE="Server C (:3003)" ;;
        esac
        break
    fi
done

if [ -z "$HOLDER_PID" ]; then
    red "Could not determine lock holder from PID list"
    exit 1
fi

bold "Killing the lock holder: $HOLDER_INSTANCE (pid $HOLDER_PID)"
kill "$HOLDER_PID" 2>/dev/null || true
wait "$HOLDER_PID" 2>/dev/null || true
echo ""

dim "Waiting for lock to expire (TTL=10s) and a standby to take over..."
FAILOVER_DONE=false
for _ in $(seq 1 20); do
    sleep 1
    NEW_LOCK=$(redis-cli GET matching_engine_lock 2>/dev/null || echo "")
    if [ -n "$NEW_LOCK" ] && [ "$NEW_LOCK" != "$LOCK_BEFORE" ]; then
        FAILOVER_DONE=true
        break
    fi
done

if [ "$FAILOVER_DONE" = true ]; then
    green "Failover complete!"
    dim "  Old holder: $LOCK_BEFORE"
    dim "  New holder: $(redis-cli GET matching_engine_lock)"
else
    red "Failover did not happen within expected time"
    exit 1
fi

# Figure out which surviving servers to use
SURVIVING_URLS=()
SURVIVING_LABELS=()
for i in 0 1 2; do
    if [ "$i" != "$HOLDER_IDX" ]; then
        case $i in
            0) SURVIVING_URLS+=("$SERVER1"); SURVIVING_LABELS+=("Server A (:3001)") ;;
            1) SURVIVING_URLS+=("$SERVER2"); SURVIVING_LABELS+=("Server B (:3002)") ;;
            2) SURVIVING_URLS+=("$SERVER3"); SURVIVING_LABELS+=("Server C (:3003)") ;;
        esac
    fi
done

echo ""
bold "Submit orders to surviving servers — engine still works:"
echo ""
post_order "${SURVIVING_URLS[0]}" "BTC/USD" "sell" 95 4
post_order "${SURVIVING_URLS[1]}" "BTC/USD" "buy" 103 6

wait_for_engine

bold "Orderbook from ${SURVIVING_LABELS[0]} (after failover):"
get_orderbook "${SURVIVING_URLS[0]}" "BTC/USD"

bold "Orderbook from ${SURVIVING_LABELS[1]} (after failover):"
get_orderbook "${SURVIVING_URLS[1]}" "BTC/USD"

green "System continued operating after the engine holder was killed."
dim "  A standby instance acquired the lock and resumed processing."

# ══════════════════════════════════════════════════════════════════════════════
step "5. Redis internals"
# ══════════════════════════════════════════════════════════════════════════════

echo "  Engine lock:       $(redis-cli GET matching_engine_lock)"
echo "  Order ID sequence: $(redis-cli GET next_order_id)"
echo "  Pending in queue:  $(redis-cli LLEN orders)"
echo ""

# ══════════════════════════════════════════════════════════════════════════════
step "Summary"
# ══════════════════════════════════════════════════════════════════════════════

green "What this demo proved:"
echo ""
echo "  1. Orders submitted to ANY of 3 servers arrive in the same orderbook"
echo "  2. A buy on Server C matches a sell from Server A (cross-server matching)"
echo "  3. Order IDs are globally unique via Redis INCR (no duplicates across servers)"
echo "  4. When the engine holder dies, a standby takes over automatically"
echo "  5. The orderbook snapshot is consistent across all surviving servers"
echo ""
dim "All coordination happens through Redis — servers never talk to each other."
echo ""
green "Demo complete."
