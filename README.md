# Prediction Market Order Matching Engine

A toy matching engine in Rust for a prediction market. Supports limit orders with price-time priority, partial fills, and horizontal scaling via Redis.

## Architecture

```
                    ┌─────────────┐   ┌─────────────┐
                    │ API Server A │   │ API Server B │  ... N instances
                    │  POST /orders│   │  GET /ws     │
                    └──────┬───────┘   └──────┬───────┘
                LPUSH      │    INCR          │  SUBSCRIBE
                           ▼                  ▼
               ┌──────────────────────────────────────┐
               │              R E D I S                │
               │                                       │
               │  List: "orders"     [o3, o2, o1] ──────── order queue (FIFO)
               │  PubSub: "fills"                 ──────── fill broadcast
               │  Key: "orderbook:{symbol}"       ──────── snapshot cache
               │  Key: "next_order_id"            ──────── global ID sequence
               │  Key: "matching_engine_lock"     ──────── distributed lock
               │                                       │
               └──────────┬───────────────▲────────────┘
                  BRPOP   │               │  PUBLISH / SET
                          ▼               │
               ┌──────────────────────────────────────┐
               │     Matching Engine (single holder)   │
               │                                       │
               │  ┌─────────────────────────────────┐  │
               │  │  In-Memory OrderBook per symbol  │  │
               │  │  BTreeMap<price, VecDeque<Order>> │  │
               │  └─────────────────────────────────┘  │
               └──────────────────────────────────────┘
```

Every instance runs the same binary. Each one:
1. Accepts HTTP requests and pushes orders into Redis
2. Attempts to acquire the engine lock (only one succeeds)
3. Subscribes to Redis PubSub for fill broadcast to WebSocket clients

## Matching Algorithm

The engine uses **price-time priority** (FIFO within each price level):

```
Incoming BUY order (price=105, qty=10)
         │
         ▼
    ┌─────────────────────────────────────────────┐
    │ Scan asks from LOWEST price upward           │
    │                                              │
    │   Ask @ 100: [maker1(qty=3), maker2(qty=4)] │  ◄── match first (best price)
    │   Ask @ 102: [maker3(qty=5)]                 │  ◄── match second
    │   Ask @ 108: [maker4(qty=2)]                 │  ◄── skip (108 > 105)
    │                                              │
    │ Fill 1: buyer ↔ maker1, price=100, qty=3     │  ◄── maker's (resting) price
    │ Fill 2: buyer ↔ maker2, price=100, qty=4     │  ◄── FIFO within level
    │ Fill 3: buyer ↔ maker3, price=102, qty=3     │  ◄── partial fill (3 of 5)
    │                                              │
    │ Remaining qty: 0 (fully filled)              │
    │ maker3 rests with remaining_qty=2            │
    └─────────────────────────────────────────────┘
```

Key rules:
- **Buy orders** match against asks where `ask.price <= buy.price`, lowest ask first
- **Sell orders** match against bids where `bid.price >= sell.price`, highest bid first
- **Trade price** is always the **maker's** (resting) price, giving price improvement to the taker
- **Partial fills** are supported: both maker and taker track `remaining_qty`
- Fully filled makers are removed from the book; unfilled taker remainder rests as a new maker

## Order Book Data Structure

```rust
pub struct OrderBook {
    pub bids: BTreeMap<u64, VecDeque<Order>>,  // price → FIFO queue
    pub asks: BTreeMap<u64, VecDeque<Order>>,  // price → FIFO queue
}
```

**Why `BTreeMap<u64, VecDeque<Order>>`:**

- `BTreeMap` keeps price levels sorted. Iterating bids in reverse gives highest-first; iterating asks forward gives lowest-first. This is exactly the access pattern matching needs.
- `VecDeque` gives O(1) `push_back` (new orders) and `pop_front` (fill oldest first), enforcing FIFO / time priority within a price level.
- `u64` prices avoid floating-point comparison bugs. Prices are in the smallest unit (e.g. cents), so `$100.50` is stored as `10050`.

**Trade-offs vs. alternatives:**
- A `HashMap` would need sorting on every match. `BTreeMap` keeps things sorted at O(log n) insert cost.
- A skip list or custom arena allocator would be faster for production HFT, but `BTreeMap` + `VecDeque` is correct, readable, and fast enough for a toy system.

## API Endpoints

### `POST /orders`

Submit a new limit order. Returns `202 Accepted` — the order is queued in Redis for the engine to process. Fills arrive asynchronously via WebSocket.

```bash
curl -X POST http://localhost:3000/orders \
  -H "Content-Type: application/json" \
  -d '{"symbol": "BTC/USD", "side": "buy", "price": 50000, "qty": 10}'
```

```json
{
  "order": {
    "id": 1,
    "symbol": "BTC/USD",
    "side": "buy",
    "price": 50000,
    "qty": 10,
    "remaining_qty": 10,
    "timestamp": 1712200000000
  }
}
```

Validation: `symbol` must be non-empty, `price` and `qty` must be > 0. Returns `400` with `{"error": "..."}` on failure.

### `GET /orderbook?symbol=BTC/USD`

Returns the aggregated orderbook snapshot (read from Redis). Bids are sorted highest price first, asks lowest first.

```json
{
  "symbol": "BTC/USD",
  "bids": [
    {"price": 50000, "qty": 25},
    {"price": 49900, "qty": 10}
  ],
  "asks": [
    {"price": 50100, "qty": 15},
    {"price": 50200, "qty": 8}
  ]
}
```

### `GET /ws`

WebSocket connection for real-time fill notifications. All fills from all symbols are broadcast to all connected clients.

```json
{
  "type": "fill",
  "maker_order_id": 1,
  "taker_order_id": 2,
  "symbol": "BTC/USD",
  "price": 50000,
  "qty": 10,
  "timestamp": 1712200000000
}
```

## How to Run

### Prerequisites

- Rust (edition 2024)
- Redis server running locally

### Start Redis

```bash
# macOS
brew install redis && redis-server

# Docker
docker run -d -p 6379:6379 redis:7
```

### Run the server

```bash
cargo run
```

The server starts on `http://localhost:3000`. Override the Redis URL with:

```bash
REDIS_URL=redis://your-redis-host:6379/ cargo run
```

### Run multiple instances

```bash
# Terminal 1
PORT=3000 cargo run  # this instance will likely win the engine lock

# Terminal 2
PORT=3001 cargo run  # accepts orders, broadcasts fills, engine on standby
```

Both accept orders. Only one runs the matching engine. If the lock holder dies, the other takes over within ~10 seconds.

### Run tests

```bash
cargo test
```

## Design Questions

### 1. How does the system handle multiple API server instances without double-matching?

Three mechanisms work together:

**Single-writer engine via Redis distributed lock.** Only one instance holds the `matching_engine_lock` key at a time, acquired with `SET NX PX` (atomic, no race window). That instance is the only one calling `BRPOP` on the order queue. All other instances retry `acquire_lock` every 2 seconds and run as standby.

**Redis List as a serialization point.** All API servers `LPUSH` orders into the same Redis list. The single engine instance `BRPOP`s them sequentially. Because `BRPOP` is atomic — Redis pops and returns in one operation — no two processes can receive the same order. The list enforces a single total order on all incoming orders across all API servers.

**Lock renewal with Lua CAS.** The lock holder renews every 3 seconds with a 10-second TTL. Renewal uses a Lua script that atomically checks `GET key == holder` before calling `PEXPIRE`. If the engine crashes, the lock expires after 10 seconds and a standby instance takes over. If Redis is temporarily unreachable, the engine stops processing (it can't renew), preventing split-brain.

### 2. What data structure did you use for the order book and why?

`BTreeMap<u64, VecDeque<Order>>` — see the [Order Book Data Structure](#order-book-data-structure) section above. The short version: `BTreeMap` gives sorted price levels with O(log n) operations, `VecDeque` gives FIFO within each level with O(1) push/pop. Integer prices avoid floating-point bugs.

### 3. What breaks first under production load?

**The Redis order queue becomes the bottleneck.** Every order goes through a single Redis list with a single `BRPOP` consumer. At high throughput:

- `BRPOP` latency (~0.1ms per pop) caps the engine at roughly 10,000 orders/second. A production exchange needs 100x that.
- The Redis ↔ engine round-trip adds latency on every order. An in-process engine with a lock-free queue would be microseconds, not milliseconds.
- `PUBLISH` for every fill and `SET` for every snapshot compounds the per-order Redis cost.

**Second to break: the in-memory orderbook after engine restart.** If the lock-holding engine crashes, the standby takes over with an empty orderbook. All resting orders are lost. Production systems would need orderbook snapshots + replay from a write-ahead log.

**Third: WebSocket fan-out.** Every fill is broadcast to every client regardless of which symbol they care about. At scale, clients would need subscription filtering (e.g., subscribe to specific symbols).

### 4. What would you build next with another 4 hours?

1. **Order cancellation** (`DELETE /orders/:id`). Add a cancel command to the Redis queue. The engine removes the order from the book and publishes a cancellation event. This is the most critical missing feature for any real market.

2. **Orderbook persistence and replay.** Write every processed order to a Redis Stream (append-only log). On engine failover, the new instance replays the stream to rebuild the in-memory orderbook instead of starting empty. This eliminates the biggest reliability gap.

3. **Symbol-filtered WebSocket subscriptions.** Let clients send `{"subscribe": ["BTC/USD"]}` on the WebSocket. Only forward fills for subscribed symbols. This reduces bandwidth waste and is essential for multi-market deployments.

4. **Integration tests with a real Redis instance.** Spin up Redis in a test container, submit orders via HTTP, assert fills arrive on the WebSocket, verify orderbook snapshots. The current unit tests cover matching logic but not the distributed plumbing.

## Project Structure

```
src/
  main.rs        — startup, Axum router, state wiring
  models.rs      — Order, Fill, OrderBookSnapshot, Side, NewOrder
  orderbook.rs   — BTreeMap+VecDeque order book with matching logic + tests
  engine.rs      — distributed lock, BRPOP loop, fill publishing
  redis.rs       — RedisClient: lock, queue, pubsub, snapshot helpers
  api.rs         — POST /orders, GET /orderbook handlers
  ws.rs          — WebSocket upgrade, fill broadcast, ping/pong keepalive
```
