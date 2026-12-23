use std::collections::BTreeMap;

use crate::types::{
    sanitize_finite, Candle, CrossAssetMetrics, PairCointegration, SymbolId, TailRiskMetrics,
};

#[derive(Debug, Clone, Default)]
pub struct CrossRiskEngine;

impl CrossRiskEngine {
    pub fn compute_tail_risk(candles: &[Candle]) -> TailRiskMetrics {
        if candles.len() < 15 {
            return TailRiskMetrics {
                skewness: 0.0,
                excess_kurtosis: 0.0,
                var_95_pct: 0.0,
                var_99_pct: 0.0,
                cvar_99_pct: 0.0,
                max_safe_exposure_pct: 25.0,
            };
        }
        let mut rets = Vec::with_capacity(candles.len() - 1);
        for w in candles.windows(2) {
            if w[0].close.is_finite()
                && w[1].close.is_finite()
                && w[0].close > 0.0
                && w[1].close > 0.0
            {
                rets.push((w[1].close / w[0].close).ln());
            }
        }
        let n = rets.len() as f64;
        if n < 10.0 {
            return TailRiskMetrics {
                skewness: 0.0,
                excess_kurtosis: 0.0,
                var_95_pct: 0.0,
                var_99_pct: 0.0,
                cvar_99_pct: 0.0,
                max_safe_exposure_pct: 25.0,
            };
        }
        let mean = rets.iter().sum::<f64>() / n;
        let var = (rets.iter().map(|&r| (r - mean).powi(2)).sum::<f64>() / n).max(1e-12);
        let std = var.sqrt();

        let m3 = rets.iter().map(|&r| ((r - mean) / std).powi(3)).sum::<f64>() / n;
        let m4 = rets.iter().map(|&r| ((r - mean) / std).powi(4)).sum::<f64>() / n;
        let skew = m3.clamp(-4.0, 4.0);
        let kurt = (m4 - 3.0).clamp(-2.0, 12.0);

        // Cornish-Fisher modified z-scores for 95% (z=1.64485) and 99% (z=2.32635)
        let cf_z = |z: f64| -> f64 {
            let z2 = z * z;
            let z3 = z2 * z;
            (z + (z2 - 1.0) * skew / 6.0
                + (z3 - 3.0 * z) * kurt / 24.0
                - (2.0 * z3 - 5.0 * z) * skew * skew / 36.0)
                .max(z * 0.5)
        };

        // Scale 1-min sigma to 1-hour horizon (sqrt(60)) for readable % risk
        let horizon_scale = (60.0_f64).sqrt();
        let var_95_pct = (cf_z(1.64485) * std * horizon_scale * 100.0).max(0.05);
        let var_99_pct = (cf_z(2.32635) * std * horizon_scale * 100.0).max(var_95_pct);

        // Empirical Expected Shortfall (true 99% CVaR on signed loss distribution -r)
        let mut losses: Vec<f64> = rets.iter().map(|&r| -r).collect();
        losses.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let tail_count = (((losses.len() as f64) * 0.01).ceil() as usize)
            .max(2)
            .min(losses.len());
        let emp_cvar = (losses[..tail_count].iter().sum::<f64>() / tail_count as f64)
            .max(0.0)
            * horizon_scale
            * 100.0;
        let cvar_99_pct = emp_cvar.max(var_99_pct * 1.08);

        // Volatility-targeted max safe exposure (target 1.5% hourly risk budget)
        let max_safe_exposure_pct = (150.0 / cvar_99_pct.max(0.5)).clamp(5.0, 100.0);

        TailRiskMetrics {
            skewness: sanitize_finite(skew, 0.0),
            excess_kurtosis: sanitize_finite(kurt, 0.0),
            var_95_pct: sanitize_finite(var_95_pct, 0.5),
            var_99_pct: sanitize_finite(var_99_pct, 1.0),
            cvar_99_pct: sanitize_finite(cvar_99_pct, 1.2),
            max_safe_exposure_pct: sanitize_finite(max_safe_exposure_pct, 25.0),
        }
    }

    pub fn analyze_pair(name: &str, y_prices: &[f64], x_prices: &[f64]) -> PairCointegration {
        let min_len = y_prices.len().min(x_prices.len());
        let y_raw = &y_prices[y_prices.len() - min_len..];
        let x_raw = &x_prices[x_prices.len() - min_len..];
        let mut ly = Vec::with_capacity(min_len);
        let mut lx = Vec::with_capacity(min_len);
        for (&yp, &xp) in y_raw.iter().zip(x_raw.iter()) {
            if yp.is_finite() && xp.is_finite() && yp > 0.0 && xp > 0.0 {
                ly.push(yp.ln());
                lx.push(xp.ln());
            }
        }
        let len = ly.len();
        if len < 30 {
            return PairCointegration {
                pair_name: name.to_string(),
                hedge_ratio_beta: 1.0,
                spread_z_score: 0.0,
                adf_t_stat: 0.0,
                is_cointegrated: false,
                ou_half_life_bars: 0.0,
                z_history: Vec::new(),
            };
        }

        let n = len as f64;
        let mx = lx.iter().sum::<f64>() / n;
        let my = ly.iter().sum::<f64>() / n;
        let mut sxx = 0.0;
        let mut sxy = 0.0;
        for i in 0..len {
            sxx += (lx[i] - mx).powi(2);
            sxy += (lx[i] - mx) * (ly[i] - my);
        }
        let beta = if sxx > 1e-14 { sxy / sxx } else { 1.0 };
        let alpha = my - beta * mx;

        let spread: Vec<f64> = (0..len).map(|i| ly[i] - (alpha + beta * lx[i])).collect();
        let s_mean = spread.iter().sum::<f64>() / n;
        let s_std = (spread.iter().map(|&s| (s - s_mean).powi(2)).sum::<f64>() / n)
            .sqrt()
            .max(1e-9);

        let z_history: Vec<f64> = spread
            .iter()
            .skip(len.saturating_sub(80))
            .map(|&s| sanitize_finite(((s - s_mean) / s_std).clamp(-5.0, 5.0), 0.0))
            .collect();
        let spread_z_score = *z_history.last().unwrap_or(&0.0);

        // Engle-Granger ADF(0) regression: dS_t = gamma * S_{t-1} + eps_t
        let mut sum_x2 = 0.0;
        let mut sum_xy = 0.0;
        let mut dy = Vec::with_capacity(len - 1);
        for i in 1..len {
            let d = spread[i] - spread[i - 1];
            let prev = spread[i - 1] - s_mean;
            dy.push((prev, d));
            sum_x2 += prev * prev;
            sum_xy += prev * d;
        }
        let gamma = if sum_x2 > 1e-14 { sum_xy / sum_x2 } else { 0.0 };
        let rss: f64 = dy.iter().map(|&(p, d)| (d - gamma * p).powi(2)).sum();
        let se_gamma = ((rss / ((len - 2).max(1) as f64)) / sum_x2.max(1e-14)).sqrt();
        let adf_t_stat = if se_gamma > 1e-12 {
            (gamma / se_gamma).clamp(-20.0, 5.0)
        } else {
            0.0
        };
        // Engle-Granger 5% critical value for 2-variable cointegration with constant (-3.34)
        let is_cointegrated = adf_t_stat < -3.34;
        // Exact discrete AR(1) Ornstein-Uhlenbeck half-life: -ln(2) / ln(1 + gamma)
        let ou_half_life_bars = if gamma < -1e-4 {
            let phi = (1.0 + gamma).clamp(1e-6, 0.9999);
            (-2.0_f64.ln() / phi.ln()).clamp(1.0, 500.0)
        } else {
            500.0
        };

        PairCointegration {
            pair_name: name.to_string(),
            hedge_ratio_beta: sanitize_finite(beta, 1.0),
            spread_z_score: sanitize_finite(spread_z_score, 0.0),
            adf_t_stat: sanitize_finite(adf_t_stat, 0.0),
            is_cointegrated,
            ou_half_life_bars: sanitize_finite(ou_half_life_bars, 500.0),
            z_history,
        }
    }

    fn align_pair_by_open_time(
        y_map: &BTreeMap<u64, f64>,
        x_map: &BTreeMap<u64, f64>,
    ) -> (Vec<f64>, Vec<f64>) {
        let mut y_out = Vec::with_capacity(y_map.len().min(x_map.len()));
        let mut x_out = Vec::with_capacity(y_map.len().min(x_map.len()));
        for (ts, &yp) in y_map {
            if let Some(&xp) = x_map.get(ts) {
                y_out.push(yp);
                x_out.push(xp);
            }
        }
        (y_out, x_out)
    }

    pub fn compute_cross_asset(all_candles: &[&[Candle]; 4]) -> CrossAssetMetrics {
        // Index valid positive closes by exact open_time so misaligned/gapped feeds never correlate shifted bars
        let maps: Vec<BTreeMap<u64, f64>> = all_candles
            .iter()
            .map(|cs| {
                let mut m = BTreeMap::new();
                for c in *cs {
                    if c.close.is_finite() && c.close > 0.0 {
                        m.insert(c.open_time, c.close);
                    }
                }
                m
            })
            .collect();

        let (eth_for_btc, btc_for_eth) = Self::align_pair_by_open_time(&maps[1], &maps[0]);
        let (sol_for_btc, btc_for_sol) = Self::align_pair_by_open_time(&maps[2], &maps[0]);
        let (sol_for_eth, eth_for_sol) = Self::align_pair_by_open_time(&maps[2], &maps[1]);
        let (bnb_for_btc, btc_for_bnb) = Self::align_pair_by_open_time(&maps[3], &maps[0]);

        let pairs = vec![
            Self::analyze_pair("ETH/BTC", &eth_for_btc, &btc_for_eth),
            Self::analyze_pair("SOL/BTC", &sol_for_btc, &btc_for_sol),
            Self::analyze_pair("SOL/ETH", &sol_for_eth, &eth_for_sol),
            Self::analyze_pair("BNB/BTC", &bnb_for_btc, &btc_for_bnb),
        ];

        // 4x4 Rolling Return Correlation Matrix aligned by identical open_time
        let mut corr = vec![vec![1.0_f64; 4]; 4];
        for i in 0..4 {
            for j in (i + 1)..4 {
                let (pi, pj) = Self::align_pair_by_open_time(&maps[i], &maps[j]);
                let mut a = Vec::with_capacity(pi.len().saturating_sub(1));
                let mut b = Vec::with_capacity(pj.len().saturating_sub(1));
                for (wi, wj) in pi.windows(2).zip(pj.windows(2)) {
                    if wi[0] > 0.0 && wi[1] > 0.0 && wj[0] > 0.0 && wj[1] > 0.0 {
                        let ri = (wi[1] / wi[0]).ln();
                        let rj = (wj[1] / wj[0]).ln();
                        if ri.is_finite() && rj.is_finite() {
                            a.push(ri);
                            b.push(rj);
                        }
                    }
                }
                let len = a.len();
                let c_val = if len >= 10 {
                    let ma = a.iter().sum::<f64>() / len as f64;
                    let mb = b.iter().sum::<f64>() / len as f64;
                    let mut sab = 0.0;
                    let mut saa = 0.0;
                    let mut sbb = 0.0;
                    for k in 0..len {
                        let da = a[k] - ma;
                        let db = b[k] - mb;
                        sab += da * db;
                        saa += da * da;
                        sbb += db * db;
                    }
                    let denom = (saa * sbb).sqrt();
                    if denom > 1e-14 {
                        (sab / denom).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                corr[i][j] = sanitize_finite(c_val, 0.0);
                corr[j][i] = corr[i][j];
            }
        }

        CrossAssetMetrics {
            pairs,
            correlation_symbols: SymbolId::ALL.iter().map(|s| s.short_name().to_string()).collect(),
            correlation_matrix: corr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cointegration_and_cvar_invariant() {
        // Synthetic cointegrated pair: x = random walk, y = 2.0 * x + mean-reverting noise
        let mut x = Vec::with_capacity(120);
        let mut y = Vec::with_capacity(120);
        let mut xv = 100.0_f64;
        let mut eps = 0.0_f64;
        for i in 0..120 {
            xv *= 1.0 + if i % 3 == 0 { 0.004 } else { -0.0015 };
            eps = 0.4 * eps + if i % 2 == 0 { 0.005 } else { -0.005 };
            x.push(xv);
            y.push((2.0 * xv.ln() + eps).exp());
        }
        let pair = CrossRiskEngine::analyze_pair("TEST/BTC", &y, &x);
        assert!(
            pair.adf_t_stat < -2.86,
            "Expected cointegrated ADF < -2.86, got {}",
            pair.adf_t_stat
        );
        assert!(pair.is_cointegrated);
        assert!(pair.ou_half_life_bars < 20.0);

        // Tail risk CVaR >= VaR invariant
        let candles: Vec<Candle> = x
            .iter()
            .enumerate()
            .map(|(i, &p)| Candle {
                open_time: i as u64 * 60_000,
                open: p,
                high: p * 1.005,
                low: p * 0.995,
                close: p,
                volume: 10.0,
            })
            .collect();
        let tr = CrossRiskEngine::compute_tail_risk(&candles);
        assert!(tr.cvar_99_pct >= tr.var_99_pct);
        assert!(tr.var_99_pct >= tr.var_95_pct);
    }

    #[test]
    fn test_cross_asset_aligns_by_open_time_not_array_index() {
        // Asset A has timestamps 0..60 min; Asset B starts at 5 min with identical returns on matching open_time.
        // Without open_time alignment, correlation drops sharply because indices are shifted by 5 bars!
        let mut c0 = Vec::with_capacity(60);
        let mut c1 = Vec::with_capacity(55);
        let mut p = 100.0_f64;
        for i in 0..60u64 {
            let r = match i % 5 {
                0 => 0.012,
                1 => -0.009,
                2 => 0.007,
                3 => -0.011,
                _ => 0.004,
            };
            p *= 1.0 + r;
            let candle = Candle {
                open_time: i * 60_000,
                open: p,
                high: p * 1.001,
                low: p * 0.999,
                close: p,
                volume: 10.0,
            };
            c0.push(candle);
            if i >= 5 {
                c1.push(Candle {
                    close: p * 2.0,
                    open: p * 2.0,
                    high: p * 2.002,
                    low: p * 1.998,
                    ..candle
                });
            }
        }
        let cross = CrossRiskEngine::compute_cross_asset(&[&c0, &c1, &c0, &c0]);
        assert!(
            cross.correlation_matrix[0][1] > 0.999,
            "Expected aligned correlation ~1.0, got {}",
            cross.correlation_matrix[0][1]
        );
    }
}
