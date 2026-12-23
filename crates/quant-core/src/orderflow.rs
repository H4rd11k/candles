use std::collections::VecDeque;

use crate::types::{sanitize_finite, OrderFlowMetrics, TradeTick, WhaleTrade};

const VPIN_BUCKETS: usize = 50;
const MAX_WHALE_PRINTS: usize = 20;
const SEC_RING_LEN: usize = 300; // 5-minute 1-second rolling ring buffer

#[derive(Debug, Clone, Copy, Default)]
struct SecBucket {
    sec_ts: u64,
    signed_qty: f64,
    abs_qty: f64,
    signed_notional: f64,
    abs_notional: f64,
    first_price: f64,
    last_price: f64,
    count: u32,
}

#[derive(Debug, Clone)]
pub struct OrderFlowEngine {
    cvd_total: f64,
    sec_buckets: [SecBucket; SEC_RING_LEN],
    cvd_history: VecDeque<f64>,
    whale_trades: VecDeque<WhaleTrade>,
    notional_ewma: f64,
    // VPIN state
    bucket_volume_target: f64,
    cur_bucket_buy: f64,
    cur_bucket_sell: f64,
    vpin_buckets: VecDeque<(f64, f64)>, // (buy_vol, sell_vol)
    vpin_history: VecDeque<f64>,
    // Hawkes bivariate state
    hawkes_r_buy: f64,
    hawkes_r_sell: f64,
    last_trade_ms: u64,
    // Price impact & Roll state
    last_trade_price: Option<f64>,
    price_deltas: VecDeque<f64>,
}

impl Default for OrderFlowEngine {
    fn default() -> Self {
        Self::new(10.0)
    }
}

impl OrderFlowEngine {
    pub fn new(initial_bucket_volume: f64) -> Self {
        let target = if initial_bucket_volume.is_finite() {
            initial_bucket_volume.max(0.05)
        } else {
            10.0
        };
        Self {
            cvd_total: 0.0,
            sec_buckets: [SecBucket::default(); SEC_RING_LEN],
            cvd_history: VecDeque::with_capacity(120),
            whale_trades: VecDeque::with_capacity(MAX_WHALE_PRINTS + 2),
            notional_ewma: 0.0,
            bucket_volume_target: target,
            cur_bucket_buy: 0.0,
            cur_bucket_sell: 0.0,
            vpin_buckets: VecDeque::with_capacity(VPIN_BUCKETS + 2),
            vpin_history: VecDeque::with_capacity(120),
            hawkes_r_buy: 0.0,
            hawkes_r_sell: 0.0,
            last_trade_ms: 0,
            last_trade_price: None,
            price_deltas: VecDeque::with_capacity(200),
        }
    }

    pub fn reset(&mut self) {
        self.cvd_total = 0.0;
        self.sec_buckets = [SecBucket::default(); SEC_RING_LEN];
        self.cvd_history.clear();
        self.whale_trades.clear();
        self.notional_ewma = 0.0;
        self.cur_bucket_buy = 0.0;
        self.cur_bucket_sell = 0.0;
        self.vpin_buckets.clear();
        self.vpin_history.clear();
        self.hawkes_r_buy = 0.0;
        self.hawkes_r_sell = 0.0;
        self.last_trade_ms = 0;
        self.last_trade_price = None;
        self.price_deltas.clear();
    }

    pub fn calibrate_bucket_size(&mut self, avg_1m_volume: f64) {
        if avg_1m_volume.is_finite() && avg_1m_volume > 0.0 {
            self.bucket_volume_target = (avg_1m_volume / 10.0).max(0.05);
        }
    }

    pub fn on_trade(&mut self, trade: TradeTick) {
        if !trade.price.is_finite()
            || !trade.qty.is_finite()
            || trade.qty <= 0.0
            || trade.price <= 0.0
        {
            return;
        }

        let notional_usd = trade.price * trade.qty;
        if !notional_usd.is_finite() {
            return;
        }

        let signed_qty = if trade.is_buyer_maker {
            -trade.qty
        } else {
            trade.qty
        };
        let signed_notional = if trade.is_buyer_maker {
            -notional_usd
        } else {
            notional_usd
        };
        self.cvd_total = sanitize_finite(self.cvd_total + signed_qty, self.cvd_total);

        if self.notional_ewma <= 0.0 {
            self.notional_ewma = notional_usd;
        } else {
            self.notional_ewma = 0.96 * self.notional_ewma + 0.04 * notional_usd;
        }

        // Record true institutional/whale prints (>= 3.5x EWMA and >= $2,500 floor after warm-up)
        let whale_threshold = (self.notional_ewma * 3.5).max(2_500.0);
        if notional_usd >= whale_threshold {
            self.whale_trades.push_front(WhaleTrade {
                price: sanitize_finite(trade.price, 0.0),
                qty: sanitize_finite(trade.qty, 0.0),
                notional_usd: sanitize_finite(notional_usd, 0.0),
                is_buy: !trade.is_buyer_maker,
                timestamp_ms: trade.timestamp_ms,
            });
            while self.whale_trades.len() > MAX_WHALE_PRINTS {
                self.whale_trades.pop_back();
            }
        }

        if let Some(prev_p) = self.last_trade_price {
            self.price_deltas.push_back(trade.price - prev_p);
            while self.price_deltas.len() > 200 {
                self.price_deltas.pop_front();
            }
        }
        self.last_trade_price = Some(trade.price);

        // Record trade into 1-second rolling ring buffer (300s = 5 minutes exact coverage)
        let sec = trade.timestamp_ms / 1000;
        let slot_idx = (sec % (SEC_RING_LEN as u64)) as usize;
        let slot = &mut self.sec_buckets[slot_idx];
        if slot.count > 0 && slot.sec_ts == sec {
            slot.signed_qty += signed_qty;
            slot.abs_qty += trade.qty;
            slot.signed_notional += signed_notional;
            slot.abs_notional += notional_usd;
            slot.last_price = trade.price;
            slot.count = slot.count.saturating_add(1);
        } else if slot.count == 0 || sec > slot.sec_ts {
            *slot = SecBucket {
                sec_ts: sec,
                signed_qty,
                abs_qty: trade.qty,
                signed_notional,
                abs_notional: notional_usd,
                first_price: trade.price,
                last_price: trade.price,
                count: 1,
            };
        }

        // Hawkes recursive decay (beta = 2.0 / sec)
        let dt_sec = if self.last_trade_ms > 0 && trade.timestamp_ms >= self.last_trade_ms {
            ((trade.timestamp_ms - self.last_trade_ms) as f64) / 1000.0
        } else {
            0.0
        };
        let decay = (-2.0 * dt_sec.min(30.0)).exp();
        self.hawkes_r_buy *= decay;
        self.hawkes_r_sell *= decay;
        if trade.is_buyer_maker {
            self.hawkes_r_sell += 1.0;
        } else {
            self.hawkes_r_buy += 1.0;
        }
        self.last_trade_ms = self.last_trade_ms.max(trade.timestamp_ms);

        // O(1) VPIN volume-clock bucket filling (<= VPIN_BUCKETS = 50 pushes even for gigantic trades)
        let target = self.bucket_volume_target;
        let cur_fill = self.cur_bucket_buy + self.cur_bucket_sell;
        let space = (target - cur_fill).max(0.0);
        let mut completed_bucket = false;

        if trade.qty < space - 1e-12 {
            if trade.is_buyer_maker {
                self.cur_bucket_sell += trade.qty;
            } else {
                self.cur_bucket_buy += trade.qty;
            }
        } else {
            completed_bucket = true;
            let after_cur = (trade.qty - space).max(0.0);
            let mut full_count = (after_cur / target).floor();
            let mut rem = after_cur % target;
            if !rem.is_finite() {
                rem = 0.0;
            }
            if rem >= target - 1e-12 {
                full_count += 1.0;
                rem = 0.0;
            }

            let full_bucket = if trade.is_buyer_maker {
                (0.0, target)
            } else {
                (target, 0.0)
            };

            if full_count >= VPIN_BUCKETS as f64 {
                // Fast-forward: >= 50 full buckets completely replace the window in O(1) (50 pushes)
                self.vpin_buckets.clear();
                for _ in 0..VPIN_BUCKETS {
                    self.vpin_buckets.push_back(full_bucket);
                }
            } else {
                // Complete the partially filled current bucket first
                if trade.is_buyer_maker {
                    self.cur_bucket_sell += space;
                } else {
                    self.cur_bucket_buy += space;
                }
                self.vpin_buckets
                    .push_back((self.cur_bucket_buy, self.cur_bucket_sell));
                while self.vpin_buckets.len() > VPIN_BUCKETS {
                    self.vpin_buckets.pop_front();
                }

                // Push at most VPIN_BUCKETS - 1 additional full buckets
                let pushes = (full_count as usize).min(VPIN_BUCKETS);
                for _ in 0..pushes {
                    self.vpin_buckets.push_back(full_bucket);
                    while self.vpin_buckets.len() > VPIN_BUCKETS {
                        self.vpin_buckets.pop_front();
                    }
                }
            }

            self.cur_bucket_buy = 0.0;
            self.cur_bucket_sell = 0.0;
            if rem > 1e-12 {
                if trade.is_buyer_maker {
                    self.cur_bucket_sell = rem;
                } else {
                    self.cur_bucket_buy = rem;
                }
            }
        }

        self.cvd_history.push_back(self.cvd_total);
        while self.cvd_history.len() > 120 {
            self.cvd_history.pop_front();
        }

        // Record VPIN history only when at least one volume bucket completes
        if completed_bucket {
            let v = self.compute_vpin();
            self.vpin_history.push_back(v);
            while self.vpin_history.len() > 120 {
                self.vpin_history.pop_front();
            }
        }
    }

    fn compute_vpin(&self) -> f64 {
        if self.vpin_buckets.is_empty() {
            return 0.0;
        }
        let mut imb_sum = 0.0;
        let mut vol_sum = 0.0;
        for &(b, s) in &self.vpin_buckets {
            imb_sum += (b - s).abs();
            vol_sum += b + s;
        }
        if vol_sum <= 1e-12 {
            0.0
        } else {
            (imb_sum / vol_sum).clamp(0.0, 1.0)
        }
    }

    pub fn metrics(&self) -> OrderFlowMetrics {
        self.metrics_at(self.last_trade_ms)
    }

    pub fn metrics_at(&self, now_ms: u64) -> OrderFlowMetrics {
        let eff_now_ms = now_ms.max(self.last_trade_ms);
        let mut cvd_1m = 0.0;
        let mut cvd_5m = 0.0;
        let mut abs_vol_1m = 0.0;
        let mut abs_notional_1m = 0.0;
        let mut first_1m_price: Option<f64> = None;
        let mut last_1m_price: Option<f64> = None;

        // 5-second micro-bars built from the 300-second rolling ring buffer (accurate under high trade volume)
        let mut micro_bars: Vec<(u64, f64, f64, f64)> = Vec::with_capacity(64); // (bucket_id, first_p, last_p, signed_notional_m)

        if self.last_trade_price.is_some() {
            let end_sec = eff_now_ms / 1000;
            let start_sec = end_sec.saturating_sub((SEC_RING_LEN - 1) as u64);
            for sec in start_sec..=end_sec {
                let b = &self.sec_buckets[(sec % (SEC_RING_LEN as u64)) as usize];
                if b.count == 0 || b.sec_ts != sec {
                    continue;
                }
                cvd_5m += b.signed_qty;
                if end_sec.saturating_sub(sec) < 60 {
                    cvd_1m += b.signed_qty;
                    abs_vol_1m += b.abs_qty;
                    abs_notional_1m += b.abs_notional;
                    if first_1m_price.is_none() {
                        first_1m_price = Some(b.first_price);
                    }
                    last_1m_price = Some(b.last_price);
                }

                let b_id = sec / 5;
                let signed_m = b.signed_notional / 1_000_000.0;
                if let Some(last) = micro_bars.last_mut() {
                    if last.0 == b_id {
                        last.2 = b.last_price;
                        last.3 += signed_m;
                        continue;
                    }
                }
                micro_bars.push((b_id, b.first_price, b.last_price, signed_m));
            }
        }

        let vpin = self.compute_vpin();
        let vpin_cdf_pct = if self.vpin_history.len() >= 5 {
            let below = self.vpin_history.iter().filter(|&&x| x < vpin - 1e-9).count() as f64;
            let equal = self
                .vpin_history
                .iter()
                .filter(|&&x| (x - vpin).abs() <= 1e-9)
                .count() as f64;
            ((below + 0.5 * equal) / self.vpin_history.len() as f64) * 100.0
        } else {
            50.0
        };

        let kyle_lambda_bps_per_m = if micro_bars.len() >= 5 {
            let mut sum_x = 0.0;
            let mut sum_y = 0.0;
            let mut sum_xx = 0.0;
            let mut sum_xy = 0.0;
            let mut n = 0.0;
            for bar in &micro_bars {
                let dp_bps = ((bar.2 - bar.1) / bar.1.max(1e-9)) * 10_000.0;
                let x = bar.3;
                sum_x += x;
                sum_y += dp_bps;
                sum_xx += x * x;
                sum_xy += x * dp_bps;
                n += 1.0;
            }
            let denom = n * sum_xx - sum_x * sum_x;
            if denom.abs() > 1e-12 {
                // Positive price impact slope only (negative noise slopes clamped to 0.0)
                ((n * sum_xy - sum_x * sum_y) / denom).clamp(0.0, 500.0)
            } else {
                0.0
            }
        } else {
            0.0
        };

        // Roll effective spread on non-zero tick price changes (filters same-price prints)
        let nz_deltas: Vec<f64> = self
            .price_deltas
            .iter()
            .copied()
            .filter(|d| d.abs() > 1e-12)
            .collect();
        let roll_spread_bps = if nz_deltas.len() >= 6 {
            let mean = nz_deltas.iter().sum::<f64>() / nz_deltas.len() as f64;
            let mut cov = 0.0;
            for w in nz_deltas.windows(2) {
                cov += (w[0] - mean) * (w[1] - mean);
            }
            cov /= (nz_deltas.len() - 1) as f64;
            let mid = self.last_trade_price.unwrap_or(1.0).max(1e-9);
            if cov < 0.0 {
                (2.0 * (-cov).sqrt() / mid) * 10_000.0
            } else {
                0.0
            }
        } else {
            0.0
        };

        // Strictly aligned 60-second window for CVD divergence & limit wall absorption
        let (p_dir_1m, net_price_move_bps) = match (first_1m_price, last_1m_price) {
            (Some(f), Some(l)) if f > 0.0 => (l - f, ((l - f) / f).abs() * 10_000.0),
            _ => (0.0, 0.0),
        };
        let cvd_divergence_score = if abs_vol_1m > 1e-9 && p_dir_1m * cvd_1m < 0.0 {
            (cvd_1m.abs() / abs_vol_1m).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let expected_move_bps =
            kyle_lambda_bps_per_m.max(1.5) * (abs_notional_1m / 1_000_000.0).max(0.02);
        let absorption_score = if expected_move_bps > 0.5 && abs_vol_1m > 0.0 {
            let flow_imbalance = (cvd_1m.abs() / abs_vol_1m).clamp(0.0, 1.0);
            let dampened = (1.0 - (net_price_move_bps / expected_move_bps).min(1.0)).clamp(0.0, 1.0);
            (dampened * flow_imbalance).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // Hawkes intensity with wall-clock idle decay: mu = 1.2, alpha = 0.85, beta = 2.0 / sec
        let idle_sec = if self.last_trade_ms > 0 && now_ms > self.last_trade_ms {
            ((now_ms - self.last_trade_ms) as f64) / 1000.0
        } else {
            0.0
        };
        let idle_decay = (-2.0 * idle_sec.min(30.0)).exp();
        let hawkes_buy = 1.2 + 0.85 * (self.hawkes_r_buy * idle_decay);
        let hawkes_sell = 1.2 + 0.85 * (self.hawkes_r_sell * idle_decay);
        let hawkes_imbalance = (hawkes_buy - hawkes_sell) / (hawkes_buy + hawkes_sell).max(1e-9);
        let cascade_burst_ratio = (hawkes_buy + hawkes_sell) / 2.4;

        OrderFlowMetrics {
            cvd_total: sanitize_finite(self.cvd_total, 0.0),
            cvd_1m: sanitize_finite(cvd_1m, 0.0),
            cvd_5m: sanitize_finite(cvd_5m, 0.0),
            cvd_divergence_score: sanitize_finite(cvd_divergence_score, 0.0),
            vpin: sanitize_finite(vpin, 0.0),
            vpin_cdf_pct: sanitize_finite(vpin_cdf_pct, 50.0),
            kyle_lambda_bps_per_m: sanitize_finite(kyle_lambda_bps_per_m, 0.0),
            roll_spread_bps: sanitize_finite(roll_spread_bps, 0.0),
            absorption_score: sanitize_finite(absorption_score, 0.0),
            hawkes_buy: sanitize_finite(hawkes_buy, 1.2),
            hawkes_sell: sanitize_finite(hawkes_sell, 1.2),
            hawkes_imbalance: sanitize_finite(hawkes_imbalance, 0.0),
            cascade_burst_ratio: sanitize_finite(cascade_burst_ratio, 1.0),
            cvd_history: self
                .cvd_history
                .iter()
                .copied()
                .map(|v| sanitize_finite(v, 0.0))
                .collect(),
            whale_trades: self.whale_trades.iter().cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vpin_balanced_vs_onesided_and_hawkes_and_whales() {
        let mut flow_bal = OrderFlowEngine::new(1.0);
        for i in 0..20 {
            flow_bal.on_trade(TradeTick {
                price: 100.0,
                qty: 0.5,
                is_buyer_maker: i % 2 == 1,
                timestamp_ms: 1000 + i * 100,
            });
        }
        assert!(flow_bal.metrics().vpin < 0.05);

        let mut flow_one = OrderFlowEngine::new(1.0);
        for i in 0..20 {
            flow_one.on_trade(TradeTick {
                price: 100.0,
                qty: if i == 19 { 25.0 } else { 1.0 },
                is_buyer_maker: false,
                timestamp_ms: 1000 + i * 20,
            });
        }
        let m = flow_one.metrics();
        assert!((m.vpin - 1.0).abs() < 1e-6);
        assert!(m.hawkes_buy > m.hawkes_sell);
        assert!(m.cascade_burst_ratio > 1.5);
        assert!(!m.whale_trades.is_empty());
        assert!((m.whale_trades[0].notional_usd - 2500.0).abs() < 1e-6);

        flow_one.reset();
        assert_eq!(flow_one.metrics().cvd_total, 0.0);
        assert!(flow_one.metrics().whale_trades.is_empty());
    }

    #[test]
    fn test_vpin_o1_huge_trade_stress_and_wall_clock_hawkes_decay() {
        let mut flow = OrderFlowEngine::new(0.05);
        let start = std::time::Instant::now();
        // 10^12 qty would previously run 2*10^13 loop iterations and hang the server
        flow.on_trade(TradeTick {
            price: 100.0,
            qty: 1e12,
            is_buyer_maker: false,
            timestamp_ms: 10_000,
        });
        assert!(
            start.elapsed() < std::time::Duration::from_millis(50),
            "Huge trade VPIN took too long: {:?}",
            start.elapsed()
        );
        let m_now = flow.metrics_at(10_000);
        assert!((m_now.vpin - 1.0).abs() < 1e-6);
        assert!(m_now.hawkes_buy > 1.8);

        // After 10s of silence, Hawkes must decay back to baseline 1.2
        let m_idle = flow.metrics_at(20_000);
        assert!((m_idle.hawkes_buy - 1.2).abs() < 1e-4);
        assert!((m_idle.cascade_burst_ratio - 1.0).abs() < 1e-4);
    }

    #[test]
    fn test_high_volume_ring_buffer_cvd_windows_and_vpin_history_only_on_close() {
        let mut flow = OrderFlowEngine::new(100.0);
        // 1000 tiny trades (< 1 bucket total) over 120 seconds:
        // vpin_history should remain empty (no bucket closed), while cvd_1m and cvd_5m stay exact
        for i in 0..1000u64 {
            flow.on_trade(TradeTick {
                price: 100.0 + (i as f64) * 0.001,
                qty: 0.05, // 1000 * 0.05 = 50 < 100 bucket target
                is_buyer_maker: false,
                timestamp_ms: 1_000_000 + i * 120, // spans 120 seconds
            });
        }
        assert!(flow.vpin_history.is_empty());
        let last_ts = 1_000_000 + 999 * 120;
        let m = flow.metrics_at(last_ts);
        // All 1000 trades fit inside 5m (120s < 300s) -> cvd_5m == 50.0 (not truncated at 600 trades!)
        assert!((m.cvd_5m - 50.0).abs() < 1e-6, "Expected cvd_5m=50, got {}", m.cvd_5m);
        // Roughly half fit inside 1m (60s of 120s) -> ~25.0
        assert!(m.cvd_1m > 22.0 && m.cvd_1m < 28.0, "Unexpected cvd_1m={}", m.cvd_1m);
    }
}
