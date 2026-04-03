use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::models::{NewOrder, Order, OrderBookSnapshot};
use crate::redis::RedisClient;

#[derive(Debug)]
pub enum ApiError {
    Validation(String),
    RedisUnavailable(String),
    NotFound(String),
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            ApiError::Validation(msg) => (StatusCode::BAD_REQUEST, msg),
            ApiError::RedisUnavailable(msg) => (StatusCode::SERVICE_UNAVAILABLE, msg),
            ApiError::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
        };

        (status, Json(ErrorBody { error: message })).into_response()
    }
}

#[derive(Serialize)]
pub struct PlaceOrderResponse {
    pub order: Order,
}

pub async fn place_order(
    State(redis): State<RedisClient>,
    Json(new_order): Json<NewOrder>,
) -> Result<(StatusCode, Json<PlaceOrderResponse>), ApiError> {
    validate_new_order(&new_order)?;

    let id = redis
        .generate_order_id()
        .await
        .map_err(|e| ApiError::RedisUnavailable(format!("id generation failed: {e}")))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let order = Order {
        id,
        symbol: new_order.symbol,
        side: new_order.side,
        price: new_order.price,
        qty: new_order.qty,
        remaining_qty: new_order.qty,
        timestamp: now,
    };

    redis
        .push_order(&order)
        .await
        .map_err(|e| ApiError::RedisUnavailable(format!("order queue push failed: {e}")))?;

    tracing::info!(
        order_id = order.id,
        symbol = %order.symbol,
        side = ?order.side,
        price = order.price,
        qty = order.qty,
        "order queued"
    );

    Ok((StatusCode::ACCEPTED, Json(PlaceOrderResponse { order })))
}

fn validate_new_order(order: &NewOrder) -> Result<(), ApiError> {
    if order.symbol.is_empty() {
        return Err(ApiError::Validation("symbol must not be empty".into()));
    }
    if order.price == 0 {
        return Err(ApiError::Validation("price must be greater than 0".into()));
    }
    if order.qty == 0 {
        return Err(ApiError::Validation("qty must be greater than 0".into()));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct OrderBookQuery {
    pub symbol: String,
}

pub async fn get_orderbook(
    State(redis): State<RedisClient>,
    Query(params): Query<OrderBookQuery>,
) -> Result<Json<OrderBookSnapshot>, ApiError> {
    if params.symbol.is_empty() {
        return Err(ApiError::Validation("symbol must not be empty".into()));
    }

    let snap = redis
        .get_snapshot(&params.symbol)
        .await
        .map_err(|e| ApiError::RedisUnavailable(format!("snapshot read failed: {e}")))?;

    snap.map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("no orderbook for symbol '{}'", params.symbol)))
}
