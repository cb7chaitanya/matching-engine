mod api;
mod engine;
mod models;
mod orderbook;
mod redis;
mod ws;

use axum::routing::{get, post};
use axum::Router;
use tokio::net::TcpListener;

use crate::redis::RedisClient;
use crate::ws::FillTx;

#[derive(Clone)]
struct AppState {
    redis: RedisClient,
    fill_tx: FillTx,
}

impl axum::extract::FromRef<AppState> for RedisClient {
    fn from_ref(state: &AppState) -> Self {
        state.redis.clone()
    }
}

impl axum::extract::FromRef<AppState> for FillTx {
    fn from_ref(state: &AppState) -> Self {
        state.fill_tx.clone()
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1/".into());

    let redis = RedisClient::new(&redis_url)
        .await
        .expect("failed to connect to redis");

    engine::start_matching_engine(redis.clone());

    let fill_tx = ws::start_fill_subscriber(&redis, 4096)
        .await
        .expect("failed to start fill subscriber");

    let state = AppState {
        redis,
        fill_tx,
    };

    let app = Router::new()
        .route("/orders", post(api::place_order))
        .route("/orderbook", get(api::get_orderbook))
        .route("/ws", get(ws::ws_handler))
        .with_state(state);

    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());
    let addr = format!("0.0.0.0:{port}");
    tracing::info!("listening on {addr}");
    let listener = TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
