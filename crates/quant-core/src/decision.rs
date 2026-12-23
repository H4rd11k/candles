use std::collections::VecDeque;

use crate::types::{
    sanitize_finite, DecisionConfig, DerivativesMetrics, ExecutionCostBreakdown,
    FactorContribution, HmmState, OrderBookMetrics, OrderFlowMetrics, RegimeMetrics,
    TailRiskMetrics, TradeAction, TradeDecision,
};

pub const PRIOR_WEIGHTS: [f64; 4] = [0.42, 0.24, 0.20, 0.14];
const MAX_PENDING_WINDOWS: usize = 64;
const P_WIN_CEILING: f64 = 0.68;
const MIN_WARMUP_CANDLES: usize = 40;

#[derive(Debug, Clone, Copy)]
pub struct FeatureVector {
    /// Standardized factor z-scores in [-3, 3]: [orderflow, derivatives, regime, microstructure]
    pub factor_z: [f64; 4],
    /// Aggregate signal quality in [0, 100] (penalizes permutation entropy)
    pub confidence_quality: f64,
}

impl FeatureVector {
    pub fn from_attributions(attrs: &[FactorContribution], confidence_quality: f64) -> Self {
        let mut factor_z = [0.0_f64; 4];
        for (i, slot) in factor_z.iter_mut().enumerate() {
            if let Some(a) = attrs.get(i) {
                *slot = sanitize_finite(a.z_score, 0.0).clamp(-3.0, 3.0);
            }
        }
        Self {
            factor_z,
            confidence_quality: sanitize_finite(confidence_quality, 50.0).clamp(0.0, 100.0),
        }
    }
}

/// Pluggable probability model slot — allows swapping OnlineAdaptiveModel for ONNX/LightGBM in Stage 3.
pub trait ProbabilityModel: Send + Sync {
    fn model_name(&self) -> &'static str;
    /// Returns `(signed_score in [-1, 1], calibrated p_win in [0.50, 0.68])`.
    fn predict(&self, features: &FeatureVector) -> (f64, f64);
    fn effective_weights(&self) -> [f64; 4];
    fn resolved_samples(&self) -> u64;
    fn brier_score(&self) -> f64;
}

#[derive(Debug, Clone, Copy)]
struct PendingObservation {
    open_ms: u64,
    entry_price: f64,
    sigma_h_bps: f64,
    factor_z: [f64; 4],
    pred_p_up: f64,
}

/// Lightweight regularized online logistic calibrator with forgetting factor.
/// Adapts factor weights dynamically on resolved 15m windows while shrinking toward institutional priors.
#[derive(Debug, Clone)]
pub struct OnlineAdaptiveModel {
    weights: [f64; 4],
    bias: f64,
    samples_resolved: u64,
    brier_ewma: f64,
    last_recorded_ms: u64,
    pending: VecDeque<PendingObservation>,
}

impl Default for OnlineAdaptiveModel {
    fn default() -> Self {
        Self::new()
    }
}

impl OnlineAdaptiveModel {
    pub fn new() -> Self {
        Self {
            weights: PRIOR_WEIGHTS,
            bias: 0.0,
            samples_resolved: 0,
            brier_ewma: 0.25,
            last_recorded_ms: 0,
            pending: VecDeque::with_capacity(MAX_PENDING_WINDOWS),
        }
    }

    pub fn reset(&mut self) {
        self.weights = PRIOR_WEIGHTS;
        self.bias = 0.0;
        self.samples_resolved = 0;
        self.brier_ewma = 0.25;
        self.last_recorded_ms = 0;
        self.pending.clear();
    }

    #[inline]
    fn sigmoid(x: f64) -> f64 {
        let xc = x.clamp(-12.0, 12.0);
        1.0 / (1.0 + (-xc).exp())
    }

    /// Observe live price & features; resolves matured horizon windows and updates weights via L2-regularized SGD.
    pub fn observe(
        &mut self,
        timestamp_ms: u64,
        price: f64,
        sigma_h_bps: f64,
        features: &FeatureVector,
        horizon_mins: usize,
    ) {
        if !price.is_finite() || price <= 0.0 || !sigma_h_bps.is_finite() || sigma_h_bps <= 0.0 {
            return;
        }
        let horizon_ms = (horizon_mins.max(1) as u64).saturating_mul(60_000);

        // 1. Resolve matured windows in chronological order
        while let Some(front) = self.pending.front().copied() {
            if timestamp_ms < front.open_ms.saturating_add(horizon_ms) {
                break;
            }
            self.pending.pop_front();
            if front.entry_price <= 0.0 {
                continue;
            }
            let ret_bps = ((price - front.entry_price) / front.entry_price) * 10_000.0;
            if !ret_bps.is_finite() {
                continue;
            }
            // Triple-barrier deadband: ignore microscopic noise outcomes (< 0.30 * sigma_H)
            let barrier_bps = (0.30 * front.sigma_h_bps).max(4.0);
            if ret_bps.abs() < barrier_bps {
                continue;
            }

            let y = if ret_bps > 0.0 { 1.0 } else { 0.0 };
            let err = y - front.pred_p_up;
            let brier = err * err;
            self.samples_resolved = self.samples_resolved.saturating_add(1);
            if self.samples_resolved == 1 {
                self.brier_ewma = brier;
            } else {
                self.brier_ewma = 0.92 * self.brier_ewma + 0.08 * brier;
            }

            // Regularized online logistic step pulling gently toward institutional PRIOR_WEIGHTS
            let lr = 0.035;
            let l2 = 0.05;
            for i in 0..4 {
                let x_norm = front.factor_z[i] / 3.0;
                let grad = err * x_norm - l2 * (self.weights[i] - PRIOR_WEIGHTS[i]);
                self.weights[i] = sanitize_finite(self.weights[i] + lr * grad, PRIOR_WEIGHTS[i])
                    .clamp(0.02, 0.70);
            }
            // Renormalize weights to simplex sum = 1.0
            let sum: f64 = self.weights.iter().sum();
            if sum > 1e-6 && sum.is_finite() {
                for w in &mut self.weights {
                    *w /= sum;
                }
            } else {
                self.weights = PRIOR_WEIGHTS;
            }
            self.bias = sanitize_finite(self.bias + 0.015 * (err - 0.1 * self.bias), 0.0)
                .clamp(-0.35, 0.35);
        }

        // 2. Record at most one new pending window per minute to avoid correlated 4Hz duplicates
        if self.last_recorded_ms == 0 || timestamp_ms >= self.last_recorded_ms.saturating_add(60_000) {
            self.last_recorded_ms = timestamp_ms;
            let eff_w = self.effective_weights();
            let logit = self.bias
                + (0..4)
                    .map(|i| eff_w[i] * (features.factor_z[i] / 3.0))
                    .sum::<f64>()
                    * 1.4;
            let pred_p_up = Self::sigmoid(logit);
            if self.pending.len() >= MAX_PENDING_WINDOWS {
                self.pending.pop_front();
            }
            self.pending.push_back(PendingObservation {
                open_ms: timestamp_ms,
                entry_price: price,
                sigma_h_bps,
                factor_z: features.factor_z,
                pred_p_up,
            });
        }
    }
}

impl ProbabilityModel for OnlineAdaptiveModel {
    fn model_name(&self) -> &'static str {
        if self.samples_resolved >= 8 {
            "OnlineAdaptiveLogistic"
        } else {
            "PriorCalibratedLogistic"
        }
    }

    fn effective_weights(&self) -> [f64; 4] {
        // Smooth cold-start blend from institutional prior to learned online weights
        let blend = (self.samples_resolved as f64 / 20.0).min(0.65);
        let mut out = [0.0_f64; 4];
        let mut sum = 0.0;
        for i in 0..4 {
            out[i] = sanitize_finite(
                (1.0 - blend) * PRIOR_WEIGHTS[i] + blend * self.weights[i],
                PRIOR_WEIGHTS[i],
            )
            .max(0.01);
            sum += out[i];
        }
        for w in &mut out {
            *w /= sum;
        }
        out
    }

    fn predict(&self, features: &FeatureVector) -> (f64, f64) {
        let w = self.effective_weights();
        let mut signed = 0.0;
        for i in 0..4 {
            signed += w[i] * (features.factor_z[i] / 3.0);
        }
        let blend = (self.samples_resolved as f64 / 20.0).min(0.65);
        signed = sanitize_finite(signed + blend * self.bias * 0.25, 0.0).clamp(-1.0, 1.0);

        let q = (features.confidence_quality / 100.0).clamp(0.15, 0.98);
        let conviction = (signed.abs() * q).clamp(0.0, 1.0);
        let max_edge = P_WIN_CEILING - 0.50;
        let p_win = sanitize_finite(0.50 + max_edge * (2.0 * conviction).tanh(), 0.50)
            .clamp(0.50, P_WIN_CEILING);
        (signed, p_win)
    }

    fn resolved_samples(&self) -> u64 {
        self.samples_resolved
    }

    fn brier_score(&self) -> f64 {
        sanitize_finite(self.brier_ewma, 0.25)
    }
}

pub struct DecisionEngine;

impl DecisionEngine {
    pub fn horizon_sigma_bps(regime: &RegimeMetrics, horizon_mins: usize) -> f64 {
        let target_step = horizon_mins.max(1);
        if let Some(pt) = regime.garch_cone.iter().find(|p| p.step == target_step) {
            let bps = sanitize_finite(pt.sigma_pct * 100.0, 0.0);
            if bps > 0.0 {
                return bps;
            }
        }
        if let Some(last) = regime.garch_cone.last() {
            if last.step > 0 && last.sigma_pct.is_finite() && last.sigma_pct > 0.0 {
                let scaled = last.sigma_pct * ((target_step as f64) / (last.step as f64)).sqrt();
                return sanitize_finite(scaled * 100.0, 0.0).max(0.0);
            }
        }
        // Fallback: de-annualize garch_sigma_pct (525,600 mins/yr)
        let ann_pct = sanitize_finite(regime.garch_sigma_pct, 0.0).max(0.0);
        if ann_pct <= 0.0 {
            return 0.0;
        }
        let frac = (target_step as f64 / 525_600.0).sqrt();
        sanitize_finite(ann_pct * frac * 100.0, 0.0).max(0.0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        config: &DecisionConfig,
        candles_count: usize,
        book: &OrderBookMetrics,
        flow: &OrderFlowMetrics,
        regime: &RegimeMetrics,
        deriv: &DerivativesMetrics,
        tail: &TailRiskMetrics,
        attributions: &[FactorContribution],
        confidence_quality: f64,
        model: &dyn ProbabilityModel,
    ) -> TradeDecision {
        let horizon_mins = config.horizon_mins.max(1);
        let features = FeatureVector::from_attributions(attributions, confidence_quality);
        let (signed_score, p_win) = model.predict(&features);
        let horizon_sigma_bps = Self::horizon_sigma_bps(regime, horizon_mins);

        let candidate_side = if signed_score > 0.04 {
            TradeAction::Long
        } else if signed_score < -0.04 {
            TradeAction::Short
        } else {
            TradeAction::NoTrade
        };

        let mid = sanitize_finite(book.mid_price, 0.0);
        let entry_price = match candidate_side {
            TradeAction::Long => {
                if book.best_ask.is_finite() && book.best_ask > 0.0 {
                    book.best_ask
                } else {
                    mid
                }
            }
            TradeAction::Short => {
                if book.best_bid.is_finite() && book.best_bid > 0.0 {
                    book.best_bid
                } else {
                    mid
                }
            }
            TradeAction::NoTrade => mid,
        };

        // Regime-adaptive stop-loss and take-profit geometry anchored to GARCH(1,1) horizon volatility
        let (tp_mult, sl_mult) = match regime.hmm_state {
            HmmState::DirectionalTrend => (1.60, 1.00),
            HmmState::LowVolRange => (1.15, 0.90),
            HmmState::HighVolPanic => (1.80, 1.35),
        };
        let tp_bps = sanitize_finite(horizon_sigma_bps * tp_mult, 0.0).max(0.0);
        let sl_bps = sanitize_finite(horizon_sigma_bps * sl_mult, 0.0).max(0.0);
        let reward_risk_ratio = if sl_bps > 1e-6 {
            sanitize_finite(tp_bps / sl_bps, 0.0)
        } else {
            0.0
        };

        let (stop_loss_price, take_profit_price) = if entry_price > 0.0 && tp_bps > 0.0 && sl_bps > 0.0 {
            match candidate_side {
                TradeAction::Long => (
                    sanitize_finite(entry_price * (1.0 - sl_bps / 10_000.0), entry_price),
                    sanitize_finite(entry_price * (1.0 + tp_bps / 10_000.0), entry_price),
                ),
                TradeAction::Short => (
                    sanitize_finite(entry_price * (1.0 + sl_bps / 10_000.0), entry_price),
                    sanitize_finite(entry_price * (1.0 - tp_bps / 10_000.0), entry_price),
                ),
                TradeAction::NoTrade => (entry_price, entry_price),
            }
        } else {
            (entry_price.max(0.0), entry_price.max(0.0))
        };

        // Full round-trip execution cost breakdown (taker fees + spread + Kyle's lambda market impact)
        let fee_bps = sanitize_finite(2.0 * config.taker_fee_bps.max(0.0), 20.0);
        let spread_bps = sanitize_finite(book.spread_bps, 5.0).clamp(0.5, 500.0);
        let kyle = sanitize_finite(flow.kyle_lambda_bps_per_m, 0.0).clamp(0.0, 5_000.0);
        let notional = sanitize_finite(config.order_notional_usd, 1_000.0).max(0.0);
        let impact_bps = sanitize_finite(2.0 * kyle * (notional / 1_000_000.0), 0.0).clamp(0.0, 250.0);
        let total_cost_bps = sanitize_finite(fee_bps + spread_bps + impact_bps, fee_bps);

        let expected_gross_bps = if candidate_side == TradeAction::NoTrade {
            0.0
        } else {
            sanitize_finite(p_win * tp_bps - (1.0 - p_win) * sl_bps, 0.0)
        };
        let ev_net_bps = sanitize_finite(expected_gross_bps - total_cost_bps, -total_cost_bps);

        // --- Hard Veto Gates (protect capital from fee bleed, noise, spoofing, panic counter-trend) ---
        let mut veto_reasons = Vec::new();

        if !entry_price.is_finite() || entry_price <= 0.0 || !horizon_sigma_bps.is_finite() || horizon_sigma_bps <= 0.0 {
            veto_reasons.push("Некорректная цена или нулевая волатильность горизонта".to_string());
        }
        if candles_count < MIN_WARMUP_CANDLES {
            veto_reasons.push(format!(
                "Недостаточно свечей для прогрева GARCH/HMM ({candles_count}/{MIN_WARMUP_CANDLES})"
            ));
        }
        if candidate_side == TradeAction::NoTrade {
            veto_reasons.push("Нейтральный баланс факторов — нет направленного перевеса".to_string());
        }
        if config.long_only && candidate_side == TradeAction::Short {
            veto_reasons.push("Профиль площадки только Long — шорт заблокирован".to_string());
        }
        if ev_net_bps < config.min_ev_bps {
            veto_reasons.push(format!(
                "EV_net ({ev_net_bps:+.1} bps) ниже порога +{:.1} bps после издержек ({total_cost_bps:.1} bps)",
                config.min_ev_bps
            ));
        }
        let perm_entropy = sanitize_finite(regime.permutation_entropy, 1.0);
        let conf_q = sanitize_finite(confidence_quality, 0.0);
        if conf_q < 42.0 || perm_entropy > 0.88 {
            veto_reasons.push(format!(
                "Высокий рыночный шум (энтропия {perm_entropy:.2}, качество сигнала {conf_q:.0}%)"
            ));
        }
        let spoof = sanitize_finite(book.spoofing_churn_score, 0.0);
        if spoof > 0.72 {
            veto_reasons.push(format!(
                "Высокий риск спуфинга у спреда ({:.0}% > 72%)",
                spoof * 100.0
            ));
        }
        let vpin = sanitize_finite(flow.vpin, 0.0);
        if regime.hmm_state == HmmState::HighVolPanic && vpin > 0.75 {
            let opposes_cascade = match candidate_side {
                TradeAction::Long => flow.cvd_1m < 0.0 || flow.hawkes_imbalance < -0.2,
                TradeAction::Short => flow.cvd_1m > 0.0 || flow.hawkes_imbalance > 0.2,
                TradeAction::NoTrade => false,
            };
            if opposes_cascade {
                veto_reasons.push(format!(
                    "Запрет контр-тренда в панике при токсичном потоке (VPIN {:.0}%)",
                    vpin * 100.0
                ));
            }
        }

        let action = if veto_reasons.is_empty() {
            candidate_side
        } else {
            TradeAction::NoTrade
        };

        // --- Concise XAI Rationale ---
        let mut rationale = Vec::with_capacity(4);
        rationale.push(format!(
            "Горизонт {horizon_mins}м: 1σ={horizon_sigma_bps:.1} bps, R:R={reward_risk_ratio:.2}, P(win)={:.1}%",
            p_win * 100.0
        ));
        if let Some(top) = attributions
            .iter()
            .max_by(|a, b| a.contribution.abs().total_cmp(&b.contribution.abs()))
        {
            rationale.push(format!(
                "Главный фактор: {} ({:+.1}, z={:+.2})",
                top.name, top.contribution, top.z_score
            ));
        }
        if tail.cvar_99_pct.is_finite() && tail.cvar_99_pct > 0.0 {
            rationale.push(format!(
                "Хвостовой риск CVaR 99%: {:.2}% · Базис: {:+.1} bps",
                tail.cvar_99_pct,
                sanitize_finite(deriv.basis_bps, 0.0)
            ));
        }

        TradeDecision {
            profile: config.profile,
            long_only: config.long_only,
            action,
            candidate_side,
            horizon_mins,
            entry_price: sanitize_finite(entry_price, 0.0),
            stop_loss_price: sanitize_finite(stop_loss_price, 0.0),
            take_profit_price: sanitize_finite(take_profit_price, 0.0),
            reward_risk_ratio,
            p_win,
            horizon_sigma_bps,
            expected_gross_bps,
            cost: ExecutionCostBreakdown {
                fee_bps,
                spread_bps,
                impact_bps,
                total_cost_bps,
            },
            ev_net_bps,
            model_name: model.model_name().to_string(),
            online_samples: model.resolved_samples(),
            online_brier: model.brier_score(),
            online_weights: model.effective_weights(),
            veto_reasons,
            rationale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GarchConePoint, PositioningQuadrant};

    fn fixture_metrics(sigma_15m_pct: f64, spoof: f64, entropy: f64, hmm: HmmState, vpin: f64) -> (
        OrderBookMetrics,
        OrderFlowMetrics,
        RegimeMetrics,
        DerivativesMetrics,
        TailRiskMetrics,
    ) {
        let book = OrderBookMetrics {
            best_bid: 50_000.0,
            best_ask: 50_005.0,
            mid_price: 50_002.5,
            spread_bps: 1.0,
            microprice: 50_003.5,
            microprice_skew_bps: 0.4,
            obi_l5: 0.4,
            obi_l20: 0.5,
            obi_l50: 0.4,
            bid_slope: 1.0,
            ask_slope: 1.0,
            spoofing_churn_score: spoof,
            bids_curve: vec![],
            asks_curve: vec![],
        };
        let flow = OrderFlowMetrics {
            cvd_total: 100.0,
            cvd_1m: 15.0,
            cvd_5m: 50.0,
            cvd_divergence_score: 0.0,
            vpin,
            vpin_cdf_pct: 50.0,
            kyle_lambda_bps_per_m: 12.0,
            roll_spread_bps: 1.2,
            absorption_score: 0.3,
            hawkes_buy: 4.0,
            hawkes_sell: 1.0,
            hawkes_imbalance: 0.6,
            cascade_burst_ratio: 1.5,
            cvd_history: vec![],
            whale_trades: vec![],
        };
        let cone = (1..=20)
            .map(|step| GarchConePoint {
                step,
                upper_1s: 50_200.0,
                lower_1s: 49_800.0,
                upper_2s: 50_400.0,
                lower_2s: 49_600.0,
                sigma_pct: sigma_15m_pct * ((step as f64) / 15.0).sqrt(),
            })
            .collect();
        let regime = RegimeMetrics {
            yang_zhang_vol_pct: 55.0,
            garman_klass_vol_pct: 52.0,
            garch_sigma_pct: 58.0,
            garch_alpha: 0.08,
            garch_beta: 0.88,
            garch_cone: cone,
            hurst_rs: 0.64,
            variance_ratio_5: 1.25,
            hmm_state: hmm,
            hmm_probs: [0.1, 0.8, 0.1],
            spectral_entropy: 0.45,
            dominant_cycle_bars: 18.0,
            permutation_entropy: entropy,
            fft_bins: vec![],
            vwap: 49_950.0,
            vwap_upper_1s: 50_100.0,
            vwap_lower_1s: 49_800.0,
            vwap_z_score: 0.8,
            vwap_series: vec![],
        };
        let deriv = DerivativesMetrics {
            mark_price: 50_005.0,
            index_price: 50_000.0,
            basis_bps: 1.0,
            annualized_funding_pct: 10.0,
            annualized_basis_pct: 10.0,
            funding_rate_pct: 0.01,
            funding_z_score: 0.2,
            open_interest: 100_000.0,
            oi_change_pct: 1.5,
            quadrant: PositioningQuadrant::LongBuildUp,
            liq_clusters: vec![],
        };
        let tail = TailRiskMetrics {
            skewness: 0.0,
            excess_kurtosis: 1.0,
            var_95_pct: 1.2,
            var_99_pct: 2.1,
            cvar_99_pct: 2.8,
            max_safe_exposure_pct: 45.0,
        };
        (book, flow, regime, deriv, tail)
    }

    fn strong_bull_attrs() -> Vec<FactorContribution> {
        vec![
            FactorContribution { name: "OrderFlow".into(), weight: 0.42, z_score: 2.6, contribution: 36.4 },
            FactorContribution { name: "Derivatives".into(), weight: 0.24, z_score: 1.8, contribution: 14.4 },
            FactorContribution { name: "Regime".into(), weight: 0.20, z_score: 1.6, contribution: 10.6 },
            FactorContribution { name: "Micro".into(), weight: 0.14, z_score: 1.0, contribution: 4.6 },
        ]
    }

    #[test]
    fn test_flat_low_vol_market_forced_to_no_trade_by_fees() {
        let (book, flow, regime, deriv, tail) =
            fixture_metrics(0.10, 0.20, 0.45, HmmState::LowVolRange, 0.30); // 10 bps sigma_15m
        let model = OnlineAdaptiveModel::new();
        let dec = DecisionEngine::evaluate(
            &DecisionConfig::default(),
            120,
            &book,
            &flow,
            &regime,
            &deriv,
            &tail,
            &strong_bull_attrs(),
            75.0,
            &model,
        );
        assert_eq!(dec.action, TradeAction::NoTrade);
        assert!(dec.ev_net_bps < 0.0, "Low-vol flat must have negative EV after 20 bps fees");
        assert!(!dec.veto_reasons.is_empty());
    }

    #[test]
    fn test_strong_trend_with_sufficient_vol_triggers_valid_long() {
        let (book, flow, regime, deriv, tail) =
            fixture_metrics(0.65, 0.25, 0.45, HmmState::DirectionalTrend, 0.40); // 65 bps sigma_15m
        let model = OnlineAdaptiveModel::new();
        let dec = DecisionEngine::evaluate(
            &DecisionConfig::default(),
            120,
            &book,
            &flow,
            &regime,
            &deriv,
            &tail,
            &strong_bull_attrs(),
            78.0,
            &model,
        );
        assert_eq!(dec.action, TradeAction::Long);
        assert!(dec.ev_net_bps >= 5.0);
        assert!(dec.p_win > 0.55 && dec.p_win <= P_WIN_CEILING);
        assert!(dec.stop_loss_price < dec.entry_price);
        assert!(dec.take_profit_price > dec.entry_price);
        assert!(dec.veto_reasons.is_empty());
    }

    #[test]
    fn test_high_spoofing_and_high_entropy_veto_trade() {
        let (book, flow, regime, deriv, tail) =
            fixture_metrics(0.80, 0.85, 0.92, HmmState::DirectionalTrend, 0.40);
        let model = OnlineAdaptiveModel::new();
        let dec = DecisionEngine::evaluate(
            &DecisionConfig::default(),
            120,
            &book,
            &flow,
            &regime,
            &deriv,
            &tail,
            &strong_bull_attrs(),
            38.0,
            &model,
        );
        assert_eq!(dec.action, TradeAction::NoTrade);
        assert!(dec.veto_reasons.len() >= 2);
    }

    #[test]
    fn test_online_adaptive_model_updates_weights_on_matured_windows() {
        let mut model = OnlineAdaptiveModel::new();
        let f_pos = FeatureVector {
            factor_z: [2.5, 0.0, 0.0, 0.0],
            confidence_quality: 80.0,
        };
        let t0 = 1_700_000_000_000u64;
        // Record 12 winning 15m observations where factor[0] accurately predicts upward moves
        for k in 0..30u64 {
            let ts = t0 + k * 60_000;
            let px = 50_000.0 + (k as f64) * 35.0; // steady +7 bps/min -> +105 bps per 15m
            model.observe(ts, px, 50.0, &f_pos, 15);
        }
        assert!(model.resolved_samples() >= 10);
        assert_eq!(model.model_name(), "OnlineAdaptiveLogistic");
        let w = model.effective_weights();
        let sum: f64 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9);
        assert!(w[0] > PRIOR_WEIGHTS[0], "Predictive factor 0 weight should grow");
    }

    #[test]
    fn test_telegram_wallet_profile_blocks_shorts_and_applies_high_fees() {
        let (book, flow, regime, deriv, tail) =
            fixture_metrics(0.80, 0.20, 0.45, HmmState::DirectionalTrend, 0.40);
        let bear_attrs = vec![
            FactorContribution { name: "OrderFlow".into(), weight: 0.42, z_score: -2.7, contribution: -37.8 },
            FactorContribution { name: "Derivatives".into(), weight: 0.24, z_score: -1.8, contribution: -14.4 },
            FactorContribution { name: "Regime".into(), weight: 0.20, z_score: -1.6, contribution: -10.6 },
            FactorContribution { name: "Micro".into(), weight: 0.14, z_score: -1.0, contribution: -4.6 },
        ];
        let model = OnlineAdaptiveModel::new();
        let cfg = crate::types::ExecutionProfile::TelegramWalletSpot.to_decision_config();
        let dec = DecisionEngine::evaluate(
            &cfg,
            120,
            &book,
            &flow,
            &regime,
            &deriv,
            &tail,
            &bear_attrs,
            80.0,
            &model,
        );
        assert_eq!(dec.candidate_side, TradeAction::Short);
        assert_eq!(dec.action, TradeAction::NoTrade);
        assert!((dec.cost.fee_bps - 160.0).abs() < 1e-6);
        assert!(dec.veto_reasons.iter().any(|r| r.contains("только Long")));
    }
}
