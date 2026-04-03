use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::sync::broadcast;
use tokio::time::{self, Duration};

use crate::models::Fill;
use crate::redis::RedisClient;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsMessage {
    Fill {
        maker_order_id: u64,
        taker_order_id: u64,
        symbol: String,
        price: u64,
        qty: u64,
        timestamp: u64,
    },
}

impl From<Fill> for WsMessage {
    fn from(f: Fill) -> Self {
        WsMessage::Fill {
            maker_order_id: f.maker_order_id,
            taker_order_id: f.taker_order_id,
            symbol: f.symbol,
            price: f.price,
            qty: f.qty,
            timestamp: f.timestamp,
        }
    }
}

pub type FillTx = broadcast::Sender<Fill>;

static ACTIVE_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

pub async fn start_fill_subscriber(
    redis: &RedisClient,
    broadcast_capacity: usize,
) -> Result<FillTx, crate::redis::RedisError> {
    let (fill_tx, _) = broadcast::channel::<Fill>(broadcast_capacity);
    let fill_tx_clone = fill_tx.clone();

    let mut fill_rx = redis.subscribe_fills(broadcast_capacity).await?;

    tokio::spawn(async move {
        while let Some(fill) = fill_rx.recv().await {
            let _ = fill_tx_clone.send(fill);
        }
        tracing::warn!("fill broadcast relay stopped");
    });

    Ok(fill_tx)
}

const PING_INTERVAL: Duration = Duration::from_secs(30);

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(fill_tx): State<FillTx>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, fill_tx))
}

async fn handle_socket(socket: WebSocket, fill_tx: FillTx) {
    let conn_id = ACTIVE_CONNECTIONS.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(connections = conn_id, "websocket client connected");

    let mut fill_rx = fill_tx.subscribe();
    let (mut ws_tx, mut ws_rx) = socket.split();

    let mut ping_interval = time::interval(PING_INTERVAL);
    ping_interval.tick().await;
    let mut awaiting_pong = false;

    loop {
        tokio::select! {
            result = fill_rx.recv() => {
                match result {
                    Ok(fill) => {
                        let msg = WsMessage::from(fill);
                        let json = serde_json::to_string(&msg)
                            .expect("WsMessage serialization cannot fail");

                        if ws_tx.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("websocket client lagged, skipped {n} fills");
                        continue;
                    }
                    Err(_) => {
                        let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                            code: 1001,
                            reason: "server shutting down".into(),
                        }))).await;
                        break;
                    }
                }
            }

            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Pong(_))) => {
                        awaiting_pong = false;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }

            _ = ping_interval.tick() => {
                if awaiting_pong {
                    tracing::info!("websocket client failed pong check, disconnecting");
                    break;
                }
                if ws_tx.send(Message::Ping(vec![].into())).await.is_err() {
                    break;
                }
                awaiting_pong = true;
            }
        }
    }

    let remaining = ACTIVE_CONNECTIONS.fetch_sub(1, Ordering::Relaxed) - 1;
    tracing::info!(connections = remaining, "websocket client disconnected");
}
