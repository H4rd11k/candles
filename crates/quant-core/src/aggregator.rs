use crate::types::{
    sanitize_finite, AnomalyAlert, DerivativesMetrics, FactorContribution, HmmState,
    OrderBookMetrics, OrderFlowMetrics, RegimeMetrics, SymbolId, TailRiskMetrics,
};

pub struct QuantAggregator;

impl QuantAggregator {
    /// Minimum absolute conviction required to emit a directional candidate (`Long`/`Short`).
    /// Signals below this threshold are treated as neutral (`0.0`) rather than forcing a noisy `+1.0`.
    pub const MIN_DIRECTIONAL_CONVICTION: f64 = 0.25;

    /// Unified regime-aware directional signal shared by live (`QuantAggregator`) and backtest
    /// (`quant-backtest::causal`) to guarantee Zero Train-Serve Skew:
    /// - `DirectionalTrend` (`hurst_rs >= 0.52`): momentum/breakout following (`regime_trend_z`, `bar_cvd_z`, `sweep`).
    /// - `LowVolRange`: mean-reversion fade toward VWAP / POC (`-vwap_z_score`, `-dist_to_poc_sigma`, `sweep`).
    /// - `HighVolPanic`: exhaustion sweep reversals only; non-sweep panic chop is dampened below conviction.
    pub fn regime_directional_signal(
        hmm_state: HmmState,
        hurst_rs: f64,
        vwap_z_score: f64,
        regime_trend_z: f64,
        bar_cvd_z: f64,
        dist_to_poc_sigma_signed: f64,
        sweep_signal_raw: f64,
    ) -> f64 {
        let hurst = sanitize_finite(hurst_rs, 0.5).clamp(0.0, 1.0);
        let vwap_z = sanitize_finite(vwap_z_score, 0.0).clamp(-3.0, 3.0);
        let trend_z = sanitize_finite(regime_trend_z, 0.0).clamp(-3.0, 3.0);
        let cvd_z = sanitize_finite(bar_cvd_z, 0.0).clamp(-3.0, 3.0);
        let poc_z = sanitize_finite(dist_to_poc_sigma_signed, 0.0).clamp(-3.0, 3.0);
        let sweep = sanitize_finite(sweep_signal_raw, 0.0).clamp(-2.0, 2.0);

        let raw = match hmm_state {
            HmmState::DirectionalTrend => {
                if hurst >= 0.52 {
                    // Confirmed trend persistence: follow momentum + order flow + breakout sweep
                    0.45 * trend_z + 0.35 * cvd_z + 0.20 * sweep
                } else {
                    // Unconfirmed trend / choppy transition: dampen chasing, lean on sweep/fade
                    0.20 * cvd_z - 0.25 * vwap_z + 0.30 * sweep
                }
            }
            HmmState::LowVolRange => {
                // Mean-reversion fade back to VWAP & POC, reinforced by liquidity sweeps
                -0.50 * vwap_z - 0.30 * poc_z + 0.40 * sweep
            }
            HmmState::HighVolPanic => {
                // Only trade strong exhaustion sweep reversals; suppress panic noise below conviction
                if sweep.abs() >= 0.45 {
                    0.75 * sweep - 0.25 * vwap_z
                } else {
                    (0.10 * sweep - 0.05 * vwap_z).clamp(-0.20, 0.20)
                }
            }
        };
        sanitize_finite(raw, 0.0).clamp(-3.0, 3.0)
    }

    pub fn aggregate(
        symbol: SymbolId,
        book: &OrderBookMetrics,
        flow: &OrderFlowMetrics,
        regime: &RegimeMetrics,
        deriv: &DerivativesMetrics,
        tail: &TailRiskMetrics,
        timestamp_ms: u64,
    ) -> (f64, f64, String, f64, Vec<FactorContribution>, Vec<AnomalyAlert>) {
        Self::aggregate_dynamic(
            symbol.as_str(),
            Some(book),
            flow,
            regime,
            Some(deriv),
            tail,
            timestamp_ms,
        )
    }

    /// Multi-venue / dynamic-symbol aggregator with automatic weight renormalization
    /// when derivatives or L2 book are unavailable (Spot-only or TON DEX tokens).
    pub fn aggregate_dynamic(
        symbol_label: &str,
        book: Option<&OrderBookMetrics>,
        flow: &OrderFlowMetrics,
        regime: &RegimeMetrics,
        deriv: Option<&DerivativesMetrics>,
        tail: &TailRiskMetrics,
        timestamp_ms: u64,
    ) -> (f64, f64, String, f64, Vec<FactorContribution>, Vec<AnomalyAlert>) {
        let obi_l20 = book.map_or(0.0, |b| b.obi_l20);
        let micro_skew = book.map_or(0.0, |b| b.microprice_skew_bps);
        let spoof = book.map_or(0.0, |b| b.spoofing_churn_score);

        // 1. Order Flow & Microstructure Z-score
        let flow_z = (obi_l20 * 2.2
            + flow.hawkes_imbalance * 1.4
            + (micro_skew / 3.0).clamp(-2.0, 2.0))
            .clamp(-3.0, 3.0);

        // 2. Derivatives Positioning Z-score (optional for Spot/DEX)
        let deriv_z = deriv
            .map(|d| {
                (-d.funding_z_score * 0.45 + (d.oi_change_pct / 2.0).clamp(-1.5, 1.5))
                    .clamp(-3.0, 3.0)
            })
            .unwrap_or(0.0);

        // 3. Regime & Hurst Momentum (signed by trend direction so downtrends are negative, not bullish)
        let trend_dir = if regime.vwap_z_score.is_finite() && regime.vwap_z_score.abs() > 0.05 {
            regime.vwap_z_score.signum()
        } else if flow.cvd_1m.is_finite() && flow.cvd_1m.abs() > 1e-9 {
            flow.cvd_1m.signum()
        } else if micro_skew.is_finite() && micro_skew.abs() > 1e-6 {
            micro_skew.signum()
        } else {
            0.0
        };
        let regime_bias = match regime.hmm_state {
            HmmState::DirectionalTrend => {
                if regime.hurst_rs >= 0.52 {
                    (regime.hurst_rs - 0.5) * 4.0 * trend_dir
                } else {
                    (-0.25 * sanitize_finite(regime.vwap_z_score, 0.0)).clamp(-1.0, 1.0)
                }
            }
            HmmState::LowVolRange => {
                let vwap_fade = -0.50 * sanitize_finite(regime.vwap_z_score, 0.0).clamp(-3.0, 3.0);
                let skew_fade = -(micro_skew / 4.0).clamp(-1.0, 1.0);
                vwap_fade + 0.35 * skew_fade
            }
            HmmState::HighVolPanic => {
                if flow.absorption_score >= 0.55 {
                    (flow.absorption_score * -sanitize_finite(regime.vwap_z_score, 0.0))
                        .clamp(-1.5, 1.5)
                } else {
                    (-flow.vpin * 0.35).clamp(-0.20, 0.20)
                }
            }
        }
        .clamp(-3.0, 3.0);

        // 4. Absorption / Spoofing dampening
        let micro_penalty = (-spoof * 1.2 + flow.absorption_score * 0.8).clamp(-2.0, 2.0);

        // Renormalize weights to 1.0 if derivatives pillar is absent
        let raw_w = [
            0.42,
            if deriv.is_some() { 0.24 } else { 0.0 },
            0.20,
            0.14,
        ];
        let w_sum: f64 = raw_w.iter().sum::<f64>().max(1e-6);

        let factors = vec![
            ("Поток ордеров (OBI + Hawkes)", raw_w[0] / w_sum, flow_z),
            ("Деривативы (Funding + OI)", raw_w[1] / w_sum, deriv_z),
            ("Режим (HMM + Hurst)", raw_w[2] / w_sum, regime_bias),
            ("Микроструктура (Absorption/Spoof)", raw_w[3] / w_sum, micro_penalty),
        ];

        let mut contributions = Vec::with_capacity(factors.len());
        let mut pressure = 0.0;
        for (name, weight, z) in factors {
            let c = (weight * z / 3.0) * 100.0;
            pressure += c;
            contributions.push(FactorContribution {
                name: name.to_string(),
                weight,
                z_score: sanitize_finite(z, 0.0),
                contribution: sanitize_finite(c, 0.0),
            });
        }
        pressure = pressure.clamp(-100.0, 100.0);

        let stress_index = ((flow.vpin * 38.0)
            + (regime.hmm_probs[2] * 32.0)
            + (spoof * 15.0)
            + ((tail.cvar_99_pct / 5.0).min(1.0) * 15.0))
            .clamp(0.0, 100.0);

        let regime_label = match regime.hmm_state {
            HmmState::LowVolRange => "Флэт / Возврат к среднему".to_string(),
            HmmState::DirectionalTrend => "Направленный тренд".to_string(),
            HmmState::HighVolPanic => "Высокая волатильность / Стресс".to_string(),
        };

        let confidence_quality = ((1.0 - 0.5 * regime.permutation_entropy) * 100.0).clamp(15.0, 98.0);

        let mut alerts = Vec::new();
        if flow.vpin > 0.65 {
            alerts.push(AnomalyAlert {
                id: format!("{symbol_label}-vpin"),
                severity: "critical".to_string(),
                title: "Токсичный поток (VPIN)".to_string(),
                detail: format!("VPIN достиг {:.2} ({:.0}-й перцентиль) — высокий риск импульса", flow.vpin, flow.vpin_cdf_pct),
                timestamp_ms,
            });
        }
        if spoof > 0.62 {
            alerts.push(AnomalyAlert {
                id: format!("{symbol_label}-spoof"),
                severity: "warn".to_string(),
                title: "Аномальные отмены / спуфинг в стакане".to_string(),
                detail: format!("Индекс отмен у спреда: {:.0}%", spoof * 100.0),
                timestamp_ms,
            });
        }
        if flow.absorption_score > 0.65 {
            alerts.push(AnomalyAlert {
                id: format!("{symbol_label}-absorb"),
                severity: "info".to_string(),
                title: "Поглощение лимитной стеной".to_string(),
                detail: format!("Сильный рыночный поток поглощается лимитками ({:.0}%)", flow.absorption_score * 100.0),
                timestamp_ms,
            });
        }

        (
            sanitize_finite(pressure, 0.0),
            sanitize_finite(stress_index, 0.0),
            regime_label,
            sanitize_finite(confidence_quality, 50.0),
            contributions,
            alerts,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PositioningQuadrant;

    #[test]
    fn test_directional_trend_regime_bias_respects_downtrend_sign() {
        let book = OrderBookMetrics {
            best_bid: 100.0,
            best_ask: 100.1,
            mid_price: 100.05,
            spread_bps: 10.0,
            microprice: 100.05,
            microprice_skew_bps: 0.0,
            obi_l5: 0.0,
            obi_l20: 0.0,
            obi_l50: 0.0,
            bid_slope: 1.0,
            ask_slope: 1.0,
            spoofing_churn_score: 0.0,
            bids_curve: vec![],
            asks_curve: vec![],
        };
        let flow = OrderFlowMetrics {
            cvd_total: 0.0,
            cvd_1m: 0.0,
            cvd_5m: 0.0,
            cvd_divergence_score: 0.0,
            vpin: 0.2,
            vpin_cdf_pct: 50.0,
            kyle_lambda_bps_per_m: 1.0,
            roll_spread_bps: 1.0,
            absorption_score: 0.0,
            hawkes_buy: 1.2,
            hawkes_sell: 1.2,
            hawkes_imbalance: 0.0,
            cascade_burst_ratio: 1.0,
            cvd_history: vec![],
            whale_trades: vec![],
        };
        let deriv = DerivativesMetrics {
            mark_price: 100.0,
            index_price: 100.0,
            basis_bps: 0.0,
            annualized_funding_pct: 0.0,
            annualized_basis_pct: 0.0,
            funding_rate_pct: 0.0,
            funding_z_score: 0.0,
            open_interest: 1000.0,
            oi_change_pct: 0.0,
            quadrant: PositioningQuadrant::NeutralRotation,
            liq_clusters: vec![],
        };
        let tail = TailRiskMetrics {
            skewness: 0.0,
            excess_kurtosis: 0.0,
            var_95_pct: 1.0,
            var_99_pct: 1.5,
            cvar_99_pct: 2.0,
            max_safe_exposure_pct: 50.0,
        };
        let mut regime = RegimeMetrics {
            yang_zhang_vol_pct: 20.0,
            garman_klass_vol_pct: 20.0,
            garch_sigma_pct: 20.0,
            garch_alpha: 0.08,
            garch_beta: 0.88,
            garch_cone: vec![],
            hurst_rs: 0.75,
            variance_ratio_5: 1.3,
            hmm_state: HmmState::DirectionalTrend,
            hmm_probs: [0.1, 0.8, 0.1],
            spectral_entropy: 0.5,
            dominant_cycle_bars: 16.0,
            permutation_entropy: 0.5,
            fft_bins: vec![],
            vwap: 100.0,
            vwap_upper_1s: 101.0,
            vwap_lower_1s: 99.0,
            vwap_z_score: 1.5,
            vwap_series: vec![],
        };

        let (p_up, _, _, _, attr_up, _) =
            QuantAggregator::aggregate(SymbolId::BTCUSDT, &book, &flow, &regime, &deriv, &tail, 1000);
        regime.vwap_z_score = -1.5;
        let (p_down, _, _, _, attr_down, _) =
            QuantAggregator::aggregate(SymbolId::BTCUSDT, &book, &flow, &regime, &deriv, &tail, 1000);

        assert!(p_up > 0.0 && attr_up[2].z_score > 0.0);
        assert!(p_down < 0.0 && attr_down[2].z_score < 0.0);
        assert!((attr_up[2].z_score + attr_down[2].z_score).abs() < 1e-9);
    }

    #[test]
    fn test_low_vol_range_fades_overextended_vwap_and_poc() {
        // Price stretched above VWAP (+1.8) and POC (+1.2) -> mean-reversion must signal Short (< 0)
        let sig_short = QuantAggregator::regime_directional_signal(
            HmmState::LowVolRange,
            0.45,
            1.8,
            1.5,
            1.2,
            1.2,
            0.0,
        );
        assert!(sig_short < -QuantAggregator::MIN_DIRECTIONAL_CONVICTION);

        // Price stretched below VWAP (-1.8) with bullish sweep (+1.0) -> mean-reversion Long (> 0)
        let sig_long = QuantAggregator::regime_directional_signal(
            HmmState::LowVolRange,
            0.45,
            -1.8,
            -1.5,
            -1.2,
            -1.0,
            1.0,
        );
        assert!(sig_long > QuantAggregator::MIN_DIRECTIONAL_CONVICTION);

        // HighVolPanic without exhaustion sweep must be dampened below conviction threshold
        let sig_panic_chop = QuantAggregator::regime_directional_signal(
            HmmState::HighVolPanic,
            0.60,
            2.0,
            2.0,
            2.0,
            1.0,
            0.0,
        );
        assert!(sig_panic_chop.abs() < QuantAggregator::MIN_DIRECTIONAL_CONVICTION);
    }
}
