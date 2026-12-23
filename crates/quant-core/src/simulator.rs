use rand::Rng;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;

use crate::aggregator::QuantAggregator;
use crate::decision::{DecisionEngine, FeatureVector, OnlineAdaptiveModel};
use crate::derivatives::DerivativesEngine;
use crate::orderbook::L2OrderBook;
use crate::orderflow::OrderFlowEngine;
use crate::regime::RegimeEngine;
use crate::sizer::{AssetSizerInput, ConvexQpSizer, PositionPlan, SizerConfig};
use crate::statarb_risk::CrossRiskEngine;
use crate::structure::{OrderFlowConfirmation, StructureEngine, StructureMetrics};
use crate::types::{
    sanitize_finite, BookLevel, Candle, DecisionConfig, DerivativesTick, FeedMode,
    MarketStatePayload, SymbolAnalytics, SymbolId, TradeAction, TradeTick,
};

#[derive(Debug, Clone)]
pub struct SymbolEngine {
    pub symbol: SymbolId,
    pub book: L2OrderBook,
    pub flow: OrderFlowEngine,
    pub regime: RegimeEngine,
    pub deriv: DerivativesEngine,
    pub structure: StructureEngine,
    pub online_model: OnlineAdaptiveModel,
    pub decision_config: DecisionConfig,
    pub open_24h: f64,
    pub last_price: f64,
    last_online_obs_ms: u64,
    last_structure_open_time: u64,
}

impl SymbolEngine {
    pub fn new(symbol: SymbolId, base_price: f64, bucket_vol: f64) -> Self {
        Self {
            symbol,
            book: L2OrderBook::new(),
            flow: OrderFlowEngine::new(bucket_vol),
            regime: RegimeEngine::new(),
            deriv: DerivativesEngine::new(),
            structure: StructureEngine::new(),
            online_model: OnlineAdaptiveModel::new(),
            decision_config: DecisionConfig::default(),
            open_24h: base_price,
            last_price: base_price,
            last_online_obs_ms: 0,
            last_structure_open_time: 0,
        }
    }

    pub fn reset_online_model(&mut self) {
        self.online_model.reset();
        self.last_online_obs_ms = 0;
    }

    pub fn reset_structure(&mut self) {
        self.structure.reset();
        self.last_structure_open_time = 0;
    }

    /// Feeds ONLY newly closed 1-minute candles into StructureEngine (strict zero-repainting).
    pub fn sync_structure_closed_candles(&mut self, timestamp_ms: u64) {
        let len = self.regime.candles().len();
        if len < 2 {
            return;
        }
        let newest_closed_time = self.regime.candles()[len - 2].open_time;
        if newest_closed_time <= self.last_structure_open_time {
            return;
        }
        let regime_m = self.regime.metrics();
        let flow_m = self.flow.metrics_at(timestamp_ms);
        let sigma_h =
            DecisionEngine::horizon_sigma_bps(&regime_m, self.decision_config.horizon_mins);
        let garch_vol = regime_m.garch_sigma_pct;
        let confirm = Some(OrderFlowConfirmation {
            absorption_score: flow_m.absorption_score,
            cvd_divergence_score: flow_m.cvd_divergence_score,
        });

        let to_push: Vec<Candle> = self
            .regime
            .candles()
            .iter()
            .take(len - 1)
            .filter(|c| c.open_time > self.last_structure_open_time)
            .copied()
            .collect();
        for c in to_push {
            self.structure.push_candle(c, garch_vol, sigma_h, confirm);
            self.last_structure_open_time = c.open_time;
        }
    }

    /// Updates the regularized online ML calibrator at most once per minute (O(1) no-op otherwise).
    pub fn maybe_update_online_model(&mut self, timestamp_ms: u64) {
        if self.last_online_obs_ms > 0
            && timestamp_ms < self.last_online_obs_ms.saturating_add(60_000)
        {
            return;
        }
        self.last_online_obs_ms = timestamp_ms;
        let book_m = self.book.metrics_at(timestamp_ms);
        let flow_m = self.flow.metrics_at(timestamp_ms);
        let regime_m = self.regime.metrics();
        let deriv_m = self.deriv.metrics(flow_m.cvd_1m);
        let candles_vec: Vec<Candle> = self.regime.candles().iter().copied().collect();
        let tail_m = CrossRiskEngine::compute_tail_risk(&candles_vec);

        let (_, _, _, conf, attrs, _) = QuantAggregator::aggregate(
            self.symbol,
            &book_m,
            &flow_m,
            &regime_m,
            &deriv_m,
            &tail_m,
            timestamp_ms,
        );
        let sigma_h = DecisionEngine::horizon_sigma_bps(&regime_m, self.decision_config.horizon_mins);
        let features = FeatureVector::from_attributions(&attrs, conf);
        self.online_model.observe(
            timestamp_ms,
            sanitize_finite(self.last_price, book_m.mid_price),
            sigma_h,
            &features,
            self.decision_config.horizon_mins,
        );
    }

    pub fn snapshot_analytics(&self, timestamp_ms: u64) -> SymbolAnalytics {
        let book_m = self.book.metrics_at(timestamp_ms);
        let flow_m = self.flow.metrics_at(timestamp_ms);
        let regime_m = self.regime.metrics();
        let deriv_m = self.deriv.metrics(flow_m.cvd_1m);
        let candles_vec: Vec<Candle> = self.regime.candles().iter().copied().collect();
        let tail_m = CrossRiskEngine::compute_tail_risk(&candles_vec);

        let (pressure, stress, label, conf, attrs, alerts) = QuantAggregator::aggregate(
            self.symbol,
            &book_m,
            &flow_m,
            &regime_m,
            &deriv_m,
            &tail_m,
            timestamp_ms,
        );

        let decision = DecisionEngine::evaluate(
            &self.decision_config,
            candles_vec.len(),
            &book_m,
            &flow_m,
            &regime_m,
            &deriv_m,
            &tail_m,
            &attrs,
            conf,
            &self.online_model,
        );

        let price = sanitize_finite(self.last_price, 0.0);
        let change_24h_pct = if self.open_24h.is_finite() && self.open_24h > 0.0 && price > 0.0 {
            sanitize_finite(((price - self.open_24h) / self.open_24h) * 100.0, 0.0)
        } else {
            0.0
        };

        let structure_m = self
            .structure
            .last_metrics()
            .cloned()
            .unwrap_or_else(StructureMetrics::default);

        SymbolAnalytics {
            symbol: self.symbol,
            price,
            change_24h_pct,
            candles: candles_vec,
            orderbook: book_m,
            orderflow: flow_m,
            regime: regime_m,
            derivatives: deriv_m,
            tail_risk: tail_m,
            directional_pressure: pressure,
            stress_index: stress,
            regime_label: label,
            confidence_quality: conf,
            attributions: attrs,
            alerts,
            decision,
            position_plan: PositionPlan::default(),
            structure: structure_m,
        }
    }
}

pub struct MarketSimulator {
    rng: ChaCha8Rng,
    tick_count: u64,
}

impl Default for MarketSimulator {
    fn default() -> Self {
        Self::new(42)
    }
}

impl MarketSimulator {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: ChaCha8Rng::seed_from_u64(seed),
            tick_count: 0,
        }
    }

    pub fn warmup(&mut self, engines: &mut [SymbolEngine; 4], now_ms: u64) {
        let base_prices = [47250.0, 2650.0, 145.0, 580.0];
        let start_ms = now_ms.saturating_sub(150 * 60_000);
        for (idx, eng) in engines.iter_mut().enumerate() {
            let mut p = base_prices[idx];
            eng.open_24h = p * 0.992;
            for m in 0..150u64 {
                let r = self.rng.gen_range(-0.0018..0.0019);
                let next_p = p * (1.0 + r);
                let hi = p.max(next_p) * (1.0 + self.rng.gen_range(0.0002..0.0012));
                let lo = p.min(next_p) * (1.0 - self.rng.gen_range(0.0002..0.0012));
                let vol = self.rng.gen_range(5.0..45.0);
                eng.regime.push_candle(Candle {
                    open_time: start_ms + m * 60_000,
                    open: p,
                    high: hi,
                    low: lo,
                    close: next_p,
                    volume: vol,
                });
                p = next_p;
            }
            eng.last_price = p;
            self.refresh_book(eng, FeedMode::SimEquilibrium, now_ms);
            eng.deriv.on_tick(DerivativesTick {
                mark_price: p,
                index_price: p * 0.9998,
                funding_rate: 0.0001,
                open_interest: 100_000.0 / (idx as f64 + 1.0),
                timestamp_ms: now_ms,
            });
            eng.sync_structure_closed_candles(now_ms);
        }
    }

    pub fn step(&mut self, engines: &mut [SymbolEngine; 4], mode: FeedMode, now_ms: u64) {
        self.tick_count += 1;
        let common_shock: f64 = self.rng.gen_range(-0.0008..0.0008);

        for eng in engines.iter_mut() {
            let (drift, vol, buy_prob, oi_delta) = match mode {
                FeedMode::SimShortSqueeze => (0.0014, 0.0018, 0.82, -0.004),
                FeedMode::SimFlashCrash => (-0.0020, 0.0032, 0.16, -0.007),
                FeedMode::SimAbsorptionSpoof => (0.00005, 0.0004, 0.78, 0.002),
                _ => (0.00005, 0.0007, 0.51, 0.0005),
            };

            let idio: f64 = self.rng.gen_range(-vol..vol);
            let ret = drift + common_shock * 0.65 + idio;
            eng.last_price = (eng.last_price * (1.0 + ret)).max(0.01);

            let trades_n = match mode {
                FeedMode::SimFlashCrash | FeedMode::SimShortSqueeze => 4,
                _ => 2,
            };
            for k in 0..trades_n {
                let is_buy = self.rng.gen_bool(buy_prob);
                let qty = self.rng.gen_range(0.08..1.8);
                let t = TradeTick {
                    price: eng.last_price,
                    qty,
                    is_buyer_maker: !is_buy,
                    timestamp_ms: now_ms + k as u64 * 15,
                };
                eng.flow.on_trade(t);
                eng.book.record_executed_trade(now_ms, qty);
                eng.regime.update_live_tick(eng.last_price, qty, now_ms);
            }

            self.refresh_book(eng, mode, now_ms);

            let prev_oi = eng.deriv.metrics(0.0).open_interest.max(10_000.0);
            let funding = match mode {
                FeedMode::SimShortSqueeze => -0.00045,
                FeedMode::SimFlashCrash => 0.00055,
                _ => 0.0001 + self.rng.gen_range(-0.00005..0.00005),
            };
            eng.deriv.on_tick(DerivativesTick {
                mark_price: eng.last_price,
                index_price: eng.last_price * (1.0 - funding * 0.5),
                funding_rate: funding,
                open_interest: (prev_oi * (1.0 + oi_delta)).max(1_000.0),
                timestamp_ms: now_ms,
            });
        }
    }

    fn refresh_book(&mut self, eng: &mut SymbolEngine, mode: FeedMode, now_ms: u64) {
        let mid = eng.last_price;
        let mut bids = Vec::with_capacity(25);
        let mut asks = Vec::with_capacity(25);
        for i in 1..=25 {
            let step = mid * 0.00015 * (i as f64);
            let (b_mult, a_mult) = match mode {
                FeedMode::SimShortSqueeze => (2.2, 0.7),
                FeedMode::SimFlashCrash => (0.5, 2.8),
                FeedMode::SimAbsorptionSpoof => (1.0, if i == 2 { 14.0 } else { 1.1 }),
                _ => (1.0, 1.0),
            };
            bids.push(BookLevel {
                price: mid - step,
                qty: self.rng.gen_range(0.5..4.5) * b_mult,
            });
            asks.push(BookLevel {
                price: mid + step,
                qty: self.rng.gen_range(0.5..4.5) * a_mult,
            });
        }
        // Always apply updated book levels around current mid BEFORE spoof wall injection/cancellation
        let snap_id = eng.book.last_update_id().saturating_add(1).max(self.tick_count + 1);
        eng.book.apply_snapshot(snap_id, &bids, &asks);

        if mode == FeedMode::SimAbsorptionSpoof {
            let best_a = eng.book.metrics().best_ask;
            let wall_price = if best_a > 0.0 {
                best_a
            } else {
                mid + mid * 0.00015
            };
            let prev_id = eng.book.last_update_id();
            let _ = eng.book.apply_diff(
                prev_id + 1,
                prev_id + 2,
                &[],
                &[BookLevel {
                    price: wall_price,
                    qty: 1200.0,
                }],
                now_ms,
            );
            let _ = eng.book.apply_diff(
                prev_id + 3,
                prev_id + 4,
                &[],
                &[BookLevel {
                    price: wall_price,
                    qty: 1.5,
                }],
                now_ms + 40,
            );
        }
    }

    pub fn build_payload(engines: &[SymbolEngine; 4], mode: FeedMode, now_ms: u64) -> MarketStatePayload {
        let feed_status = if mode == FeedMode::Live { "live" } else { "sim" };
        Self::build_payload_with_status(engines, mode, now_ms, feed_status, 0)
    }

    pub fn build_payload_with_status(
        engines: &[SymbolEngine; 4],
        mode: FeedMode,
        now_ms: u64,
        feed_status: &str,
        last_live_tick_ms: u64,
    ) -> MarketStatePayload {
        let c0: Vec<Candle> = engines[0].regime.candles().iter().copied().collect();
        let c1: Vec<Candle> = engines[1].regime.candles().iter().copied().collect();
        let c2: Vec<Candle> = engines[2].regime.candles().iter().copied().collect();
        let c3: Vec<Candle> = engines[3].regime.candles().iter().copied().collect();
        let cross_asset = CrossRiskEngine::compute_cross_asset(&[&c0, &c1, &c2, &c3]);

        let mut symbols: Vec<SymbolAnalytics> = engines
            .iter()
            .map(|e| e.snapshot_analytics(now_ms))
            .collect();

        // Joint 4-asset Convex QP (2-Block ADMM) Position Sizing using live correlation matrix
        let active_profile = engines[0].decision_config.profile;
        let sizer_cfg = SizerConfig::for_profile(active_profile, 10_000.0);
        let sizer_inputs: Vec<AssetSizerInput> = symbols
            .iter()
            .map(|s| {
                let d = &s.decision;
                let direction = match d.action {
                    TradeAction::Long => 1_i8,
                    TradeAction::Short => -1_i8,
                    TradeAction::NoTrade => 0_i8,
                };
                let (tp_bps, sl_bps) = if d.entry_price > 0.0 {
                    (
                        ((d.take_profit_price - d.entry_price).abs() / d.entry_price) * 10_000.0,
                        ((d.stop_loss_price - d.entry_price).abs() / d.entry_price) * 10_000.0,
                    )
                } else {
                    (0.0, 0.0)
                };
                // Scale 1-bar tail CVaR99 conservatively to horizon H via sqrt(H)
                let horizon_cvar = sanitize_finite(
                    s.tail_risk.cvar_99_pct * ((d.horizon_mins.max(1) as f64) / 15.0).sqrt(),
                    2.0,
                )
                .max(0.5);
                AssetSizerInput {
                    direction,
                    ev_gross_bps: d.expected_gross_bps.max(0.0),
                    one_way_cost_bps: (d.cost.total_cost_bps * 0.5).max(0.0),
                    p_win: d.p_win,
                    tp_bps,
                    sl_bps,
                    horizon_sigma_bps: d.horizon_sigma_bps,
                    cvar_99_horizon_pct: horizon_cvar,
                    prev_weight: 0.0,
                }
            })
            .collect();

        let plans = ConvexQpSizer::solve(&sizer_cfg, &sizer_inputs, &cross_asset.correlation_matrix);
        for (sym, plan) in symbols.iter_mut().zip(plans.into_iter()) {
            sym.position_plan = plan;
        }

        MarketStatePayload {
            mode,
            updated_at_ms: now_ms,
            feed_status: feed_status.to_string(),
            last_live_tick_ms,
            symbols,
            cross_asset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_presets_produce_finite_json() {
        let mut engines = [
            SymbolEngine::new(SymbolId::BTCUSDT, 47250.0, 1.5),
            SymbolEngine::new(SymbolId::ETHUSDT, 2650.0, 10.0),
            SymbolEngine::new(SymbolId::SOLUSDT, 145.0, 50.0),
            SymbolEngine::new(SymbolId::BNBUSDT, 580.0, 15.0),
        ];
        let mut sim = MarketSimulator::new(7);
        let now = 1_797_774_800_000;
        sim.warmup(&mut engines, now);

        for mode in [
            FeedMode::SimEquilibrium,
            FeedMode::SimShortSqueeze,
            FeedMode::SimFlashCrash,
            FeedMode::SimAbsorptionSpoof,
        ] {
            for k in 0..10 {
                sim.step(&mut engines, mode, now + k * 250);
            }
            let payload = MarketSimulator::build_payload(&engines, mode, now + 3000);
            let json = serde_json::to_string(&payload).expect("serialize payload");
            assert!(!json.contains("NaN"));
            assert!(!json.contains("null"));
        }
    }

    #[test]
    fn test_adversarial_degenerate_inputs_never_panic_or_nan() {
        let mut engines = [
            SymbolEngine::new(SymbolId::BTCUSDT, 100.0, 1.0),
            SymbolEngine::new(SymbolId::ETHUSDT, 100.0, 1.0),
            SymbolEngine::new(SymbolId::SOLUSDT, 100.0, 1.0),
            SymbolEngine::new(SymbolId::BNBUSDT, 100.0, 1.0),
        ];

        for eng in &mut engines {
            // NaN / Inf / negative / zero garbage inputs
            eng.book.apply_snapshot(
                1,
                &[
                    BookLevel { price: f64::NAN, qty: 1.0 },
                    BookLevel { price: -10.0, qty: 2.0 },
                    BookLevel { price: 100.0, qty: f64::INFINITY },
                ],
                &[BookLevel { price: 0.0, qty: 0.0 }],
            );
            eng.flow.on_trade(TradeTick {
                price: f64::NAN,
                qty: f64::INFINITY,
                is_buyer_maker: false,
                timestamp_ms: 1000,
            });
            eng.flow.on_trade(TradeTick {
                price: -5.0,
                qty: -1.0,
                is_buyer_maker: true,
                timestamp_ms: 1001,
            });
            // 200 completely flat zero-variance candles with zero volume
            for i in 0..200u64 {
                eng.regime.push_candle(Candle {
                    open_time: i * 60_000,
                    open: 100.0,
                    high: 100.0,
                    low: 100.0,
                    close: 100.0,
                    volume: 0.0,
                });
            }
            eng.deriv.on_tick(DerivativesTick {
                mark_price: 100.0,
                index_price: 0.0,
                funding_rate: 0.0,
                open_interest: 0.0,
                timestamp_ms: 2000,
            });
        }

        let payload = MarketSimulator::build_payload(&engines, FeedMode::Live, 5000);
        let json = serde_json::to_string(&payload).expect("serialize degenerate payload");
        assert!(!json.contains("NaN"));
        assert!(!json.contains("Infinity"));
        assert!(!json.contains("null"));
    }

    #[test]
    fn test_sim_absorption_spoof_updates_book_and_accumulates_churn() {
        let mut engines = [
            SymbolEngine::new(SymbolId::BTCUSDT, 50_000.0, 1.5),
            SymbolEngine::new(SymbolId::ETHUSDT, 2_500.0, 10.0),
            SymbolEngine::new(SymbolId::SOLUSDT, 150.0, 50.0),
            SymbolEngine::new(SymbolId::BNBUSDT, 600.0, 15.0),
        ];
        let mut sim = MarketSimulator::new(99);
        let now = 1_797_774_800_000;
        sim.warmup(&mut engines, now);

        // Shift price substantially before running SimAbsorptionSpoof;
        // refresh_book must update bids/asks around the new mid AND record spoof churn!
        engines[0].last_price = 62_000.0;
        for k in 0..5u64 {
            sim.step(&mut engines, FeedMode::SimAbsorptionSpoof, now + k * 250);
        }
        let m = engines[0].book.metrics_at(now + 1250);
        assert!(
            (m.mid_price - engines[0].last_price).abs() / engines[0].last_price < 0.01,
            "SimAbsorptionSpoof failed to update book around new mid (mid={}, last={})",
            m.mid_price,
            engines[0].last_price
        );
        assert!(
            m.spoofing_churn_score > 0.3,
            "Expected elevated spoofing_churn_score in SimAbsorptionSpoof, got {}",
            m.spoofing_churn_score
        );
    }
}
