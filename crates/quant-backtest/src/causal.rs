//! Strictly Causal Bar-by-Bar Feature & Triple-Barrier Dataset Extractor (`MODULE A`).
//!
//! Zero lookahead guarantee:
//! - At bar `t`, `RegimeEngine`, `StructureEngine`, `CrossRiskEngine`, and `OnlineAdaptiveModel`
//!   ONLY ever observe closed candles `0..=t`.
//! - Triple-Barrier labeling inspects `t+1..=t+horizon` with conservative tie-break:
//!   if BOTH TP and SL are touched inside the same future candle, SL wins.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use quant_core::{
    sanitize_finite, CrossRiskEngine, DecisionEngine, FeatureVector, HmmState, ModelFeatureRow,
    OnlineAdaptiveModel, OrderFlowConfirmation, ProbabilityModel, QuantAggregator, RegimeEngine,
    StructureEngine, FEATURE_NAMES, NUM_MODEL_FEATURES,
};

use crate::loader::{align_deriv_at, DerivHistoryPoint, HistoryBar};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierOutcome {
    TakeProfit,
    StopLoss,
    TimeExpiry,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct CausalSample {
    pub bar_index: usize,
    pub timestamp_ms: u64,
    pub symbol: String,
    pub close_price: f64,
    /// +1.0 for Long candidate, -1.0 for Short candidate
    pub side_sign: f64,
    pub features: ModelFeatureRow,
    pub tp_bps: f64,
    pub sl_bps: f64,
    pub horizon_sigma_bps: f64,
    pub perm_entropy: f64,
    pub confidence_quality: f64,
    pub hmm_state: HmmState,
    /// Baseline-1 (`OnlineAdaptiveModel`) causal `p_win` prediction at bar `t`
    pub baseline_p_win: f64,
    /// Raw gross return in bps from conservative Triple-Barrier simulation (before fees/spread)
    pub gross_pnl_bps: f64,
    pub outcome: BarrierOutcome,
    /// Binary meta-label `y` under reference perp cost (`11 bps`): 1.0 if `gross_pnl_bps > 11.0`
    pub label_y_perp: f64,
}

/// Extracts strictly causal 26-feature rows and conservative Triple-Barrier labels.
/// `deriv_history`: optional ascending historical Funding + OI series (aligned causally via `align_deriv_at`).
/// `step_bars`: sampling cadence (e.g. `1` = every minute, `3` = every 3 minutes to cut overlap).
pub fn extract_causal_dataset(
    symbol: &str,
    bars: &[HistoryBar],
    deriv_history: &[DerivHistoryPoint],
    horizon_mins: usize,
    step_bars: usize,
    reference_cost_bps: f64,
) -> Vec<CausalSample> {
    let step = step_bars.max(1);
    let warmup = 125usize;
    if bars.len() <= warmup + horizon_mins + 5 {
        return Vec::new();
    }

    let mut regime_eng = RegimeEngine::new();
    let mut structure_eng = StructureEngine::new();
    let mut online_model = OnlineAdaptiveModel::new();
    let mut cvd_window: VecDeque<f64> = VecDeque::with_capacity(64);
    let mut vol_window: VecDeque<f64> = VecDeque::with_capacity(64);
    // Causal derivatives rolling windows:
    // - `funding_window`: up to 90 distinct/8h funding settlements (~30 days)
    // - `oi_delta_window`: up to 72 5m OI relative changes (~6 hours)
    let mut funding_window: VecDeque<f64> = VecDeque::with_capacity(96);
    let mut oi_delta_window: VecDeque<f64> = VecDeque::with_capacity(80);
    let mut last_funding_seen: Option<f64> = None;
    let mut last_funding_push_bar: usize = 0;
    let mut last_oi_seen: Option<f64> = None;
    let mut candle_buf: Vec<quant_core::Candle> = Vec::with_capacity(260);
    let mut out = Vec::with_capacity((bars.len() - warmup) / step + 1);

    // Track last computed regime metrics for structure updates on intermediate bars
    let mut last_regime = regime_eng.metrics();

    for t in 0..(bars.len() - horizon_mins) {
        let bar = bars[t];
        let c = bar.candle;
        regime_eng.push_candle(c);

        // Strictly causal Funding + OI update using only observations with `ts <= c.open_time`
        if !deriv_history.is_empty() {
            if let Some((funding_rate, open_interest)) = align_deriv_at(deriv_history, c.open_time) {
                if funding_rate.is_finite() {
                    let changed = last_funding_seen
                        .map_or(true, |prev| (funding_rate - prev).abs() > 1e-12);
                    let periodic = t.saturating_sub(last_funding_push_bar) >= 480;
                    if changed || periodic {
                        if funding_window.len() >= 90 {
                            funding_window.pop_front();
                        }
                        funding_window.push_back(funding_rate);
                        last_funding_seen = Some(funding_rate);
                        last_funding_push_bar = t;
                    }
                }
                if open_interest.is_finite() && open_interest > 0.0 {
                    if let Some(prev_oi) = last_oi_seen {
                        if prev_oi > 0.0 && ((open_interest - prev_oi).abs() > 1e-9 || t % 5 == 0) {
                            let delta_pct = ((open_interest - prev_oi) / prev_oi) * 100.0;
                            if delta_pct.is_finite() {
                                if oi_delta_window.len() >= 72 {
                                    oi_delta_window.pop_front();
                                }
                                oi_delta_window.push_back(delta_pct);
                            }
                            last_oi_seen = Some(open_interest);
                        }
                    } else {
                        last_oi_seen = Some(open_interest);
                    }
                }
            }
        }

        // Causal per-bar signed order flow delta (buy_volume - sell_volume)
        let sell_vol = (c.volume - bar.buy_volume).max(0.0);
        let bar_delta = bar.buy_volume - sell_vol;
        if cvd_window.len() >= 60 {
            cvd_window.pop_front();
        }
        cvd_window.push_back(bar_delta);

        if vol_window.len() >= 60 {
            vol_window.pop_front();
        }
        vol_window.push_back(c.volume.max(0.0));

        // Update causal structure engine every bar using previously computed garch_sigma
        let prev_sigma_h = DecisionEngine::horizon_sigma_bps(&last_regime, horizon_mins);
        let bar_cvd_z = compute_rolling_z(&cvd_window);
        let confirm = Some(OrderFlowConfirmation {
            absorption_score: (bar_cvd_z.abs() * 0.4).min(1.0),
            cvd_divergence_score: bar_cvd_z.clamp(-2.5, 2.5),
        });
        structure_eng.push_candle(c, last_regime.garch_sigma_pct, prev_sigma_h, confirm);

        if t < warmup || (t - warmup) % step != 0 {
            continue;
        }

        // Compute full Regime + TailRisk strictly on candles `0..=t`
        last_regime = regime_eng.metrics();
        candle_buf.clear();
        candle_buf.extend(regime_eng.candles().iter().copied());
        let last_tail = CrossRiskEngine::compute_tail_risk(&candle_buf);
        let structure_feats = structure_eng
            .last_metrics()
            .map(|m| m.features)
            .unwrap_or_default();

        let horizon_sigma_bps = DecisionEngine::horizon_sigma_bps(&last_regime, horizon_mins);

        // Causal short-term returns and relative volume
        let ret_5m_bps = if t >= 5 && bars[t - 5].candle.close > 0.0 {
            ((c.close - bars[t - 5].candle.close) / bars[t - 5].candle.close) * 10_000.0
        } else {
            0.0
        };
        let ret_15m_bps = if t >= 15 && bars[t - 15].candle.close > 0.0 {
            ((c.close - bars[t - 15].candle.close) / bars[t - 15].candle.close) * 10_000.0
        } else {
            0.0
        };
        let vol_5m: f64 = vol_window.iter().rev().take(5).sum::<f64>() / 5.0;
        let vol_60m: f64 = (vol_window.iter().sum::<f64>() / vol_window.len().max(1) as f64).max(1e-9);
        let vol_ratio_5m_60m = sanitize_finite((vol_5m / vol_60m).clamp(0.0, 10.0), 1.0);

        // Causal directional regime z-score (same logic as QuantAggregator)
        let regime_trend_z = sanitize_finite(
            (last_regime.vwap_z_score * 0.5 + (ret_15m_bps / horizon_sigma_bps.max(8.0)) * 0.5)
                .clamp(-3.0, 3.0),
            0.0,
        );
        let deriv_funding_z = compute_rolling_z(&funding_window);
        let deriv_oi_delta_z = compute_rolling_z(&oi_delta_window);

        // Regime-aware directional signal shared with QuantAggregator (Zero Train-Serve Skew)
        let raw_dir_signal = QuantAggregator::regime_directional_signal(
            last_regime.hmm_state,
            last_regime.hurst_rs,
            last_regime.vwap_z_score,
            regime_trend_z,
            bar_cvd_z,
            structure_feats.dist_to_poc_sigma_signed,
            structure_feats.sweep_signal_raw,
        );
        // Do not force a Long/Short candidate when directional conviction is below threshold
        let side_sign = if raw_dir_signal.abs() < QuantAggregator::MIN_DIRECTIONAL_CONVICTION {
            0.0
        } else if raw_dir_signal > 0.0 {
            1.0
        } else {
            -1.0
        };

        let confidence_quality = sanitize_finite(
            ((1.0 - last_regime.permutation_entropy.clamp(0.0, 1.0)) * 100.0).clamp(15.0, 95.0),
            50.0,
        );

        let features = ModelFeatureRow::build(
            side_sign,
            bar_cvd_z,
            deriv_funding_z,
            deriv_oi_delta_z,
            regime_trend_z,
            &last_regime,
            horizon_sigma_bps,
            &last_tail,
            ret_5m_bps,
            ret_15m_bps,
            vol_ratio_5m_60m,
            &structure_feats,
        );

        // Baseline-1 (`OnlineAdaptiveModel`) causal prediction + recording
        let deriv_pillar_z =
            sanitize_finite((-deriv_funding_z * 0.45 + deriv_oi_delta_z * 0.55).clamp(-3.0, 3.0), 0.0);
        let fv = FeatureVector {
            factor_z: [
                bar_cvd_z.clamp(-3.0, 3.0),
                deriv_pillar_z,
                regime_trend_z.clamp(-3.0, 3.0),
                (structure_feats.sweep_signal_raw * 1.5).clamp(-3.0, 3.0),
            ],
            confidence_quality,
        };
        let baseline_pred = online_model.predict_tabular(&features);
        online_model.observe(c.open_time, c.close, horizon_sigma_bps, &fv, horizon_mins);

        // HMM-adaptive Triple-Barrier geometry (exact match with DecisionEngine::evaluate_v2)
        let (m_tp, m_sl) = match last_regime.hmm_state {
            HmmState::DirectionalTrend => (1.60, 1.00),
            HmmState::LowVolRange => (1.15, 0.90),
            HmmState::HighVolPanic => (1.80, 1.35),
        };
        let tp_bps = (m_tp * horizon_sigma_bps).clamp(12.0, 450.0);
        let sl_bps = (m_sl * horizon_sigma_bps).clamp(10.0, 320.0);

        // Conservative Triple-Barrier forward scan on `t+1 ..= t+horizon_mins` (skip neutral candidates)
        let (gross_pnl_bps, outcome) = if side_sign == 0.0 {
            (0.0, BarrierOutcome::TimeExpiry)
        } else {
            simulate_triple_barrier(
                bars,
                t,
                horizon_mins,
                c.close,
                side_sign,
                tp_bps,
                sl_bps,
            )
        };

        let label_y_perp = if side_sign != 0.0 && gross_pnl_bps - reference_cost_bps > 0.0 {
            1.0
        } else {
            0.0
        };

        out.push(CausalSample {
            bar_index: t,
            timestamp_ms: c.open_time,
            symbol: symbol.to_string(),
            close_price: c.close,
            side_sign,
            features,
            tp_bps,
            sl_bps,
            horizon_sigma_bps,
            perm_entropy: last_regime.permutation_entropy,
            confidence_quality,
            hmm_state: last_regime.hmm_state,
            baseline_p_win: baseline_pred.p_win,
            gross_pnl_bps,
            outcome,
            label_y_perp,
        });
    }

    out
}

/// Conservative Triple-Barrier scan:
/// If BOTH take-profit and stop-loss are breached within the same future candle, **SL wins**.
pub fn simulate_triple_barrier(
    bars: &[HistoryBar],
    entry_idx: usize,
    horizon_mins: usize,
    entry_price: f64,
    side_sign: f64,
    tp_bps: f64,
    sl_bps: f64,
) -> (f64, BarrierOutcome) {
    let tp_price = if side_sign >= 0.0 {
        entry_price * (1.0 + tp_bps / 10_000.0)
    } else {
        entry_price * (1.0 - tp_bps / 10_000.0)
    };
    let sl_price = if side_sign >= 0.0 {
        entry_price * (1.0 - sl_bps / 10_000.0)
    } else {
        entry_price * (1.0 + sl_bps / 10_000.0)
    };

    let end_idx = (entry_idx + horizon_mins).min(bars.len() - 1);
    for k in (entry_idx + 1)..=end_idx {
        let fc = bars[k].candle;
        let (hit_tp, hit_sl) = if side_sign >= 0.0 {
            (fc.high >= tp_price, fc.low <= sl_price)
        } else {
            (fc.low <= tp_price, fc.high >= sl_price)
        };
        if hit_sl {
            // Conservative rule: SL wins even if TP also touched in the same bar
            return (-sl_bps, BarrierOutcome::StopLoss);
        }
        if hit_tp {
            return (tp_bps, BarrierOutcome::TakeProfit);
        }
    }

    let exit_close = bars[end_idx].candle.close;
    let raw_ret_bps = ((exit_close - entry_price) / entry_price.max(1e-12)) * 10_000.0 * side_sign;
    (sanitize_finite(raw_ret_bps, 0.0), BarrierOutcome::TimeExpiry)
}

fn compute_rolling_z(window: &VecDeque<f64>) -> f64 {
    let n = window.len();
    if n < 5 {
        return 0.0;
    }
    let last = *window.back().unwrap_or(&0.0);
    let mean = window.iter().sum::<f64>() / n as f64;
    let var = window
        .iter()
        .map(|x| {
            let d = x - mean;
            d * d
        })
        .sum::<f64>()
        / (n - 1) as f64;
    let std = var.sqrt();
    if std < 1e-12 {
        0.0
    } else {
        ((last - mean) / std).clamp(-3.0, 3.0)
    }
}

/// Exports the exact 26-feature dataset + metadata to CSV for external Python/LightGBM reproducibility.
pub fn export_dataset_csv(path: &Path, samples: &[CausalSample]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let file = File::create(path).map_err(|e| format!("create dataset csv failed: {e}"))?;
    let mut w = BufWriter::new(file);

    write!(w, "timestamp_ms,symbol,side_sign,close_price,tp_bps,sl_bps,gross_pnl_bps,label_y_perp")
        .map_err(|e| format!("write header failed: {e}"))?;
    for name in FEATURE_NAMES {
        write!(w, ",{name}").map_err(|e| format!("write feature col failed: {e}"))?;
    }
    writeln!(w).map_err(|e| format!("write newline failed: {e}"))?;

    for s in samples {
        write!(
            w,
            "{},{},{:.0},{:.6},{:.2},{:.2},{:.2},{:.0}",
            s.timestamp_ms,
            s.symbol,
            s.side_sign,
            s.close_price,
            s.tp_bps,
            s.sl_bps,
            s.gross_pnl_bps,
            s.label_y_perp
        )
        .map_err(|e| format!("write meta failed: {e}"))?;
        for i in 0..NUM_MODEL_FEATURES {
            write!(w, ",{:.5}", s.features.values[i])
                .map_err(|e| format!("write feat failed: {e}"))?;
        }
        writeln!(w).map_err(|e| format!("write nl failed: {e}"))?;
    }
    w.flush().map_err(|e| format!("flush failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::Candle;

    #[test]
    fn test_triple_barrier_conservative_sl_wins_tie() {
        let bars = vec![
            HistoryBar {
                candle: Candle {
                    open_time: 0,
                    open: 100.0,
                    high: 100.1,
                    low: 99.9,
                    close: 100.0,
                    volume: 10.0,
                },
                buy_volume: 6.0,
            },
            // Next bar hits BOTH TP (+50 bps = 100.5) AND SL (-40 bps = 99.6)
            HistoryBar {
                candle: Candle {
                    open_time: 60_000,
                    open: 100.0,
                    high: 101.0,
                    low: 99.0,
                    close: 100.8,
                    volume: 20.0,
                },
                buy_volume: 12.0,
            },
        ];
        let (pnl, outcome) = simulate_triple_barrier(&bars, 0, 15, 100.0, 1.0, 50.0, 40.0);
        assert_eq!(outcome, BarrierOutcome::StopLoss);
        assert!((pnl - (-40.0)).abs() < 1e-6);
    }

    #[test]
    fn test_causal_deriv_alignment_produces_nonzero_zscores_without_lookahead() {
        let mut bars = Vec::with_capacity(220);
        let mut deriv = Vec::new();
        let base_ts = 1_700_000_000_000u64;
        let mut price = 100.0_f64;
        for i in 0..220usize {
            let ts = base_ts + (i as u64) * 60_000;
            // Gentle oscillation so regime & volatility warm up cleanly
            let delta = if i % 2 == 0 { 0.35 } else { -0.25 };
            let open = price;
            price += delta;
            bars.push(HistoryBar {
                candle: Candle {
                    open_time: ts,
                    open,
                    high: open.max(price) + 0.15,
                    low: open.min(price) - 0.15,
                    close: price,
                    volume: 50.0 + (i % 7) as f64 * 5.0,
                },
                buy_volume: 28.0 + (i % 5) as f64 * 3.0,
            });
            if i % 5 == 0 {
                // Distinct funding & non-linear OI growth so rolling z-scores are non-zero
                let oi = 1_000.0 + (i as f64) * 4.0 + ((i % 15) as f64) * 3.0;
                let funding = 0.0001 + (i as f64) * 0.000002;
                deriv.push(DerivHistoryPoint {
                    timestamp_ms: ts,
                    funding_rate: funding,
                    open_interest: oi,
                });
            }
        }

        let samples_with_deriv = extract_causal_dataset("BTCUSDT", &bars, &deriv, 15, 3, 11.0);
        assert!(!samples_with_deriv.is_empty());

        let has_funding_z = samples_with_deriv
            .iter()
            .any(|s| s.features.values[1].abs() > 1e-4);
        let has_oi_z = samples_with_deriv
            .iter()
            .any(|s| s.features.values[2].abs() > 1e-4);
        assert!(has_funding_z, "Expected non-zero causal deriv_funding_z");
        assert!(has_oi_z, "Expected non-zero causal deriv_oi_delta_z");

        // Perturbing future deriv points AFTER bar 150 must NOT alter features at bars <= 150 (zero lookahead)
        let mut deriv_future_mutated = deriv.clone();
        let cutoff_ts = bars[150].candle.open_time;
        for pt in &mut deriv_future_mutated {
            if pt.timestamp_ms > cutoff_ts {
                pt.funding_rate = 0.05;
                pt.open_interest = 9_999_999.0;
            }
        }
        let samples_mut = extract_causal_dataset("BTCUSDT", &bars, &deriv_future_mutated, 15, 3, 11.0);
        for (a, b) in samples_with_deriv.iter().zip(samples_mut.iter()) {
            if a.bar_index <= 150 {
                assert_eq!(a.features.values[1], b.features.values[1], "Lookahead detected in deriv_funding_z");
                assert_eq!(a.features.values[2], b.features.values[2], "Lookahead detected in deriv_oi_delta_z");
            }
        }
    }
}
