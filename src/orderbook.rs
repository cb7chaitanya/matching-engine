use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::models::{Fill, Order, OrderBookLevel, OrderBookSnapshot, Side};

pub struct OrderBook {
    pub symbol: String,
    pub bids: BTreeMap<u64, VecDeque<Order>>,
    pub asks: BTreeMap<u64, VecDeque<Order>>,
}

impl OrderBook {
    pub fn new(symbol: String) -> Self {
        Self {
            symbol,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
        }
    }

    pub fn add_order(&mut self, order: Order) {
        let book = match order.side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
        };
        book.entry(order.price).or_default().push_back(order);
    }

    pub fn match_order(&mut self, order: &mut Order) -> Vec<Fill> {
        let fills = match order.side {
            Side::Buy => Self::match_buy(order, &self.symbol, &mut self.asks),
            Side::Sell => Self::match_sell(order, &self.symbol, &mut self.bids),
        };
        fills
    }

    fn match_buy(
        taker: &mut Order,
        symbol: &str,
        asks: &mut BTreeMap<u64, VecDeque<Order>>,
    ) -> Vec<Fill> {
        let mut fills = Vec::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        let matchable_prices: Vec<u64> = asks
            .range(..=taker.price)
            .map(|(&p, _)| p)
            .collect();

        for price in matchable_prices {
            if taker.remaining_qty == 0 {
                break;
            }

            let queue = match asks.get_mut(&price) {
                Some(q) => q,
                None => continue,
            };

            while taker.remaining_qty > 0 {
                let maker = match queue.front_mut() {
                    Some(m) => m,
                    None => break,
                };

                let fill_qty = taker.remaining_qty.min(maker.remaining_qty);

                taker.remaining_qty -= fill_qty;
                maker.remaining_qty -= fill_qty;

                fills.push(Fill {
                    maker_order_id: maker.id,
                    taker_order_id: taker.id,
                    symbol: symbol.to_string(),
                    price: maker.price, // trade at maker's (resting) price
                    qty: fill_qty,
                    timestamp: now,
                });

                // Maker fully filled — remove from queue
                if maker.remaining_qty == 0 {
                    queue.pop_front();
                }
            }

            // Remove empty price level
            if asks.get(&price).is_some_and(|q| q.is_empty()) {
                asks.remove(&price);
            }
        }

        fills
    }

    fn match_sell(
        taker: &mut Order,
        symbol: &str,
        bids: &mut BTreeMap<u64, VecDeque<Order>>,
    ) -> Vec<Fill> {
        let mut fills = Vec::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        let matchable_prices: Vec<u64> = bids
            .range(taker.price..)
            .rev()
            .map(|(&p, _)| p)
            .collect();

        for price in matchable_prices {
            if taker.remaining_qty == 0 {
                break;
            }

            let queue = match bids.get_mut(&price) {
                Some(q) => q,
                None => continue,
            };

            while taker.remaining_qty > 0 {
                let maker = match queue.front_mut() {
                    Some(m) => m,
                    None => break,
                };

                let fill_qty = taker.remaining_qty.min(maker.remaining_qty);

                taker.remaining_qty -= fill_qty;
                maker.remaining_qty -= fill_qty;

                fills.push(Fill {
                    maker_order_id: maker.id,
                    taker_order_id: taker.id,
                    symbol: symbol.to_string(),
                    price: maker.price, // trade at maker's (resting) price
                    qty: fill_qty,
                    timestamp: now,
                });

                if maker.remaining_qty == 0 {
                    queue.pop_front();
                }
            }

            if bids.get(&price).is_some_and(|q| q.is_empty()) {
                bids.remove(&price);
            }
        }

        fills
    }

    pub fn snapshot(&self) -> OrderBookSnapshot {
        let bids: Vec<OrderBookLevel> = self
            .bids
            .iter()
            .rev()
            .map(|(&price, orders)| OrderBookLevel {
                price,
                qty: orders.iter().map(|o| o.remaining_qty).sum(),
            })
            .collect();

        let asks: Vec<OrderBookLevel> = self
            .asks
            .iter()
            .map(|(&price, orders)| OrderBookLevel {
                price,
                qty: orders.iter().map(|o| o.remaining_qty).sum(),
            })
            .collect();

        OrderBookSnapshot {
            symbol: self.symbol.clone(),
            bids,
            asks,
        }
    }
}
