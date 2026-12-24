//! Dynamic, venue-agnostic per-instrument runtime engine with Fast/Slow tier caching (`MODULE C`).
//!
//! - Supports ANY canonical `InstrumentKey(VenueId, Symbol)` (e.g. `BybitLinear/TON-USDT`, `1000PEPE-USDT`).
//! - Separates **Slow Tier** (`RegimeEngine` GARCH/FFT/Hurst/HMM, `TailRiskMetrics`, `StructureEngine`,
//!   `OnlineAdaptiveModel` — recomputed at most once per 5s or on closed minute candle) from
//!   **Fast Tier** (`L2OrderBook`, `OrderFlowEngine`, `DerivativesEngine`, `QuantAggregator`,
//!   `DecisionEngine`, `ConvexQpSizer`).

use serde::{Deserialize, Serialize};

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
    sanitize_finite, AnomalyAlert, Candle, DerivativesMetrics, ExecutionProfile,
    FactorContribution, InstrumentKey, InstrumentMeta, OrderBookMetrics, OrderFlowMetrics,
    RegimeMetrics, TailRiskMetrics, TradeAction, TradeDecision,
};

const SLOW_TIER_TTL_MS: u64 = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchlistStripItem {
    pub key: InstrumentKey,
    pub price: f64,
    pub price_precision: u8,
    pub change_24h_pct: f64,
    pub directional_pressure: f64,
    pub stress_index: f64,
    pub regime_label: String,
    pub decision_action: TradeAction,
    pub ev_net_bps: f64,
    pub last_tick_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentAnalytics {
    pub meta: InstrumentMeta,
    pub price: f64,
    pub change_24h_pct: f64,
    pub last_tick_ms: u64,
    pub candles: Vec<Candle>,
    pub orderbook: OrderBookMetrics,
    pub orderflow: OrderFlowMetrics,
    pub regime: RegimeMetrics,
    pub derivatives: DerivativesMetrics,
    pub tail_risk: TailRiskMetrics,
    pub directional_pressure: f64,
    pub stress_index: f64,
    pub regime_label: String,
    pub confidence_quality: f64,
    pub attributions: Vec<FactorContribution>,
    pub alerts: Vec<AnomalyAlert>,
    pub decision: TradeDecision,
    pub position_plan: PositionPlan,
    pub structure: StructureMetrics,
}

#[derive(Debug, Clone)]
pub struct InstrumentEngine {
    pub meta: InstrumentMeta,
    pub book: L2OrderBook,
    pub flow: OrderFlowEngine,
    pub regime: RegimeEngine,
    pub deriv: DerivativesEngine,
    pub structure: StructureEngine,
    pub online_model: OnlineAdaptiveModel,
    pub open_24h: f64,
    pub last_price: f64,
    pub last_tick_ms: u64,
    last_structure_open_time: u64,
    last_online_obs_ms: u64,
    // Slow-tier cache to avoid running 16-grid GARCH MLE + FFT at 4 Hz
    cached_slow_ms: u64,
    cached_candle_len: usize,
    cached_regime: Option<RegimeMetrics>,
    cached_tail: Option<TailRiskMetrics>,
}

impl InstrumentEngine {
    pub fn new(meta: InstrumentMeta) -> Self {
        let mut deriv = DerivativesEngine::new();
        deriv.set_funding_interval_hours(meta.capabilities.funding_interval_hours);
        Self {
            meta,
            book: L2OrderBook::new(),
            flow: OrderFlowEngine::new(10.0),
            regime: RegimeEngine::new(),
            deriv,
            structure: StructureEngine::new(),
            online_model: OnlineAdaptiveModel::new(),
            open_24h: 0.0,
            last_price: 0.0,
            last_tick_ms: 0,
            last_structure_open_time: 0,
            last_online_obs_ms: 0,
            cached_slow_ms: 0,
            cached_candle_len: 0,
            cached_regime: None,
            cached_tail: None,
        }
    }

    pub fn load_backfill(&mut self, candles: Vec<Candle>, open_24h: f64, now_ms: u64) {
        self.regime.reset();
        self.flow.reset();
        self.structure.reset();
        self.online_model.reset();
        self.last_structure_open_time = 0;
        self.last_online_obs_ms = 0;
        self.cached_slow_ms = 0;
        self.cached_regime = None;
        self.cached_tail = None;

        if !candles.is_empty() {
            let vol_sum: f64 = candles.iter().map(|c| c.volume.max(0.0)).sum();
            let avg_vol = (vol_sum / candles.len() as f64).max(1e-4);
            self.flow.calibrate_bucket_size(avg_vol);
            self.open_24h = if open_24h.is_finite() && open_24h > 0.0 {
                open_24h
            } else {
                candles[0].open
            };
            self.last_price = candles.last().map_or(self.last_price, |c| c.close);
            self.last_tick_ms = self.last_tick_ms.max(now_ms);
            for c in candles {
                self.regime.push_candle(c);
            }
            self.refresh_slow_tier(now_ms, ExecutionProfile::BybitPerp);
        }
    }

    fn refresh_slow_tier(&mut self, now_ms: u64, profile: ExecutionProfile) {
        let cur_len = self.regime.candles().len();
        let need_recompute = self.cached_regime.is_none()
            || cur_len != self.cached_candle_len
            || now_ms >= self.cached_slow_ms.saturating_add(SLOW_TIER_TTL_MS);

        if !need_recompute {
            return;
        }

        let regime_m = self.regime.metrics();
        let candles_vec: Vec<Candle> = self.regime.candles().iter().copied().collect();
        let tail_m = CrossRiskEngine::compute_tail_risk(&candles_vec);

        // Advance causal StructureEngine on newly closed 1-minute candles only
        if cur_len >= 2 {
            let newest_closed = candles_vec[cur_len - 2].open_time;
            if newest_closed > self.last_structure_open_time {
                let flow_m = self.flow.metrics_at(now_ms);
                let sigma_h =
                    DecisionEngine::horizon_sigma_bps(&regime_m, profile.horizon_mins());
                let confirm = Some(OrderFlowConfirmation {
                    absorption_score: flow_m.absorption_score,
                    cvd_divergence_score: flow_m.cvd_divergence_score,
                });
                for c in candles_vec.iter().take(cur_len - 1) {
                    if c.open_time > self.last_structure_open_time {
                        self.structure
                            .push_candle(*c, regime_m.garch_sigma_pct, sigma_h, confirm);
                        self.last_structure_open_time = c.open_time;
                    }
                }
            }
        }

        // Update OnlineAdaptiveModel at most once per minute using already-computed slow tier (zero double-compute!)
        if self.last_online_obs_ms == 0
            || now_ms >= self.last_online_obs_ms.saturating_add(60_000)
        {
            self.last_online_obs_ms = now_ms;
            let book_m = self.book.metrics_at(now_ms);
            let flow_m = self.flow.metrics_at(now_ms);
            let deriv_m = self.deriv.metrics(flow_m.cvd_1m);
            let (_, _, _, conf, attrs, _) = QuantAggregator::aggregate_dynamic(
                self.meta.key.symbol.as_str(),
                if self.meta.capabilities.has_l2_book {
                    Some(&book_m)
                } else {
                    None
                },
                &flow_m,
                &regime_m,
                if self.meta.capabilities.has_derivatives {
                    Some(&deriv_m)
                } else {
                    None
                },
                &tail_m,
                now_ms,
            );
            let sigma_h = DecisionEngine::horizon_sigma_bps(&regime_m, profile.horizon_mins());
            let fv = FeatureVector::from_attributions(&attrs, conf);
            self.online_model.observe(
                now_ms,
                sanitize_finite(self.last_price, book_m.mid_price),
                sigma_h,
                &fv,
                profile.horizon_mins(),
            );
        }

        self.cached_regime = Some(regime_m);
        self.cached_tail = Some(tail_m);
        self.cached_candle_len = cur_len;
        self.cached_slow_ms = now_ms;
    }

    pub fn snapshot(
        &mut self,
        now_ms: u64,
        profile: ExecutionProfile,
        account_equity_usd: f64,
    ) -> InstrumentAnalytics {
        self.refresh_slow_tier(now_ms, profile);

        let book_m = self.book.metrics_at(now_ms);
        let flow_m = self.flow.metrics_at(now_ms);
        let regime_m = self
            .cached_regime
            .clone()
            .unwrap_or_else(|| self.regime.metrics());
        let tail_m = self.cached_tail.clone().unwrap_or_else(|| {
            let cv: Vec<Candle> = self.regime.candles().iter().copied().collect();
            CrossRiskEngine::compute_tail_risk(&cv)
        });
        let deriv_m = self.deriv.metrics(flow_m.cvd_1m);
        let candles_vec: Vec<Candle> = self.regime.candles().iter().copied().collect();

        let book_opt = if self.meta.capabilities.has_l2_book && book_m.mid_price > 0.0 {
            Some(&book_m)
        } else {
            None
        };
        let deriv_opt = if self.meta.capabilities.has_derivatives && deriv_m.mark_price > 0.0 {
            Some(&deriv_m)
        } else {
            None
        };

        let (pressure, stress, label, conf, attrs, alerts) = QuantAggregator::aggregate_dynamic(
            self.meta.key.symbol.as_str(),
            book_opt,
            &flow_m,
            &regime_m,
            deriv_opt,
            &tail_m,
            now_ms,
        );

        let price = sanitize_finite(self.last_price, book_m.mid_price).max(0.0);
        let decision = DecisionEngine::evaluate_for_profile(
            profile,
            1_000.0,
            Some(&self.meta),
            candles_vec.len(),
            price,
            book_opt,
            Some(&flow_m),
            &regime_m,
            deriv_opt,
            &tail_m,
            &attrs,
            conf,
            None,
            &self.online_model,
        );

        // Single-asset Convex QP sizing for instant standalone display
        let sizer_cfg = SizerConfig::for_profile(profile, account_equity_usd);
        let (tp_bps, sl_bps) = if decision.entry_price > 0.0 {
            (
                ((decision.take_profit_price - decision.entry_price).abs() / decision.entry_price)
                    * 10_000.0,
                ((decision.stop_loss_price - decision.entry_price).abs() / decision.entry_price)
                    * 10_000.0,
            )
        } else {
            (0.0, 0.0)
        };
        let horizon_cvar = sanitize_finite(
            tail_m.cvar_99_pct * ((decision.horizon_mins.max(1) as f64) / 15.0).sqrt(),
            2.0,
        )
        .max(0.5);
        let dir = match decision.action {
            TradeAction::Long => 1_i8,
            TradeAction::Short => -1_i8,
            TradeAction::NoTrade => 0_i8,
        };
        let plan = ConvexQpSizer::solve(
            &sizer_cfg,
            &[AssetSizerInput {
                direction: dir,
                ev_gross_bps: decision.expected_gross_bps.max(0.0),
                one_way_cost_bps: (decision.cost.total_cost_bps * 0.5).max(0.0),
                p_win: decision.p_win,
                tp_bps,
                sl_bps,
                horizon_sigma_bps: decision.horizon_sigma_bps,
                cvar_99_horizon_pct: horizon_cvar,
                prev_weight: 0.0,
            }],
            &[vec![1.0]],
        )
        .into_iter()
        .next()
        .unwrap_or_default();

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

        InstrumentAnalytics {
            meta: self.meta.clone(),
            price,
            change_24h_pct,
            last_tick_ms: self.last_tick_ms,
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
            position_plan: plan,
            structure: structure_m,
        }
    }

    pub fn strip_item(&mut self, now_ms: u64, profile: ExecutionProfile) -> WatchlistStripItem {
        let snap = self.snapshot(now_ms, profile, 10_000.0);
        WatchlistStripItem {
            key: snap.meta.key,
            price: snap.price,
            price_precision: snap.meta.capabilities.price_precision,
            change_24h_pct: snap.change_24h_pct,
            directional_pressure: snap.directional_pressure,
            stress_index: snap.stress_index,
            regime_label: snap.regime_label,
            decision_action: snap.decision.action,
            ev_net_bps: snap.decision.ev_net_bps,
            last_tick_ms: snap.last_tick_ms,
        }
    }
}
