use std::collections::{BTreeMap, VecDeque};

use crate::types::{sanitize_finite, BookLevel, DepthCurvePoint, OrderBookMetrics};

const PRICE_SCALE: f64 = 100_000_000.0; // 1e-8 tick precision
const MAX_QUANTIZABLE_PRICE: f64 = 1e10; // prevents i64 overflow on quantize
const QTY_EPSILON: f64 = 1e-12;
const OBI_DECAY: f64 = 0.15;
const MAX_BOOK_LEVELS: usize = 200;
const CHURN_WINDOW_MS: u64 = 30_000;
const MAX_WINDOW_EVENTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStatus {
    Applied,
    StaleIgnored,
    GapDetected { expected: u64, got: u64 },
}

#[derive(Debug, Clone)]
pub struct L2OrderBook {
    bids: BTreeMap<i64, f64>,
    asks: BTreeMap<i64, f64>,
    last_update_id: u64,
    churn_events: VecDeque<(u64, f64)>, // (timestamp_ms, churned_qty)
    executed_volume_window: VecDeque<(u64, f64)>,
}

impl Default for L2OrderBook {
    fn default() -> Self {
        Self::new()
    }
}

impl L2OrderBook {
    pub fn new() -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            last_update_id: 0,
            churn_events: VecDeque::with_capacity(256),
            executed_volume_window: VecDeque::with_capacity(256),
        }
    }

    #[inline]
    fn quantize(price: f64) -> i64 {
        (price * PRICE_SCALE).round() as i64
    }

    #[inline]
    fn dequantize(tick: i64) -> f64 {
        (tick as f64) / PRICE_SCALE
    }

    pub fn last_update_id(&self) -> u64 {
        self.last_update_id
    }

    pub fn reset_churn(&mut self) {
        self.churn_events.clear();
        self.executed_volume_window.clear();
    }

    #[inline]
    fn valid_price(price: f64) -> bool {
        price.is_finite() && price > 0.0 && price <= MAX_QUANTIZABLE_PRICE
    }

    fn trim_depth(&mut self) {
        while self.bids.len() > MAX_BOOK_LEVELS {
            self.bids.pop_first();
        }
        while self.asks.len() > MAX_BOOK_LEVELS {
            self.asks.pop_last();
        }
    }

    fn prune_crossed(&mut self, max_updated_bid: Option<i64>, min_updated_ask: Option<i64>) {
        if let (Some(&best_b), Some(&best_a)) =
            (self.bids.keys().next_back(), self.asks.keys().next())
        {
            if best_b >= best_a {
                let bids_crossed = self.bids.range(best_a..).count();
                let asks_crossed = self.asks.range(..=best_b).count();
                match (max_updated_bid, min_updated_ask) {
                    (Some(ub), None) if ub >= best_a && asks_crossed < self.asks.len() => {
                        self.asks.retain(|&k, _| k > ub);
                    }
                    (None, Some(ua)) if best_b >= ua && bids_crossed < self.bids.len() => {
                        self.bids.retain(|&k, _| k < ua);
                    }
                    _ => {
                        if asks_crossed < bids_crossed && asks_crossed < self.asks.len() {
                            self.asks.retain(|&k, _| k > best_b);
                        } else if bids_crossed < self.bids.len() {
                            self.bids.retain(|&k, _| k < best_a);
                        } else if asks_crossed < self.asks.len() {
                            self.asks.retain(|&k, _| k > best_b);
                        } else {
                            self.bids.retain(|&k, _| k < best_a);
                        }
                    }
                }
            }
        }
    }

    fn prune_windows(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(CHURN_WINDOW_MS);
        while let Some(&(ts, _)) = self.churn_events.front() {
            if ts < cutoff || self.churn_events.len() > MAX_WINDOW_EVENTS {
                self.churn_events.pop_front();
            } else {
                break;
            }
        }
        while let Some(&(ts, _)) = self.executed_volume_window.front() {
            if ts < cutoff || self.executed_volume_window.len() > MAX_WINDOW_EVENTS {
                self.executed_volume_window.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn apply_snapshot(&mut self, last_update_id: u64, bids: &[BookLevel], asks: &[BookLevel]) {
        self.bids.clear();
        self.asks.clear();
        for b in bids {
            if Self::valid_price(b.price) && b.qty > QTY_EPSILON && b.qty.is_finite() {
                self.bids.insert(Self::quantize(b.price), b.qty);
            }
        }
        for a in asks {
            if Self::valid_price(a.price) && a.qty > QTY_EPSILON && a.qty.is_finite() {
                self.asks.insert(Self::quantize(a.price), a.qty);
            }
        }
        self.prune_crossed(None, None);
        self.trim_depth();
        self.last_update_id = last_update_id;
    }

    /// Venue-agnostic direct delta update (Bybit v5, OKX v5, etc.) where sequence validation
    /// is handled by the venue adapter. Applies level updates, adaptive spoofing churn, and pruning.
    pub fn apply_direct_delta(
        &mut self,
        seq: u64,
        bids: &[BookLevel],
        asks: &[BookLevel],
        timestamp_ms: u64,
    ) {
        let (mid_approx, spread_bps_approx) =
            match (self.bids.keys().next_back(), self.asks.keys().next()) {
                (Some(&b), Some(&a)) => {
                    let bf = Self::dequantize(b);
                    let af = Self::dequantize(a);
                    let m = 0.5 * (bf + af);
                    let sp = if m > 0.0 {
                        ((af - bf) / m) * 10_000.0
                    } else {
                        2.0
                    };
                    (m, sp)
                }
                _ => (0.0, 2.0),
            };
        let band_bps = (spread_bps_approx * 3.0).clamp(6.0, 40.0);
        let near_touch_band = (mid_approx * (band_bps / 10_000.0)).max(1e-6);

        let mut churned = 0.0_f64;
        let mut max_updated_bid: Option<i64> = None;
        for b in bids {
            if !Self::valid_price(b.price) || !b.qty.is_finite() || b.qty < 0.0 {
                continue;
            }
            let tick = Self::quantize(b.price);
            let prev = self.bids.get(&tick).copied().unwrap_or(0.0);
            let near = mid_approx <= 0.0 || (mid_approx - b.price).abs() <= near_touch_band;
            if b.qty <= QTY_EPSILON {
                self.bids.remove(&tick);
                if near {
                    churned += prev;
                }
            } else {
                if near && b.qty < prev {
                    churned += prev - b.qty;
                }
                self.bids.insert(tick, b.qty);
                max_updated_bid = Some(max_updated_bid.map_or(tick, |m| m.max(tick)));
            }
        }

        let mut min_updated_ask: Option<i64> = None;
        for a in asks {
            if !Self::valid_price(a.price) || !a.qty.is_finite() || a.qty < 0.0 {
                continue;
            }
            let tick = Self::quantize(a.price);
            let prev = self.asks.get(&tick).copied().unwrap_or(0.0);
            let near = mid_approx <= 0.0 || (a.price - mid_approx).abs() <= near_touch_band;
            if a.qty <= QTY_EPSILON {
                self.asks.remove(&tick);
                if near {
                    churned += prev;
                }
            } else {
                if near && a.qty < prev {
                    churned += prev - a.qty;
                }
                self.asks.insert(tick, a.qty);
                min_updated_ask = Some(min_updated_ask.map_or(tick, |m| m.min(tick)));
            }
        }

        if churned > 0.0 {
            self.churn_events.push_back((timestamp_ms, churned));
        }
        self.prune_windows(timestamp_ms);
        self.prune_crossed(max_updated_bid, min_updated_ask);
        self.trim_depth();
        if seq > self.last_update_id {
            self.last_update_id = seq;
        }
    }

    pub fn apply_diff(
        &mut self,
        first_id_u: u64,
        final_id_u: u64,
        bids: &[BookLevel],
        asks: &[BookLevel],
        timestamp_ms: u64,
    ) -> SyncStatus {
        if self.last_update_id == 0 {
            return SyncStatus::GapDetected {
                expected: 1,
                got: first_id_u,
            };
        }
        if final_id_u <= self.last_update_id {
            return SyncStatus::StaleIgnored;
        }
        let expected = self.last_update_id + 1;
        if first_id_u > expected {
            return SyncStatus::GapDetected {
                expected,
                got: first_id_u,
            };
        }

        let (mid_approx, spread_bps_approx) = match (self.bids.keys().next_back(), self.asks.keys().next()) {
            (Some(&b), Some(&a)) => {
                let bf = Self::dequantize(b);
                let af = Self::dequantize(a);
                let m = 0.5 * (bf + af);
                let sp = if m > 0.0 { ((af - bf) / m) * 10_000.0 } else { 2.0 };
                (m, sp)
            }
            _ => (0.0, 2.0),
        };
        // Adaptive near-touch spoofing band: scales with asset spread (6..40 bps) for altcoins
        let band_bps = (spread_bps_approx * 3.0).clamp(6.0, 40.0);
        let near_touch_band = (mid_approx * (band_bps / 10_000.0)).max(1e-6);

        let mut churned = 0.0_f64;
        let mut max_updated_bid: Option<i64> = None;
        for b in bids {
            if !Self::valid_price(b.price) || !b.qty.is_finite() || b.qty < 0.0 {
                continue;
            }
            let tick = Self::quantize(b.price);
            let prev = self.bids.get(&tick).copied().unwrap_or(0.0);
            let near = mid_approx <= 0.0 || (mid_approx - b.price).abs() <= near_touch_band;
            if b.qty <= QTY_EPSILON {
                self.bids.remove(&tick);
                if near {
                    churned += prev;
                }
            } else {
                if near && b.qty < prev {
                    churned += prev - b.qty;
                }
                self.bids.insert(tick, b.qty);
                max_updated_bid = Some(max_updated_bid.map_or(tick, |cur| cur.max(tick)));
            }
        }

        let mut min_updated_ask: Option<i64> = None;
        for a in asks {
            if !Self::valid_price(a.price) || !a.qty.is_finite() || a.qty < 0.0 {
                continue;
            }
            let tick = Self::quantize(a.price);
            let prev = self.asks.get(&tick).copied().unwrap_or(0.0);
            let near = mid_approx <= 0.0 || (a.price - mid_approx).abs() <= near_touch_band;
            if a.qty <= QTY_EPSILON {
                self.asks.remove(&tick);
                if near {
                    churned += prev;
                }
            } else {
                if near && a.qty < prev {
                    churned += prev - a.qty;
                }
                self.asks.insert(tick, a.qty);
                min_updated_ask = Some(min_updated_ask.map_or(tick, |cur| cur.min(tick)));
            }
        }

        // Safely prune stale crossed levels without wiping an entire healthy side
        self.prune_crossed(max_updated_bid, min_updated_ask);
        self.trim_depth();

        self.last_update_id = final_id_u;
        if churned > 0.0 {
            self.churn_events.push_back((timestamp_ms, churned));
        }
        self.prune_windows(timestamp_ms);
        SyncStatus::Applied
    }

    pub fn record_executed_trade(&mut self, timestamp_ms: u64, qty: f64) {
        if qty.is_finite() && qty > 0.0 {
            self.executed_volume_window.push_back((timestamp_ms, qty));
            self.prune_windows(timestamp_ms);
        }
    }

    fn compute_obi(&self, depth: usize) -> f64 {
        let mut w_bid = 0.0_f64;
        let mut w_ask = 0.0_f64;
        for (i, (_, qty)) in self.bids.iter().rev().take(depth).enumerate() {
            let w = (-OBI_DECAY * (i as f64)).exp();
            w_bid += w * qty;
        }
        for (i, (_, qty)) in self.asks.iter().take(depth).enumerate() {
            let w = (-OBI_DECAY * (i as f64)).exp();
            w_ask += w * qty;
        }
        let denom = w_bid + w_ask;
        if denom <= QTY_EPSILON {
            0.0
        } else {
            sanitize_finite((w_bid - w_ask) / denom, 0.0)
        }
    }

    pub fn metrics(&self) -> OrderBookMetrics {
        let ref_ms = self
            .churn_events
            .back()
            .map(|x| x.0)
            .unwrap_or(0)
            .max(self.executed_volume_window.back().map(|x| x.0).unwrap_or(0));
        self.metrics_at(ref_ms)
    }

    pub fn metrics_at(&self, now_ms: u64) -> OrderBookMetrics {
        let (best_bid, bid_qty) = self
            .bids
            .iter()
            .next_back()
            .map(|(t, q)| (Self::dequantize(*t), *q))
            .unwrap_or((0.0, 0.0));
        let (best_ask, ask_qty) = self
            .asks
            .iter()
            .next()
            .map(|(t, q)| (Self::dequantize(*t), *q))
            .unwrap_or((0.0, 0.0));

        let mid_price = if best_bid > 0.0 && best_ask > 0.0 {
            0.5 * (best_bid + best_ask)
        } else {
            best_bid.max(best_ask)
        };

        let spread_bps = if mid_price > 0.0 && best_ask >= best_bid {
            ((best_ask - best_bid) / mid_price) * 10_000.0
        } else {
            0.0
        };

        // Stoikov microprice: weighted by opposite top-of-book queue size
        let microprice = if bid_qty + ask_qty > QTY_EPSILON && best_bid > 0.0 && best_ask > 0.0 {
            (best_bid * ask_qty + best_ask * bid_qty) / (bid_qty + ask_qty)
        } else {
            mid_price
        };

        let microprice_skew_bps = if mid_price > 0.0 {
            ((microprice - mid_price) / mid_price) * 10_000.0
        } else {
            0.0
        };

        let obi_l5 = self.compute_obi(5);
        let obi_l20 = self.compute_obi(20);
        let obi_l50 = self.compute_obi(50);

        let mut bids_curve = Vec::with_capacity(25);
        let mut cum_b = 0.0;
        for (t, q) in self.bids.iter().rev().take(25) {
            cum_b += *q;
            bids_curve.push(DepthCurvePoint {
                price: Self::dequantize(*t),
                cum_qty: cum_b,
            });
        }

        let mut asks_curve = Vec::with_capacity(25);
        let mut cum_a = 0.0;
        for (t, q) in self.asks.iter().take(25) {
            cum_a += *q;
            asks_curve.push(DepthCurvePoint {
                price: Self::dequantize(*t),
                cum_qty: cum_a,
            });
        }

        let bid_slope = if bids_curve.len() >= 2 && mid_price > 0.0 {
            let last = &bids_curve[bids_curve.len() - 1];
            let dist_bps = (((mid_price - last.price) / mid_price).abs() * 10_000.0).max(0.1);
            last.cum_qty / dist_bps
        } else {
            0.0
        };

        let ask_slope = if asks_curve.len() >= 2 && mid_price > 0.0 {
            let last = &asks_curve[asks_curve.len() - 1];
            let dist_bps = (((last.price - mid_price) / mid_price).abs() * 10_000.0).max(0.1);
            last.cum_qty / dist_bps
        } else {
            0.0
        };

        let ref_ms = now_ms
            .max(self.churn_events.back().map(|x| x.0).unwrap_or(0))
            .max(self.executed_volume_window.back().map(|x| x.0).unwrap_or(0));
        let cutoff = ref_ms.saturating_sub(CHURN_WINDOW_MS);
        let churn_sum: f64 = self
            .churn_events
            .iter()
            .filter(|(ts, _)| *ts >= cutoff)
            .map(|(_, q)| *q)
            .sum();
        let exec_sum: f64 = self
            .executed_volume_window
            .iter()
            .filter(|(ts, _)| *ts >= cutoff)
            .map(|(_, q)| *q)
            .sum();
        let raw_churn_ratio = if exec_sum > QTY_EPSILON {
            churn_sum / exec_sum
        } else if churn_sum > 0.0 {
            10.0
        } else {
            0.0
        };
        // Institutional near-touch cancel-to-trade calibration (normal live Binance ~15-38%, spoof bursts >65%)
        let spoofing_churn_score = (raw_churn_ratio / (raw_churn_ratio + 450.0)).clamp(0.0, 1.0);

        OrderBookMetrics {
            best_bid: sanitize_finite(best_bid, 0.0),
            best_ask: sanitize_finite(best_ask, 0.0),
            mid_price: sanitize_finite(mid_price, 0.0),
            spread_bps: sanitize_finite(spread_bps, 0.0),
            microprice: sanitize_finite(microprice, 0.0),
            microprice_skew_bps: sanitize_finite(microprice_skew_bps, 0.0),
            obi_l5,
            obi_l20,
            obi_l50,
            bid_slope: sanitize_finite(bid_slope, 0.0),
            ask_slope: sanitize_finite(ask_slope, 0.0),
            spoofing_churn_score: sanitize_finite(spoofing_churn_score, 0.0),
            bids_curve,
            asks_curve,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orderbook_sequence_sync_and_microprice() {
        let mut book = L2OrderBook::new();
        book.apply_snapshot(
            100,
            &[
                BookLevel { price: 100.0, qty: 3.0 },
                BookLevel { price: 99.0, qty: 2.0 },
            ],
            &[
                BookLevel { price: 101.0, qty: 1.0 },
                BookLevel { price: 102.0, qty: 2.0 },
            ],
        );

        let m = book.metrics();
        assert!((m.best_bid - 100.0).abs() < 1e-6);
        assert!((m.best_ask - 101.0).abs() < 1e-6);
        // Microprice = (100*1 + 101*3)/(3+1) = 403/4 = 100.75
        assert!((m.microprice - 100.75).abs() < 1e-6);
        assert!(m.obi_l5 > 0.0);

        // Stale diff ignored
        assert_eq!(book.apply_diff(95, 100, &[], &[], 1000), SyncStatus::StaleIgnored);

        // Gap detected
        assert_eq!(
            book.apply_diff(105, 106, &[], &[], 1001),
            SyncStatus::GapDetected { expected: 101, got: 105 }
        );

        // Valid diff removes zero-qty level
        assert_eq!(
            book.apply_diff(
                101,
                102,
                &[BookLevel { price: 100.0, qty: 0.0 }],
                &[],
                1002
            ),
            SyncStatus::Applied
        );
        assert!((book.metrics().best_bid - 99.0).abs() < 1e-6);
    }

    #[test]
    fn test_orderbook_slope_accuracy_crossed_book_safety_and_level_cap() {
        let mut book = L2OrderBook::new();
        // Tight realistic BTC-like book: mid = 100_000, L25 spans ~10 bps
        let bids: Vec<BookLevel> = (1..=250)
            .map(|i| BookLevel {
                price: 100_000.0 - (i as f64) * 4.0,
                qty: 2.0,
            })
            .collect();
        let asks: Vec<BookLevel> = (1..=250)
            .map(|i| BookLevel {
                price: 100_000.0 + (i as f64) * 4.0,
                qty: 2.0,
            })
            .collect();
        book.apply_snapshot(10, &bids, &asks);

        // Depth capped at 200 levels per side
        assert_eq!(book.bids.len(), 200);
        assert_eq!(book.asks.len(), 200);

        let m = book.metrics();
        // 25 levels * 2.0 qty = 50.0 BTC over ~10 bps -> slope ~ 5.0 BTC/bps (previously buggy 50/1000 = 0.05!)
        assert!(
            (m.bid_slope - 5.0).abs() < 0.2,
            "Expected bid_slope ~5.0 BTC/bps, got {}",
            m.bid_slope
        );
        assert!(
            (m.ask_slope - 5.0).abs() < 0.2,
            "Expected ask_slope ~5.0 BTC/bps, got {}",
            m.ask_slope
        );

        // Adversarial crossed ask at 1.0 must NOT wipe all bids!
        assert_eq!(
            book.apply_diff(
                11,
                12,
                &[],
                &[BookLevel { price: 1.0, qty: 1.0 }],
                50_000,
            ),
            SyncStatus::Applied
        );
        let m_after = book.metrics();
        assert!(m_after.best_bid > 99_000.0, "Bids were wiped by bogus low ask!");
        assert!(m_after.best_ask > m_after.best_bid, "Book remained crossed!");

        // Rally bid crossing 1 stale ask level prunes the stale ask, keeping bids intact
        assert_eq!(
            book.apply_diff(
                13,
                14,
                &[BookLevel { price: 100_006.0, qty: 5.0 }],
                &[],
                51_000,
            ),
            SyncStatus::Applied
        );
        let m_rally = book.metrics();
        assert!((m_rally.best_bid - 100_006.0).abs() < 1e-6);
        assert!(m_rally.best_ask > m_rally.best_bid);

        // Common 30s time window pruning for churn & executed volume
        book.reset_churn();
        let id = book.last_update_id();
        let best_a = book.metrics().best_ask;
        let _ = book.apply_diff(
            id + 1,
            id + 2,
            &[],
            &[BookLevel { price: best_a, qty: 1000.0 }],
            100_000,
        );
        let _ = book.apply_diff(
            id + 3,
            id + 4,
            &[],
            &[BookLevel { price: best_a, qty: 1.0 }],
            101_000,
        );
        book.record_executed_trade(101_000, 1.0);
        assert!(book.metrics_at(102_000).spoofing_churn_score > 0.5);
        // After > 30s with no new churn, old churn ages out to 0.0
        assert_eq!(book.metrics_at(140_000).spoofing_churn_score, 0.0);
    }
}
