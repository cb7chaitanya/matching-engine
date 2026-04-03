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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_order(id: u64, side: Side, price: u64, qty: u64) -> Order {
        Order {
            id,
            symbol: "BTC/USD".to_string(),
            side,
            price,
            qty,
            remaining_qty: qty,
            timestamp: id,
        }
    }

    #[test]
    fn test_exact_fill() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 10));

        let mut buy = make_order(2, Side::Buy, 100, 10);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].maker_order_id, 1);
        assert_eq!(fills[0].taker_order_id, 2);
        assert_eq!(fills[0].price, 100);
        assert_eq!(fills[0].qty, 10);
        assert_eq!(buy.remaining_qty, 0);
        assert!(book.asks.is_empty());
    }

    #[test]
    fn test_partial_fill_taker_larger() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 5));

        let mut buy = make_order(2, Side::Buy, 100, 10);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, 5);
        assert_eq!(buy.remaining_qty, 5);
        assert!(book.asks.is_empty());
    }

    #[test]
    fn test_partial_fill_maker_larger() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 20));

        let mut buy = make_order(2, Side::Buy, 100, 5);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, 5);
        assert_eq!(buy.remaining_qty, 0);
        let remaining = book.asks.get(&100).unwrap().front().unwrap();
        assert_eq!(remaining.remaining_qty, 15);
    }

    #[test]
    fn test_price_priority() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 102, 5));
        book.add_order(make_order(2, Side::Sell, 100, 5));

        let mut buy = make_order(3, Side::Buy, 105, 8);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].price, 100);
        assert_eq!(fills[0].qty, 5);
        assert_eq!(fills[1].price, 102);
        assert_eq!(fills[1].qty, 3);
        assert_eq!(buy.remaining_qty, 0);
    }

    #[test]
    fn test_time_priority_fifo() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 5));
        book.add_order(make_order(2, Side::Sell, 100, 5));

        let mut buy = make_order(3, Side::Buy, 100, 7);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].maker_order_id, 1);
        assert_eq!(fills[0].qty, 5);
        assert_eq!(fills[1].maker_order_id, 2);
        assert_eq!(fills[1].qty, 2);
    }

    #[test]
    fn test_no_match_price_too_low() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 10));

        let mut buy = make_order(2, Side::Buy, 99, 10);
        let fills = book.match_order(&mut buy);

        assert!(fills.is_empty());
        assert_eq!(buy.remaining_qty, 10);
    }

    #[test]
    fn test_sell_matches_bids() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Buy, 100, 5));
        book.add_order(make_order(2, Side::Buy, 102, 5));

        // Sell at 99 — should match highest bid (102) first
        let mut sell = make_order(3, Side::Sell, 99, 8);
        let fills = book.match_order(&mut sell);

        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].price, 102); // highest bid first
        assert_eq!(fills[0].qty, 5);
        assert_eq!(fills[1].price, 100);
        assert_eq!(fills[1].qty, 3);
        assert_eq!(sell.remaining_qty, 0);
    }

    #[test]
    fn test_snapshot_ordering() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Buy, 98, 10));
        book.add_order(make_order(2, Side::Buy, 100, 5));
        book.add_order(make_order(3, Side::Sell, 102, 8));
        book.add_order(make_order(4, Side::Sell, 105, 3));

        let snap = book.snapshot();

        assert_eq!(snap.bids[0].price, 100);
        assert_eq!(snap.bids[1].price, 98);

        assert_eq!(snap.asks[0].price, 102);
        assert_eq!(snap.asks[1].price, 105);
    }

    #[test]
    fn test_multi_level_sweep() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 2));
        book.add_order(make_order(2, Side::Sell, 101, 3));
        book.add_order(make_order(3, Side::Sell, 102, 5));

        let mut buy = make_order(4, Side::Buy, 102, 10);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills.len(), 3);
        assert_eq!(fills.iter().map(|f| f.qty).sum::<u64>(), 10);
        assert_eq!(buy.remaining_qty, 0);
        assert!(book.asks.is_empty());
    }

    #[test]
    fn test_trades_at_maker_price() {
        let mut book = OrderBook::new("BTC/USD".to_string());

        book.add_order(make_order(1, Side::Sell, 100, 10));

        let mut buy = make_order(2, Side::Buy, 105, 5);
        let fills = book.match_order(&mut buy);

        assert_eq!(fills[0].price, 100);
    }
}
