use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;
use futures_util::StreamExt;
use tokio::sync::mpsc;

use crate::models::{Fill, Order, OrderBookSnapshot};

pub type RedisError = redis::RedisError;

const ORDERS_QUEUE: &str = "orders";
const FILLS_CHANNEL: &str = "fills";
const ORDER_ID_SEQ: &str = "next_order_id";
const ENGINE_LOCK_KEY: &str = "matching_engine_lock";

#[derive(Clone)]
pub struct RedisClient {
    conn: MultiplexedConnection,
    url: String,
}

impl RedisClient {
    pub async fn new(url: &str) -> Result<Self, RedisError> {
        let client = redis::Client::open(url)?;
        let conn = client.get_multiplexed_async_connection().await?;
        Ok(Self {
            conn,
            url: url.to_string(),
        })
    }

    pub async fn acquire_lock(
        &self,
        holder: &str,
        ttl_ms: u64,
    ) -> Result<bool, RedisError> {
        let mut conn = self.conn.clone();
        let result: Option<String> = redis::cmd("SET")
            .arg(ENGINE_LOCK_KEY)
            .arg(holder)
            .arg("NX")
            .arg("PX")
            .arg(ttl_ms)
            .query_async(&mut conn)
            .await?;
        Ok(result.is_some())
    }

    pub async fn renew_lock(
        &self,
        holder: &str,
        ttl_ms: u64,
    ) -> Result<bool, RedisError> {
        let mut conn = self.conn.clone();
        let script = redis::Script::new(
            r#"if redis.call("get", KEYS[1]) == ARGV[1] then
                   return redis.call("pexpire", KEYS[1], ARGV[2])
               else
                   return 0
               end"#,
        );
        let result: i64 = script
            .key(ENGINE_LOCK_KEY)
            .arg(holder)
            .arg(ttl_ms)
            .invoke_async(&mut conn)
            .await?;
        Ok(result == 1)
    }

    /// Release the lock, but ONLY if we still own it.
    ///
    /// Lua script prevents one holder from deleting another holder's lock
    /// (e.g. if our lock expired and someone else acquired it).
    pub async fn release_lock(&self, holder: &str) -> Result<bool, RedisError> {
        let mut conn = self.conn.clone();
        let script = redis::Script::new(
            r#"if redis.call("get", KEYS[1]) == ARGV[1] then
                   return redis.call("del", KEYS[1])
               else
                   return 0
               end"#,
        );
        let result: i64 = script
            .key(ENGINE_LOCK_KEY)
            .arg(holder)
            .invoke_async(&mut conn)
            .await?;
        Ok(result == 1)
    }

    pub async fn generate_order_id(&self) -> Result<u64, RedisError> {
        let mut conn = self.conn.clone();
        let id: u64 = conn.incr(ORDER_ID_SEQ, 1u64).await?;
        Ok(id)
    }

    pub async fn push_order(&self, order: &Order) -> Result<(), RedisError> {
        let mut conn = self.conn.clone();
        let payload =
            serde_json::to_string(order).expect("Order serialization cannot fail");
        conn.lpush::<_, _, ()>(ORDERS_QUEUE, &payload).await?;
        Ok(())
    }

    pub async fn pop_order(
        &self,
        timeout_secs: f64,
    ) -> Result<Option<Order>, RedisError> {
        let mut conn = self.conn.clone();
        let result: Option<(String, String)> = redis::cmd("BRPOP")
            .arg(ORDERS_QUEUE)
            .arg(timeout_secs)
            .query_async(&mut conn)
            .await?;

        match result {
            Some((_key, payload)) => {
                let order: Order = serde_json::from_str(&payload)
                    .expect("Order in Redis queue must be valid JSON");
                Ok(Some(order))
            }
            None => Ok(None),
        }
    }

    pub async fn publish_fill(&self, fill: &Fill) -> Result<(), RedisError> {
        let mut conn = self.conn.clone();
        let payload =
            serde_json::to_string(fill).expect("Fill serialization cannot fail");
        conn.publish::<_, _, ()>(FILLS_CHANNEL, &payload).await?;
        Ok(())
    }

    pub async fn subscribe_fills(
        &self,
        buffer: usize,
    ) -> Result<mpsc::Receiver<Fill>, RedisError> {
        let client = redis::Client::open(self.url.as_str())?;
        let mut pubsub = client.get_async_pubsub().await?;
        pubsub.subscribe(FILLS_CHANNEL).await?;

        let (tx, rx) = mpsc::channel(buffer);

        tokio::spawn(async move {
            tracing::info!("redis fill subscriber started");

            let mut stream = pubsub.on_message();

            while let Some(msg) = stream.next().await {
                let payload: String = match msg.get_payload() {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!("fill message decode error: {e}");
                        continue;
                    }
                };

                let fill: Fill = match serde_json::from_str(&payload) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::warn!("fill deserialization error: {e}");
                        continue;
                    }
                };

                if tx.send(fill).await.is_err() {
                    break;
                }
            }

            tracing::warn!("redis fill subscriber stopped");
        });

        Ok(rx)
    }

    pub async fn store_snapshot(
        &self,
        snapshot: &OrderBookSnapshot,
    ) -> Result<(), RedisError> {
        let mut conn = self.conn.clone();
        let payload = serde_json::to_string(snapshot)
            .expect("OrderBookSnapshot serialization cannot fail");
        conn.set::<_, _, ()>(
            format!("orderbook:{}", snapshot.symbol),
            &payload,
        )
        .await?;
        Ok(())
    }

    pub async fn get_snapshot(
        &self,
        symbol: &str,
    ) -> Result<Option<OrderBookSnapshot>, RedisError> {
        let mut conn = self.conn.clone();
        let payload: Option<String> =
            conn.get(format!("orderbook:{}", symbol)).await?;
        Ok(payload.map(|p| {
            serde_json::from_str(&p)
                .expect("OrderBookSnapshot in Redis must be valid JSON")
        }))
    }
}
