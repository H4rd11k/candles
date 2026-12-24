//! Purged Walk-Forward Cross-Validation & Institutional Go/No-Go Evaluator (`MODULE A`).

use quant_core::{DecisionEngine, GbdtArtifact, GbdtProbabilityModel, HmmState, ProbabilityModel};
use serde::{Deserialize, Serialize};

use crate::causal::CausalSample;
use crate::gbdt::{train_gbdt, GbdtTrainConfig};

/// Empirical Triple-Barrier payoff realization ratios `(win_realization, loss_realization)`
/// fitted strictly on in-fold training data (Zero Lookahead) per HMM regime:
/// index 0 = `LowVolRange`, index 1 = `DirectionalTrend`, index 2 = `HighVolPanic`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayoffCalibration {
    pub by_regime: [(f64, f64); 3],
}

impl PayoffCalibration {
    pub fn prior() -> Self {
        Self {
            by_regime: [
                DecisionEngine::payoff_realization_factors(HmmState::LowVolRange),
                DecisionEngine::payoff_realization_factors(HmmState::DirectionalTrend),
                DecisionEngine::payoff_realization_factors(HmmState::HighVolPanic),
            ],
        }
    }

    #[inline]
    fn regime_idx(state: HmmState) -> usize {
        match state {
            HmmState::LowVolRange => 0,
            HmmState::DirectionalTrend => 1,
            HmmState::HighVolPanic => 2,
        }
    }

    #[inline]
    pub fn for_state(&self, state: HmmState) -> (f64, f64) {
        self.by_regime[Self::regime_idx(state)]
    }

    /// Fits empirical `E[gross_pnl | label_y_perp == 1] / E[tp_bps]` and
    /// `E[-gross_pnl | label_y_perp == 0] / E[sl_bps]` strictly on `train_slice`
    /// (active directional candidates only) with Bayesian shrinkage toward priors.
    /// Conditioned on `label_y_perp` (the exact event predicted by `p_win`) so
    /// `E[gross_pnl] = p_win * (tp * win_real) - (1 - p_win) * (sl * loss_real)`
    /// remains unbiased across all fee tiers.
    pub fn fit_causal(train_slice: &[CausalSample]) -> Self {
        let prior = Self::prior();
        let mut win_pnl = [0.0_f64; 3];
        let mut win_tp = [0.0_f64; 3];
        let mut win_n = [0usize; 3];
        let mut loss_pnl = [0.0_f64; 3];
        let mut loss_sl = [0.0_f64; 3];
        let mut loss_n = [0usize; 3];

        let (mut g_win_pnl, mut g_win_tp, mut g_win_n) = (0.0_f64, 0.0_f64, 0usize);
        let (mut g_loss_pnl, mut g_loss_sl, mut g_loss_n) = (0.0_f64, 0.0_f64, 0usize);

        for s in train_slice {
            if s.side_sign == 0.0 {
                continue;
            }
            let r = Self::regime_idx(s.hmm_state);
            if s.label_y_perp > 0.5 {
                if s.tp_bps > 1e-6 {
                    win_pnl[r] += s.gross_pnl_bps;
                    win_tp[r] += s.tp_bps;
                    win_n[r] += 1;
                    g_win_pnl += s.gross_pnl_bps;
                    g_win_tp += s.tp_bps;
                    g_win_n += 1;
                }
            } else if s.sl_bps > 1e-6 {
                let neg_pnl = -s.gross_pnl_bps;
                loss_pnl[r] += neg_pnl;
                loss_sl[r] += s.sl_bps;
                loss_n[r] += 1;
                g_loss_pnl += neg_pnl;
                g_loss_sl += s.sl_bps;
                g_loss_n += 1;
            }
        }

        let global_win = if g_win_n >= 20 && g_win_tp > 1e-6 {
            (g_win_pnl / g_win_tp).clamp(0.25, 1.0)
        } else {
            0.65
        };
        let global_loss = if g_loss_n >= 20 && g_loss_sl > 1e-6 {
            (g_loss_pnl / g_loss_sl).clamp(0.20, 1.0)
        } else {
            0.55
        };

        let mut by_regime = prior.by_regime;
        let shrink_k = 30.0_f64;
        for r in 0..3 {
            let wr = if win_n[r] > 0 && win_tp[r] > 1e-6 {
                let emp = (win_pnl[r] / win_tp[r]).clamp(0.25, 1.0);
                let w = (win_n[r] as f64) / (win_n[r] as f64 + shrink_k);
                w * emp + (1.0 - w) * global_win
            } else {
                0.5 * global_win + 0.5 * prior.by_regime[r].0
            };
            let lr = if loss_n[r] > 0 && loss_sl[r] > 1e-6 {
                let emp = (loss_pnl[r] / loss_sl[r]).clamp(0.20, 1.0);
                let w = (loss_n[r] as f64) / (loss_n[r] as f64 + shrink_k);
                w * emp + (1.0 - w) * global_loss
            } else {
                0.5 * global_loss + 0.5 * prior.by_regime[r].1
            };
            by_regime[r] = (wr.clamp(0.25, 1.0), lr.clamp(0.20, 1.0));
        }

        Self { by_regime }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategyMetrics {
    pub name: String,
    pub cost_bps: f64,
    pub trades: usize,
    pub total_bars: usize,
    pub no_trade_ratio_pct: f64,
    pub net_return_pct: f64,
    pub sharpe: f64,
    pub sortino: f64,
    pub profit_factor: f64,
    pub max_drawdown_pct: f64,
    pub win_rate_pct: f64,
    pub avg_rr: f64,
    pub brier_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldReport {
    pub fold_idx: usize,
    pub train_samples: usize,
    pub purge_samples: usize,
    pub test_samples: usize,
    pub buy_and_hold_pct: f64,
    pub baseline_perp: StrategyMetrics,
    pub ml_gbdt_perp: StrategyMetrics,
    pub ml_gbdt_maker: StrategyMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkForwardReport {
    pub symbol: String,
    pub horizon_mins: usize,
    pub total_samples: usize,
    pub folds: Vec<FoldReport>,
    pub oos_buy_and_hold_pct: f64,
    pub oos_baseline_perp: StrategyMetrics,
    pub oos_ml_gbdt_perp: StrategyMetrics,
    /// Fee sensitivity for ML-GBDT OOS: 20 bps (Spot), 11 bps (Perp Taker), 4 bps (Perp Maker), 0 bps (Gross)
    pub fee_sensitivity: Vec<StrategyMetrics>,
    /// Mean causal payoff realization ratios across folds `[LowVolRange, DirectionalTrend, HighVolPanic]`
    pub payoff_calibration: PayoffCalibration,
    /// Mean feature-group importance across folds: `[flow, deriv, regime, structure]`
    pub group_importance: [f64; 4],
    /// Separate strict fold-level gate summary at 4 bps Perp Maker (`PF >= 1.15`, `Sharpe >= 1.0`, `>= majority` folds, Brier < Baseline)
    pub maker_passing_folds: usize,
    pub maker_verdict: String, // "GO" or "NO-GO"
    pub verdict: String, // "GO" or "NO-GO" (strict 11 bps Perp Taker gate)
    pub verdict_reasons: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WalkForwardConfig {
    pub gbdt: GbdtTrainConfig,
    pub max_perm_entropy: f64,
    pub min_ev_bps: f64,
}

impl Default for WalkForwardConfig {
    fn default() -> Self {
        Self {
            gbdt: GbdtTrainConfig::default(),
            max_perm_entropy: 0.92,
            min_ev_bps: 5.0,
        }
    }
}

/// Runs rolling Purged Walk-Forward CV on `samples` (strictly chronological) and returns
/// both the full OOS report and the final GBDT artifact trained on the latest window.
pub fn run_purged_walk_forward(
    symbol: &str,
    samples: &[CausalSample],
    horizon_mins: usize,
    step_bars: usize,
    num_folds: usize,
    wf_cfg: &WalkForwardConfig,
) -> (WalkForwardReport, GbdtArtifact) {
    let n = samples.len();
    let num_folds = num_folds.clamp(3, 6);
    // 1-day purge gap in sampled bars (e.g. 1440 / step_bars)
    let purge_samples = (1440 / step_bars.max(1)).min(n / 12).max(20);

    // Split timeline so initial train = ~45% of samples, remaining ~55% split into `num_folds` OOS test blocks
    let init_train = (n * 45) / 100;
    let remaining = n.saturating_sub(init_train + purge_samples);
    let fold_test_len = (remaining / num_folds).max(100);

    let overlap_bars = (horizon_mins / step_bars.max(1)).max(1);
    let cfg = GbdtTrainConfig {
        purge_bars: overlap_bars.max(8),
        overlap_bars,
        ..wf_cfg.gbdt.clone()
    };

    let mut folds = Vec::with_capacity(num_folds);
    let mut oos_samples: Vec<&CausalSample> = Vec::new();
    let mut oos_ml_probs: Vec<f64> = Vec::new();
    let mut oos_base_probs: Vec<f64> = Vec::new();
    let mut oos_calibs: Vec<PayoffCalibration> = Vec::new();
    let mut fold_calibs: Vec<PayoffCalibration> = Vec::new();
    let mut fold_importances: Vec<[f64; 4]> = Vec::new();
    let mut last_artifact = None;
    let maker_min_ev = (wf_cfg.min_ev_bps * 0.6).min(3.0);

    for f in 0..num_folds {
        let test_start = init_train + purge_samples + f * fold_test_len;
        let test_end = if f + 1 == num_folds {
            n
        } else {
            (test_start + fold_test_len).min(n)
        };
        if test_start >= n || test_end <= test_start + 30 {
            break;
        }
        let train_end = test_start.saturating_sub(purge_samples);
        // Rolling window: keep last ~60% of available history or full expanding window up to train_end
        let train_start = train_end.saturating_sub(init_train + fold_test_len);
        let train_slice = &samples[train_start..train_end];
        let test_slice = &samples[test_start..test_end];

        // Train GBDT strictly on active directional candidates in `train_slice` (Zero Lookahead)
        let active_train: Vec<CausalSample> = train_slice
            .iter()
            .filter(|s| s.side_sign != 0.0)
            .cloned()
            .collect();
        let artifact = train_gbdt(&active_train, &cfg);
        let model = GbdtProbabilityModel::from_artifact(artifact.clone()).expect("valid artifact");

        // Fit empirical payoff realization ratios strictly on `train_slice` (Zero Lookahead)
        let calib = PayoffCalibration::fit_causal(train_slice);
        let test_calibs = vec![calib; test_slice.len()];

        let ml_probs: Vec<f64> = test_slice
            .iter()
            .map(|s| model.predict_tabular(&s.features).p_win)
            .collect();
        let base_probs: Vec<f64> = test_slice.iter().map(|s| s.baseline_p_win).collect();

        let bh_pct = buy_and_hold_return_pct(test_slice);
        let baseline_perp = evaluate_strategy(
            "Baseline-1 (Online)",
            test_slice,
            &base_probs,
            &test_calibs,
            11.0,
            wf_cfg.min_ev_bps,
            wf_cfg.max_perm_entropy,
            horizon_mins,
        );
        let ml_gbdt_perp = evaluate_strategy(
            "ML-GBDT (Platt)",
            test_slice,
            &ml_probs,
            &test_calibs,
            11.0,
            wf_cfg.min_ev_bps,
            wf_cfg.max_perm_entropy,
            horizon_mins,
        );
        let ml_gbdt_maker = evaluate_strategy(
            "ML-GBDT @ 4 bps (Maker)",
            test_slice,
            &ml_probs,
            &test_calibs,
            4.0,
            maker_min_ev,
            wf_cfg.max_perm_entropy,
            horizon_mins,
        );

        for (i, s) in test_slice.iter().enumerate() {
            oos_samples.push(s);
            oos_ml_probs.push(ml_probs[i]);
            oos_base_probs.push(base_probs[i]);
            oos_calibs.push(calib);
        }
        fold_calibs.push(calib);
        fold_importances.push(artifact.group_importance);

        folds.push(FoldReport {
            fold_idx: f + 1,
            train_samples: active_train.len(),
            purge_samples,
            test_samples: test_slice.len(),
            buy_and_hold_pct: bh_pct,
            baseline_perp,
            ml_gbdt_perp,
            ml_gbdt_maker,
        });
        last_artifact = Some(artifact);
    }

    // Train final artifact on active directional candidates for optional production deployment
    let final_artifact = last_artifact.unwrap_or_else(|| {
        let active_all: Vec<CausalSample> = samples
            .iter()
            .filter(|s| s.side_sign != 0.0)
            .cloned()
            .collect();
        train_gbdt(&active_all, &cfg)
    });

    let mean_payoff_calib = if fold_calibs.is_empty() {
        PayoffCalibration::prior()
    } else {
        let k = fold_calibs.len() as f64;
        let mut avg = [(0.0_f64, 0.0_f64); 3];
        for c in &fold_calibs {
            for r in 0..3 {
                avg[r].0 += c.by_regime[r].0 / k;
                avg[r].1 += c.by_regime[r].1 / k;
            }
        }
        PayoffCalibration { by_regime: avg }
    };

    let oos_owned: Vec<CausalSample> = oos_samples.into_iter().cloned().collect();
    let oos_buy_and_hold_pct = buy_and_hold_return_pct(&oos_owned);
    let oos_baseline_perp = evaluate_strategy(
        "Baseline-1 (Online)",
        &oos_owned,
        &oos_base_probs,
        &oos_calibs,
        11.0,
        wf_cfg.min_ev_bps,
        wf_cfg.max_perm_entropy,
        horizon_mins,
    );
    let oos_ml_gbdt_perp = evaluate_strategy(
        "ML-GBDT (Platt)",
        &oos_owned,
        &oos_ml_probs,
        &oos_calibs,
        11.0,
        wf_cfg.min_ev_bps,
        wf_cfg.max_perm_entropy,
        horizon_mins,
    );

    let mean_group_importance = if fold_importances.is_empty() {
        final_artifact.group_importance
    } else {
        let k = fold_importances.len() as f64;
        let mut avg = [0.0_f64; 4];
        for imp in &fold_importances {
            for j in 0..4 {
                avg[j] += imp[j] / k;
            }
        }
        avg
    };

    // Fee breakeven sensitivity sweep on OOS ML-GBDT using the same causal `label_y_perp`-conditioned payoff ratios
    let fee_tiers: [(&str, f64, f64); 7] = [
        ("ML-GBDT @ 20 bps (Spot)", 20.0, wf_cfg.min_ev_bps),
        ("ML-GBDT @ 11 bps (Perp Taker)", 11.0, wf_cfg.min_ev_bps),
        ("ML-GBDT @ 8 bps (VIP Taker)", 8.0, wf_cfg.min_ev_bps.min(4.0)),
        ("ML-GBDT @ 6 bps (Hybrid)", 6.0, maker_min_ev),
        ("ML-GBDT @ 4 bps (Perp Maker)", 4.0, maker_min_ev),
        ("ML-GBDT @ 2 bps (VIP Maker)", 2.0, 1.0),
        ("ML-GBDT @ 0 bps (Gross)", 0.0, 0.0),
    ];
    let fee_sensitivity: Vec<StrategyMetrics> = fee_tiers
        .iter()
        .map(|&(name, cost_bps, min_ev)| {
            evaluate_strategy(
                name,
                &oos_owned,
                &oos_ml_probs,
                &oos_calibs,
                cost_bps,
                min_ev,
                wf_cfg.max_perm_entropy,
                horizon_mins,
            )
        })
        .collect();

    // Strict Institutional Go / No-Go Gate (Section 6 of MODULE_A spec)
    let mut reasons = Vec::new();
    let passing_folds = folds
        .iter()
        .filter(|f| f.ml_gbdt_perp.profit_factor >= 1.15 && f.ml_gbdt_perp.sharpe >= 1.0)
        .count();
    let majority_needed = (folds.len() / 2) + 1;

    if oos_ml_gbdt_perp.profit_factor < 1.15 {
        reasons.push(format!(
            "OOS Profit Factor ({:.2}) < 1.15 при 11 bps комиссиях",
            oos_ml_gbdt_perp.profit_factor
        ));
    }
    if oos_ml_gbdt_perp.sharpe < 1.0 {
        reasons.push(format!(
            "OOS Annualized Sharpe ({:.2}) < 1.00",
            oos_ml_gbdt_perp.sharpe
        ));
    }
    if passing_folds < majority_needed {
        reasons.push(format!(
            "Порог PF>=1.15 & Sharpe>=1.0 пройден лишь на {}/{} фолдах (нужно >= {})",
            passing_folds,
            folds.len(),
            majority_needed
        ));
    }
    if oos_ml_gbdt_perp.brier_score > oos_baseline_perp.brier_score {
        reasons.push(format!(
            "Brier Score ML ({:.4}) хуже Baseline-1 ({:.4})",
            oos_ml_gbdt_perp.brier_score, oos_baseline_perp.brier_score
        ));
    }
    if oos_ml_gbdt_perp.sharpe <= oos_baseline_perp.sharpe {
        reasons.push(format!(
            "ML Sharpe ({:.2}) не превосходит Baseline-1 ({:.2})",
            oos_ml_gbdt_perp.sharpe, oos_baseline_perp.sharpe
        ));
    }

    let maker_passing_folds = folds
        .iter()
        .filter(|f| f.ml_gbdt_maker.profit_factor >= 1.15 && f.ml_gbdt_maker.sharpe >= 1.0)
        .count();
    let oos_ml_maker = fee_sensitivity
        .iter()
        .find(|m| (m.cost_bps - 4.0).abs() < 0.1);
    let oos_base_maker = evaluate_strategy(
        "Baseline-1 @ 4 bps",
        &oos_owned,
        &oos_base_probs,
        &oos_calibs,
        4.0,
        maker_min_ev,
        wf_cfg.max_perm_entropy,
        horizon_mins,
    );
    let maker_go = oos_ml_maker.is_some_and(|m| {
        m.profit_factor >= 1.15
            && m.sharpe >= 1.0
            && maker_passing_folds >= majority_needed
            && m.brier_score <= oos_base_maker.brier_score
            && m.sharpe > oos_base_maker.sharpe
    });
    let maker_verdict = if maker_go {
        "GO".to_string()
    } else {
        "NO-GO".to_string()
    };

    let verdict = if reasons.is_empty() {
        reasons.push(format!(
            "Пройдены все гейты: OOS PF={:.2}, Sharpe={:.2}, Brier={:.4} < Baseline {:.4}",
            oos_ml_gbdt_perp.profit_factor,
            oos_ml_gbdt_perp.sharpe,
            oos_ml_gbdt_perp.brier_score,
            oos_baseline_perp.brier_score
        ));
        "GO".to_string()
    } else {
        "NO-GO".to_string()
    };

    (
        WalkForwardReport {
            symbol: symbol.to_string(),
            horizon_mins,
            total_samples: n,
            folds,
            oos_buy_and_hold_pct,
            oos_baseline_perp,
            oos_ml_gbdt_perp,
            fee_sensitivity,
            payoff_calibration: mean_payoff_calib,
            group_importance: mean_group_importance,
            maker_passing_folds,
            maker_verdict,
            verdict,
            verdict_reasons: reasons,
        },
        final_artifact,
    )
}

fn buy_and_hold_return_pct(samples: &[CausalSample]) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let first = samples[0].close_price;
    let last = samples[samples.len() - 1].close_price;
    if first <= 0.0 {
        0.0
    } else {
        ((last - first) / first) * 100.0
    }
}

/// Non-overlapping EV_net + Veto trade simulator on OOS samples using strictly causal payoff realization.
#[allow(clippy::too_many_arguments)]
fn evaluate_strategy(
    name: &str,
    samples: &[CausalSample],
    probs: &[f64],
    calibs: &[PayoffCalibration],
    cost_bps: f64,
    min_ev_bps: f64,
    max_perm_entropy: f64,
    horizon_mins: usize,
) -> StrategyMetrics {
    let total_bars = samples.len();
    if total_bars == 0 {
        return StrategyMetrics {
            name: name.to_string(),
            cost_bps,
            trades: 0,
            total_bars: 0,
            no_trade_ratio_pct: 100.0,
            net_return_pct: 0.0,
            sharpe: 0.0,
            sortino: 0.0,
            profit_factor: 0.0,
            max_drawdown_pct: 0.0,
            win_rate_pct: 0.0,
            avg_rr: 0.0,
            brier_score: 0.25,
        };
    }

    // Brier score across active directional OOS candidates (evaluated against net positive outcome at `cost_bps`)
    let mut brier_sum = 0.0;
    let mut active_count = 0usize;
    for (s, &p) in samples.iter().zip(probs.iter()) {
        if s.side_sign == 0.0 {
            continue;
        }
        let y = if s.gross_pnl_bps - cost_bps > 0.0 { 1.0 } else { 0.0 };
        let d = p - y;
        brier_sum += d * d;
        active_count += 1;
    }
    let brier_score = if active_count > 0 {
        brier_sum / active_count as f64
    } else {
        0.25
    };

    let mut equity = 1.0_f64;
    let mut peak = 1.0_f64;
    let mut max_dd = 0.0_f64;
    let mut trade_returns: Vec<f64> = Vec::new();
    let mut sum_wins = 0.0_f64;
    let mut sum_losses = 0.0_f64;
    let mut win_count = 0usize;
    let mut loss_count = 0usize;
    let mut next_free_bar = 0usize;

    for (idx, (s, &p_win)) in samples.iter().zip(probs.iter()).enumerate() {
        if s.bar_index < next_free_bar {
            continue;
        }
        // Reject weak/neutral directional candidates (below MIN_DIRECTIONAL_CONVICTION)
        if s.side_sign == 0.0 {
            continue;
        }
        // Veto Gate: reject high-entropy noise
        if s.perm_entropy >= max_perm_entropy {
            continue;
        }
        let calib = calibs.get(idx).copied().unwrap_or_else(PayoffCalibration::prior);
        let (win_real, loss_real) = calib.for_state(s.hmm_state);
        let ev_net_bps = p_win * (s.tp_bps * win_real) - (1.0 - p_win) * (s.sl_bps * loss_real) - cost_bps;
        if ev_net_bps < min_ev_bps {
            continue;
        }

        // Execute non-overlapping trade
        let net_bps = s.gross_pnl_bps - cost_bps;
        let ret = net_bps / 10_000.0;
        trade_returns.push(ret);
        equity *= (1.0 + ret).max(0.01);
        peak = peak.max(equity);
        let dd = (peak - equity) / peak;
        if dd > max_dd {
            max_dd = dd;
        }
        if net_bps > 0.0 {
            sum_wins += net_bps;
            win_count += 1;
        } else {
            sum_losses += net_bps.abs();
            loss_count += 1;
        }
        next_free_bar = s.bar_index + horizon_mins;
    }

    let trades = trade_returns.len();
    let no_trade_ratio_pct = ((total_bars.saturating_sub(trades)) as f64 / total_bars as f64) * 100.0;
    let net_return_pct = (equity - 1.0) * 100.0;
    let profit_factor = if sum_losses > 1e-9 {
        sum_wins / sum_losses
    } else if sum_wins > 0.0 {
        9.99
    } else {
        0.0
    };
    let win_rate_pct = if trades > 0 {
        (win_count as f64 / trades as f64) * 100.0
    } else {
        0.0
    };
    let avg_win = if win_count > 0 { sum_wins / win_count as f64 } else { 0.0 };
    let avg_loss = if loss_count > 0 { sum_losses / loss_count as f64 } else { 0.0 };
    let avg_rr = if avg_loss > 1e-9 { avg_win / avg_loss } else { 0.0 };

    // Annualize Sharpe & Sortino based on actual OOS calendar duration
    let duration_days = if samples.len() >= 2 {
        let dt_ms = samples[samples.len() - 1]
            .timestamp_ms
            .saturating_sub(samples[0].timestamp_ms);
        (dt_ms as f64 / 86_400_000.0).max(1.0)
    } else {
        1.0
    };
    let trades_per_year = (trades as f64 / duration_days) * 365.0;

    let (sharpe, sortino) = if trades >= 5 {
        let mean = trade_returns.iter().sum::<f64>() / trades as f64;
        let var = trade_returns
            .iter()
            .map(|r| {
                let d = r - mean;
                d * d
            })
            .sum::<f64>()
            / (trades - 1) as f64;
        let std = var.sqrt();
        let down_var = trade_returns
            .iter()
            .filter(|&&r| r < 0.0)
            .map(|r| r * r)
            .sum::<f64>()
            / trades as f64;
        let down_std = down_var.sqrt();
        let ann = trades_per_year.sqrt();
        let sh = if std > 1e-12 { (mean / std) * ann } else { 0.0 };
        let so = if down_std > 1e-12 { (mean / down_std) * ann } else { 0.0 };
        (sh, so)
    } else {
        (0.0, 0.0)
    };

    StrategyMetrics {
        name: name.to_string(),
        cost_bps,
        trades,
        total_bars,
        no_trade_ratio_pct,
        net_return_pct,
        sharpe,
        sortino,
        profit_factor,
        max_drawdown_pct: max_dd * 100.0,
        win_rate_pct,
        avg_rr,
        brier_score,
    }
}

pub fn format_markdown_report(r: &WalkForwardReport) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "\n## Purged Walk-Forward CV — {} (Horizon: {}m, Samples: {})\n\n",
        r.symbol, r.horizon_mins, r.total_samples
    ));
    s.push_str("| Fold | Train / Purge / Test | B&H % | Base-1 Net% (PF / Sh) | ML-GBDT Net% (PF / Sh / DD%) | Brier (Base vs ML) | NoTrade% |\n");
    s.push_str("|---:|---:|---:|---:|---:|---:|---:|\n");
    for f in &r.folds {
        s.push_str(&format!(
            "| {} | {} / {} / {} | {:+.2}% | {:+.2}% ({:.2} / {:+.2}) | {:+.2}% ({:.2} / {:+.2} / {:.2}%) | {:.4} vs {:.4} | {:.1}% |\n",
            f.fold_idx,
            f.train_samples,
            f.purge_samples,
            f.test_samples,
            f.buy_and_hold_pct,
            f.baseline_perp.net_return_pct,
            f.baseline_perp.profit_factor,
            f.baseline_perp.sharpe,
            f.ml_gbdt_perp.net_return_pct,
            f.ml_gbdt_perp.profit_factor,
            f.ml_gbdt_perp.sharpe,
            f.ml_gbdt_perp.max_drawdown_pct,
            f.baseline_perp.brier_score,
            f.ml_gbdt_perp.brier_score,
            f.ml_gbdt_perp.no_trade_ratio_pct,
        ));
    }

    s.push_str("\n### Aggregate Out-of-Sample (OOS) Comparison @ 11 bps Perp Taker\n\n");
    s.push_str("| Strategy | Trades | Net Return | Sharpe | Sortino | PF | MaxDD | WinRate | Avg R:R | Brier | NoTrade% |\n");
    s.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    s.push_str(&format!(
        "| Baseline-0 (Buy & Hold) | 1 | {:+.2}% | — | — | — | — | — | — | — | 0.0% |\n",
        r.oos_buy_and_hold_pct
    ));
    for m in [&r.oos_baseline_perp, &r.oos_ml_gbdt_perp] {
        s.push_str(&format!(
            "| {} | {} | {:+.2}% | {:+.2} | {:+.2} | {:.2} | {:.2}% | {:.1}% | {:.2} | {:.4} | {:.1}% |\n",
            m.name,
            m.trades,
            m.net_return_pct,
            m.sharpe,
            m.sortino,
            m.profit_factor,
            m.max_drawdown_pct,
            m.win_rate_pct,
            m.avg_rr,
            m.brier_score,
            m.no_trade_ratio_pct,
        ));
    }

    s.push_str("\n### Fee Breakeven Sensitivity (ML-GBDT OOS)\n\n");
    s.push_str("| Fee Tier | Trades | Net Return | Sharpe | PF | MaxDD | WinRate |\n");
    s.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
    for m in &r.fee_sensitivity {
        s.push_str(&format!(
            "| {} | {} | {:+.2}% | {:+.2} | {:.2} | {:.2}% | {:.1}% |\n",
            m.name,
            m.trades,
            m.net_return_pct,
            m.sharpe,
            m.profit_factor,
            m.max_drawdown_pct,
            m.win_rate_pct,
        ));
    }

    let pc = r.payoff_calibration.by_regime;
    let gi = r.group_importance;
    s.push_str(&format!(
        "\n- Causal Payoff Realization (mean across folds): Range=({:.2} TP / {:.2} SL), Trend=({:.2} TP / {:.2} SL), Panic=({:.2} TP / {:.2} SL)\n",
        pc[0].0, pc[0].1, pc[1].0, pc[1].1, pc[2].0, pc[2].1
    ));
    s.push_str(&format!(
        "- Mean Group Importance `[flow, deriv, regime, structure]`: `[{:.1}%, {:.1}%, {:.1}%, {:.1}%]`\n",
        gi[0] * 100.0, gi[1] * 100.0, gi[2] * 100.0, gi[3] * 100.0
    ));
    s.push_str(&format!(
        "- Maker Gate (4 bps): **`{}`** ({}/{} folds passing PF>=1.15 & Sharpe>=1.0)\n",
        r.maker_verdict,
        r.maker_passing_folds,
        r.folds.len()
    ));

    s.push_str(&format!("\n**VERDICT (11 bps Taker): `{}`**\n", r.verdict));
    for reason in &r.verdict_reasons {
        s.push_str(&format!("- {}\n", reason));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::causal::BarrierOutcome;
    use quant_core::{ModelFeatureRow, NUM_MODEL_FEATURES};

    fn dummy_sample(hmm: HmmState, side: f64, tp: f64, sl: f64, gross_pnl: f64) -> CausalSample {
        CausalSample {
            bar_index: 0,
            timestamp_ms: 0,
            symbol: "BTCUSDT".into(),
            close_price: 100.0,
            side_sign: side,
            features: ModelFeatureRow {
                values: [0.0; NUM_MODEL_FEATURES],
                side_sign: side as f32,
            },
            tp_bps: tp,
            sl_bps: sl,
            horizon_sigma_bps: 50.0,
            perm_entropy: 0.80,
            confidence_quality: 70.0,
            hmm_state: hmm,
            baseline_p_win: 0.5,
            gross_pnl_bps: gross_pnl,
            outcome: BarrierOutcome::TimeExpiry,
            label_y_perp: if gross_pnl > 11.0 { 1.0 } else { 0.0 },
        }
    }

    #[test]
    fn test_payoff_calibration_discounts_time_expiry_and_ignores_neutral() {
        let mut samples = Vec::new();
        for _ in 0..60 {
            // Active LowVolRange wins realizing 60% of 100 bps TP (+60 bps)
            samples.push(dummy_sample(HmmState::LowVolRange, 1.0, 100.0, 80.0, 60.0));
            // Active LowVolRange losses realizing 50% of 80 bps SL (-40 bps)
            samples.push(dummy_sample(HmmState::LowVolRange, -1.0, 100.0, 80.0, -40.0));
            // Neutral candidates must be ignored by causal payoff calibration
            samples.push(dummy_sample(HmmState::LowVolRange, 0.0, 100.0, 80.0, 0.0));
        }
        let cal = PayoffCalibration::fit_causal(&samples);
        let (wr, lr) = cal.for_state(HmmState::LowVolRange);
        assert!((wr - 0.60).abs() < 0.02, "expected win_real ~0.60, got {wr}");
        assert!((lr - 0.50).abs() < 0.02, "expected loss_real ~0.50, got {lr}");
    }
}
