use std::collections::HashMap;

use tokio::sync::watch;
use tokio::time::{self, Duration};

use crate::models::{Fill, Order};
use crate::orderbook::OrderBook;
use crate::redis::RedisClient;

const LOCK_TTL_MS: u64 = 10_000;
const LOCK_RENEW_INTERVAL: Duration = Duration::from_secs(3);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const POP_TIMEOUT_SECS: f64 = 1.0;

struct EngineState {
    books: HashMap<String, OrderBook>,
}

impl EngineState {
    fn new() -> Self {
        Self {
            books: HashMap::new(),
        }
    }

    fn process_order(&mut self, mut order: Order) -> (Order, Vec<Fill>) {
        let book = self
            .books
            .entry(order.symbol.clone())
            .or_insert_with(|| OrderBook::new(order.symbol.clone()));

        let fills = book.match_order(&mut order);

        if order.remaining_qty > 0 {
            book.add_order(order.clone());
        }

        (order, fills)
    }

    fn snapshot(&self, symbol: &str) -> Option<crate::models::OrderBookSnapshot> {
        self.books.get(symbol).map(|book| book.snapshot())
    }
}

fn spawn_lock_renewal(
    redis: RedisClient,
    holder: String,
) -> (watch::Receiver<bool>, tokio::task::JoinHandle<()>) {
    let (stop_tx, stop_rx) = watch::channel(false);

    let handle = tokio::spawn(async move {
        let mut interval = time::interval(LOCK_RENEW_INTERVAL);
        interval.tick().await;

        loop {
            interval.tick().await;

            match redis.renew_lock(&holder, LOCK_TTL_MS).await {
                Ok(true) => {
                    tracing::trace!("engine lock renewed");
                }
                Ok(false) => {
                    tracing::warn!("engine lock lost — another instance took over");
                    let _ = stop_tx.send(true);
                    return;
                }
                Err(e) => {
                    tracing::error!("engine lock renewal failed: {e}");
                    let _ = stop_tx.send(true);
                    return;
                }
            }
        }
    });

    (stop_rx, handle)
}

async fn run_engine(redis: &RedisClient, holder: &str) {
    let mut state = EngineState::new();

    let (mut stop_rx, renewal_handle) =
        spawn_lock_renewal(redis.clone(), holder.to_string());

    tracing::info!("engine loop started (holder={holder})");

    loop {
        if *stop_rx.borrow() {
            break;
        }

        tokio::select! {
            biased;

            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }

            result = redis.pop_order(POP_TIMEOUT_SECS) => {
                match result {
                    Ok(Some(order)) => {
                        let symbol = order.symbol.clone();
                        let (processed, fills) = state.process_order(order);

                        tracing::info!(
                            order_id = processed.id,
                            symbol = %processed.symbol,
                            side = ?processed.side,
                            fills = fills.len(),
                            remaining = processed.remaining_qty,
                            "order matched"
                        );

                        for fill in &fills {
                            if let Err(e) = redis.publish_fill(fill).await {
                                tracing::error!("fill publish failed: {e}");
                            }
                        }

                        if let Some(snap) = state.snapshot(&symbol) {
                            if let Err(e) = redis.store_snapshot(&snap).await {
                                tracing::error!("snapshot store failed: {e}");
                            }
                        }
                    }
                    Ok(None) => {
                    }
                    Err(e) => {
                        tracing::error!("pop_order failed: {e}");
                        time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }

    renewal_handle.abort();
    tracing::info!("engine loop stopped (holder={holder})");
}

pub fn start_matching_engine(redis: RedisClient) -> tokio::task::JoinHandle<()> {
    let holder = format!(
        "engine-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );

    tokio::spawn(async move {
        tracing::info!("matching engine starting (holder={holder})");

        loop {
            match redis.acquire_lock(&holder, LOCK_TTL_MS).await {
                Ok(true) => {
                    tracing::info!("acquired matching engine lock");
                    run_engine(&redis, &holder).await;

                    if let Err(e) = redis.release_lock(&holder).await {
                        tracing::error!("lock release failed: {e}");
                    }
                    tracing::info!("released matching engine lock");
                }
                Ok(false) => {
                    tracing::debug!("engine lock held by another instance, retrying");
                }
                Err(e) => {
                    tracing::error!("lock acquire failed: {e}");
                }
            }

            time::sleep(LOCK_RETRY_INTERVAL).await;
        }
    })
}
