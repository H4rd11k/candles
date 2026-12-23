use std::collections::VecDeque;
use std::f64::consts::PI;

use crate::types::{sanitize_finite, Candle, FftBin, GarchConePoint, HmmState, RegimeMetrics};

const MAX_CANDLES: usize = 256;

#[derive(Debug, Clone)]
pub struct RegimeEngine {
    candles: VecDeque<Candle>,
    hmm_log_probs: [f64; 3], // log-posterior for [LowVolRange, DirectionalTrend, HighVolPanic]
}

impl Default for RegimeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RegimeEngine {
    pub fn new() -> Self {
        Self {
            candles: VecDeque::with_capacity(MAX_CANDLES),
            hmm_log_probs: [(1.0_f64 / 3.0).ln(); 3],
        }
    }

    pub fn candles(&self) -> &VecDeque<Candle> {
        &self.candles
    }

    pub fn reset(&mut self) {
        self.candles.clear();
        self.hmm_log_probs = [(1.0_f64 / 3.0).ln(); 3];
    }

    fn is_valid_candle(c: &Candle) -> bool {
        c.open.is_finite()
            && c.high.is_finite()
            && c.low.is_finite()
            && c.close.is_finite()
            && c.volume.is_finite()
            && c.open > 0.0
            && c.high > 0.0
            && c.low > 0.0
            && c.close > 0.0
            && c.high >= c.low
            && c.volume >= 0.0
    }

    pub fn push_candle(&mut self, candle: Candle) {
        if !Self::is_valid_candle(&candle) {
            return;
        }
        if let Some(last) = self.candles.back_mut() {
            if candle.open_time < last.open_time {
                return; // ignore out-of-order candle
            }
            if last.open_time == candle.open_time {
                *last = candle;
                return;
            }
        }
        self.candles.push_back(candle);
        while self.candles.len() > MAX_CANDLES {
            self.candles.pop_front();
        }
        // Step HMM ONLY on the just-completed previous candle (candles[n-3] -> candles[n-2]),
        // never permanently baking an incomplete 1-tick newly opened minute into hmm_log_probs.
        self.step_hmm_on_completed();
    }

    pub fn update_live_tick(&mut self, price: f64, qty: f64, timestamp_ms: u64) {
        if !price.is_finite() || price <= 0.0 || !qty.is_finite() || qty < 0.0 {
            return;
        }
        let minute_open = (timestamp_ms / 60_000) * 60_000;
        if let Some(last) = self.candles.back_mut() {
            if minute_open < last.open_time {
                return; // ignore out-of-order tick
            }
            if last.open_time == minute_open {
                last.high = last.high.max(price);
                last.low = last.low.min(price);
                last.close = price;
                last.volume += qty;
                return;
            }
        }
        self.push_candle(Candle {
            open_time: minute_open,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: qty,
        });
    }

    fn log_returns(&self) -> Vec<f64> {
        let mut rets = Vec::with_capacity(self.candles.len());
        let slice: Vec<&Candle> = self.candles.iter().collect();
        for w in slice.windows(2) {
            if w[0].close > 0.0 && w[1].close > 0.0 {
                rets.push((w[1].close / w[0].close).ln());
            }
        }
        rets
    }

    fn evaluate_hmm_step(&self, base_log_probs: [f64; 3], prev: &Candle, curr: &Candle) -> [f64; 3] {
        let uniform = [(1.0_f64 / 3.0).ln(); 3];
        let safe_base = if base_log_probs.iter().all(|v| v.is_finite()) {
            base_log_probs
        } else {
            uniform
        };
        if !prev.close.is_finite()
            || !curr.close.is_finite()
            || !curr.high.is_finite()
            || !curr.low.is_finite()
            || prev.close <= 0.0
            || curr.close <= 0.0
            || curr.low <= 0.0
            || curr.high < curr.low
        {
            return safe_base;
        }
        let ret = (curr.close / prev.close).ln().abs();
        let hl = (curr.high / curr.low).ln().max(1e-6);
        if !ret.is_finite() || !hl.is_finite() {
            return safe_base;
        }

        // Transition matrix A (sticky but responsive to true volatility shocks)
        let trans: [[f64; 3]; 3] = [
            [0.88, 0.09, 0.03],
            [0.09, 0.84, 0.07],
            [0.05, 0.13, 0.82],
        ];

        // Asset-adaptive baseline volatility over recent candles so BTC & SOL are classified fairly
        let mut abs_rets: Vec<f64> = self
            .candles
            .iter()
            .collect::<Vec<_>>()
            .windows(2)
            .filter_map(|w| {
                if w[0].close > 0.0 && w[1].close > 0.0 {
                    let r = (w[1].close / w[0].close).ln().abs();
                    if r.is_finite() {
                        Some(r)
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        let base_vol = if abs_rets.len() >= 10 {
            abs_rets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median = abs_rets[abs_rets.len() / 2];
            median.clamp(0.00035, 0.003)
        } else {
            0.0007
        };

        // Emission Gaussian log-likelihoods scaled to asset baseline volatility
        let means_ret = [0.55 * base_vol, 2.0 * base_vol, 4.5 * base_vol];
        let stds_ret = [0.65 * base_vol, 1.35 * base_vol, 2.8 * base_vol];
        let means_hl = [1.10 * base_vol, 3.0 * base_vol, 6.8 * base_vol];
        let stds_hl = [0.95 * base_vol, 2.0 * base_vol, 3.8 * base_vol];

        let mut next_log = [0.0_f64; 3];
        for j in 0..3 {
            let mut max_prev = f64::NEG_INFINITY;
            let mut terms = [0.0_f64; 3];
            for i in 0..3 {
                let v = safe_base[i] + trans[i][j].ln();
                terms[i] = v;
                if v > max_prev {
                    max_prev = v;
                }
            }
            let sum_exp: f64 = terms.iter().map(|&v| (v - max_prev).exp()).sum();
            let log_prior = max_prev + sum_exp.ln();

            let zr = (ret - means_ret[j]) / stds_ret[j];
            let zh = (hl - means_hl[j]) / stds_hl[j];
            let emit = -0.5 * (zr * zr + zh * zh) - (stds_ret[j] * stds_hl[j]).ln();
            next_log[j] = log_prior + emit;
        }

        // Normalize in log-space with full NaN/Inf guard
        if !next_log.iter().all(|v| v.is_finite()) {
            return uniform;
        }
        let max_l = next_log.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let sum_e: f64 = next_log.iter().map(|&v| (v - max_l).exp()).sum();
        let norm = max_l + sum_e.ln();
        if !norm.is_finite() {
            return uniform;
        }
        let mut out = [0.0_f64; 3];
        for j in 0..3 {
            let v = (next_log[j] - norm).max(-30.0);
            out[j] = if v.is_finite() { v } else { uniform[j] };
        }
        out
    }

    fn step_hmm_on_completed(&mut self) {
        if self.candles.len() < 3 {
            return;
        }
        let n = self.candles.len();
        let prev = self.candles[n - 3];
        let completed = self.candles[n - 2];
        let updated = self.evaluate_hmm_step(self.hmm_log_probs, &prev, &completed);
        if updated.iter().all(|v| v.is_finite()) {
            self.hmm_log_probs = updated;
        }
    }

    fn yang_zhang_vol(&self) -> f64 {
        let n = self.candles.len();
        if n < 10 {
            return 0.0;
        }
        let slice: Vec<&Candle> = self.candles.iter().collect();
        let mut o_rets = Vec::with_capacity(n - 1);
        let mut c_rets = Vec::with_capacity(n - 1);
        let mut rs_terms = Vec::with_capacity(n - 1);

        for w in slice.windows(2) {
            let prev = w[0];
            let cur = w[1];
            if prev.close <= 0.0 || cur.open <= 0.0 || cur.low <= 0.0 || cur.close <= 0.0 {
                continue;
            }
            let o = (cur.open / prev.close).ln();
            let c = (cur.close / cur.open).ln();
            let u = (cur.high / cur.open).ln();
            let d = (cur.low / cur.open).ln();
            let rs = u * (u - c) + d * (d - c);
            o_rets.push(o);
            c_rets.push(c);
            rs_terms.push(rs);
        }
        let m = o_rets.len();
        if m < 5 {
            return 0.0;
        }
        let mf = m as f64;
        let mean_o = o_rets.iter().sum::<f64>() / mf;
        let mean_c = c_rets.iter().sum::<f64>() / mf;
        let var_o = o_rets.iter().map(|&x| (x - mean_o).powi(2)).sum::<f64>() / (mf - 1.0);
        let var_c = c_rets.iter().map(|&x| (x - mean_c).powi(2)).sum::<f64>() / (mf - 1.0);
        let var_rs = rs_terms.iter().sum::<f64>() / mf;
        let k = 0.34 / (1.34 + (mf + 1.0) / (mf - 1.0));
        let yz_var = (var_o + k * var_c + (1.0 - k) * var_rs).max(0.0);
        // Annualized from 1-min bars (525,600 mins/yr)
        yz_var.sqrt() * (525_600.0_f64).sqrt() * 100.0
    }

    fn garman_klass_vol(&self) -> f64 {
        let n = self.candles.len();
        if n < 5 {
            return 0.0;
        }
        let mut sum = 0.0;
        let mut count = 0.0;
        for c in &self.candles {
            if c.open <= 0.0 || c.low <= 0.0 || c.close <= 0.0 {
                continue;
            }
            let hl = (c.high / c.low).ln();
            let co = (c.close / c.open).ln();
            sum += 0.5 * hl * hl - (2.0 * 2.0_f64.ln() - 1.0) * co * co;
            count += 1.0;
        }
        if count < 2.0 {
            return 0.0;
        }
        (sum / count).max(0.0).sqrt() * (525_600.0_f64).sqrt() * 100.0
    }

    fn garch_11(&self, rets: &[f64]) -> (f64, f64, f64, Vec<GarchConePoint>) {
        let spot = self.candles.back().map(|c| c.close).unwrap_or(0.0);
        if rets.len() < 20 || spot <= 0.0 {
            return (0.0, 0.08, 0.88, Vec::new());
        }
        let mean = rets.iter().sum::<f64>() / rets.len() as f64;
        let uncond_var = (rets.iter().map(|&r| (r - mean).powi(2)).sum::<f64>() / rets.len() as f64).max(1e-10);

        let mut best_ll = f64::NEG_INFINITY;
        let mut best_a = 0.08;
        let mut best_b = 0.88;
        let mut best_h = uncond_var;

        for &a in &[0.04, 0.07, 0.10, 0.14] {
            for &b in &[0.80, 0.85, 0.88, 0.91] {
                if a + b >= 0.985 {
                    continue;
                }
                let omega = uncond_var * (1.0 - a - b);
                let mut h = uncond_var;
                let mut ll = 0.0;
                for &r in rets {
                    let e = r - mean;
                    h = (omega + a * e * e + b * h).max(1e-12);
                    ll += -0.5 * (h.ln() + (e * e) / h);
                }
                if ll > best_ll {
                    best_ll = ll;
                    best_a = a;
                    best_b = b;
                    best_h = h;
                }
            }
        }

        let omega = uncond_var * (1.0 - best_a - best_b);
        let mut cone = Vec::with_capacity(20);
        let mut cum_var = 0.0;
        let mut h_step = best_h;
        for step in 1..=20 {
            h_step = sanitize_finite(omega + (best_a + best_b) * h_step, uncond_var).max(0.0);
            cum_var = sanitize_finite(cum_var + h_step, 0.0).max(0.0);
            let sig = sanitize_finite(cum_var.sqrt(), 0.0).min(5.0);
            cone.push(GarchConePoint {
                step,
                upper_1s: sanitize_finite(spot * sig.exp(), spot),
                lower_1s: sanitize_finite(spot * (-sig).exp(), spot),
                upper_2s: sanitize_finite(spot * (2.0 * sig).exp(), spot),
                lower_2s: sanitize_finite(spot * (-2.0 * sig).exp(), spot),
                sigma_pct: sanitize_finite(sig * 100.0, 0.0),
            });
        }

        let garch_ann_pct = sanitize_finite(best_h.max(0.0).sqrt() * (525_600.0_f64).sqrt() * 100.0, 0.0);
        (garch_ann_pct, best_a, best_b, cone)
    }

    pub fn compute_hurst_rs(rets: &[f64]) -> f64 {
        if rets.len() < 32 {
            return 0.5;
        }
        let scales = [8usize, 16, 32, 64, 100];
        let mut log_n = Vec::new();
        let mut log_rs = Vec::new();

        for &s in &scales {
            if s > rets.len() {
                continue;
            }
            let num_blocks = rets.len() / s;
            if num_blocks == 0 {
                continue;
            }
            let mut rs_sum = 0.0;
            let mut valid_blocks = 0;
            for b in 0..num_blocks {
                let block = &rets[b * s..(b + 1) * s];
                let mean = block.iter().sum::<f64>() / s as f64;
                let mut cum = 0.0;
                let mut min_c = 0.0_f64;
                let mut max_c = 0.0_f64;
                let mut var = 0.0;
                for &x in block {
                    let d = x - mean;
                    cum += d;
                    if cum < min_c {
                        min_c = cum;
                    }
                    if cum > max_c {
                        max_c = cum;
                    }
                    var += d * d;
                }
                let std = (var / s as f64).sqrt();
                if std > 1e-12 {
                    rs_sum += (max_c - min_c) / std;
                    valid_blocks += 1;
                }
            }
            if valid_blocks > 0 {
                let avg_rs = rs_sum / valid_blocks as f64;
                if avg_rs > 0.0 {
                    log_n.push((s as f64).ln());
                    log_rs.push(avg_rs.ln());
                }
            }
        }

        if log_n.len() < 2 {
            return 0.5;
        }
        let k = log_n.len() as f64;
        let mx = log_n.iter().sum::<f64>() / k;
        let my = log_rs.iter().sum::<f64>() / k;
        let mut num = 0.0;
        let mut den = 0.0;
        for i in 0..log_n.len() {
            num += (log_n[i] - mx) * (log_rs[i] - my);
            den += (log_n[i] - mx).powi(2);
        }
        if den <= 1e-12 {
            0.5
        } else {
            (num / den).clamp(0.05, 0.95)
        }
    }

    fn variance_ratio(rets: &[f64], q: usize) -> f64 {
        if rets.len() < q * 4 {
            return 1.0;
        }
        let mean = rets.iter().sum::<f64>() / rets.len() as f64;
        let var_1 = rets.iter().map(|&r| (r - mean).powi(2)).sum::<f64>() / rets.len() as f64;
        if var_1 <= 1e-14 {
            return 1.0;
        }
        let mut sum_q = 0.0;
        let count_q = rets.len() - q + 1;
        for i in 0..count_q {
            let rq: f64 = rets[i..i + q].iter().sum();
            sum_q += (rq - (q as f64) * mean).powi(2);
        }
        let var_q = sum_q / (count_q as f64 * q as f64);
        (var_q / var_1).clamp(0.1, 4.0)
    }

    pub fn compute_fft_spectrum(series: &[f64]) -> (f64, f64, Vec<FftBin>) {
        let n = 128usize;
        if series.len() < 16 {
            return (1.0, 0.0, Vec::new());
        }
        let mut real = vec![0.0_f64; n];
        let mut imag = vec![0.0_f64; n];
        let take = series.len().min(n);
        let slice = &series[series.len() - take..];
        let clean: Vec<f64> = slice.iter().map(|&v| sanitize_finite(v, 0.0)).collect();
        let mean = clean.iter().sum::<f64>() / take as f64;
        for i in 0..take {
            let hann = 0.5 * (1.0 - (2.0 * PI * i as f64 / (take - 1).max(1) as f64).cos());
            real[n - take + i] = sanitize_finite((clean[i] - mean) * hann, 0.0);
        }

        // Bit-reversal permutation
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                real.swap(i, j);
                imag.swap(i, j);
            }
        }

        // Cooley-Tukey Radix-2 FFT
        let mut len = 2usize;
        while len <= n {
            let ang = -2.0 * PI / (len as f64);
            let wlen_r = ang.cos();
            let wlen_i = ang.sin();
            for i in (0..n).step_by(len) {
                let mut wr = 1.0_f64;
                let mut wi = 0.0_f64;
                for k in 0..(len / 2) {
                    let ur = real[i + k];
                    let ui = imag[i + k];
                    let vr = real[i + k + len / 2] * wr - imag[i + k + len / 2] * wi;
                    let vi = real[i + k + len / 2] * wi + imag[i + k + len / 2] * wr;
                    real[i + k] = ur + vr;
                    imag[i + k] = ui + vi;
                    real[i + k + len / 2] = ur - vr;
                    imag[i + k + len / 2] = ui - vi;
                    let next_wr = wr * wlen_r - wi * wlen_i;
                    wi = wr * wlen_i + wi * wlen_r;
                    wr = next_wr;
                }
            }
            len <<= 1;
        }

        let half = n / 2;
        let mut powers = Vec::with_capacity(half - 1);
        let mut total_power = 0.0;
        let mut max_power = 0.0;
        let mut dom_k = 1usize;

        for k in 1..half {
            let p = real[k] * real[k] + imag[k] * imag[k];
            total_power += p;
            if p > max_power {
                max_power = p;
                dom_k = k;
            }
            powers.push((k, p));
        }

        if !total_power.is_finite() || total_power <= 1e-18 {
            return (1.0, 0.0, Vec::new());
        }

        let mut entropy = 0.0;
        let mut bins = Vec::with_capacity(24);
        for &(k, p) in powers.iter().take(24) {
            bins.push(FftBin {
                period_bars: sanitize_finite((n as f64) / (k as f64), 0.0),
                power: sanitize_finite(p / total_power, 0.0).clamp(0.0, 1.0),
            });
        }
        for &(_, p) in &powers {
            let prob = p / total_power;
            if prob > 1e-15 {
                entropy -= prob * prob.ln();
            }
        }
        let max_ent = (powers.len() as f64).ln().max(1.0);
        let spectral_entropy = (entropy / max_ent).clamp(0.0, 1.0);
        let dominant_cycle_bars = (n as f64) / (dom_k as f64);

        (spectral_entropy, dominant_cycle_bars, bins)
    }

    fn permutation_entropy(series: &[f64]) -> f64 {
        let d = 4usize;
        if series.len() < d + 4 {
            return 1.0;
        }
        let mut counts = [0usize; 24];
        let mut total = 0usize;
        for w in series.windows(d) {
            let mut idx = [0usize, 1, 2, 3];
            idx.sort_by(|&a, &b| w[a].partial_cmp(&w[b]).unwrap_or(std::cmp::Ordering::Equal));
            // Lehmer code for 4 elements -> 0..23
            let mut code = 0usize;
            let mut avail = [0usize, 1, 2, 3];
            let fact = [6usize, 2, 1, 1];
            for pos in 0..4 {
                let mut rank = 0usize;
                for j in 0..(4 - pos) {
                    if avail[j] == idx[pos] {
                        rank = j;
                        for k in j..(3 - pos) {
                            avail[k] = avail[k + 1];
                        }
                        break;
                    }
                }
                code += rank * fact[pos];
            }
            counts[code.min(23)] += 1;
            total += 1;
        }
        if total == 0 {
            return 1.0;
        }
        let mut ent = 0.0;
        for &c in &counts {
            if c > 0 {
                let p = c as f64 / total as f64;
                ent -= p * p.ln();
            }
        }
        (ent / (24.0_f64).ln()).clamp(0.0, 1.0)
    }

    pub fn metrics(&self) -> RegimeMetrics {
        let rets = self.log_returns();
        let yang_zhang_vol_pct = self.yang_zhang_vol();
        let garman_klass_vol_pct = self.garman_klass_vol();
        let (garch_sigma_pct, garch_alpha, garch_beta, garch_cone) = self.garch_11(&rets);
        let hurst_rs = Self::compute_hurst_rs(&rets);
        let variance_ratio_5 = Self::variance_ratio(&rets, 5);

        // Non-mutating live intra-minute HMM lookahead on the currently forming candle
        let effective_log_probs = if self.candles.len() >= 3 {
            let n = self.candles.len();
            self.evaluate_hmm_step(self.hmm_log_probs, &self.candles[n - 2], &self.candles[n - 1])
        } else {
            self.hmm_log_probs
        };

        let mut probs = [0.0_f64; 3];
        for i in 0..3 {
            probs[i] = sanitize_finite(effective_log_probs[i].exp(), 0.0).max(0.0);
        }
        let sum_p: f64 = probs.iter().sum();
        if sum_p.is_finite() && sum_p > 0.0 {
            for p in &mut probs {
                *p = sanitize_finite(*p / sum_p, 1.0 / 3.0);
            }
        } else {
            probs = [1.0 / 3.0; 3];
        }

        let hmm_state = if probs[2] >= probs[0] && probs[2] >= probs[1] {
            HmmState::HighVolPanic
        } else if probs[1] >= probs[0] {
            HmmState::DirectionalTrend
        } else {
            HmmState::LowVolRange
        };

        let closes: Vec<f64> = self.candles.iter().map(|c| c.close).collect();
        let (spectral_entropy, dominant_cycle_bars, fft_bins) = Self::compute_fft_spectrum(&closes);
        let permutation_entropy = Self::permutation_entropy(&closes);
        let (vwap, vwap_upper_1s, vwap_lower_1s, vwap_z_score, vwap_series) =
            self.compute_vwap_bands();

        RegimeMetrics {
            yang_zhang_vol_pct: sanitize_finite(yang_zhang_vol_pct, 0.0),
            garman_klass_vol_pct: sanitize_finite(garman_klass_vol_pct, 0.0),
            garch_sigma_pct: sanitize_finite(garch_sigma_pct, 0.0),
            garch_alpha: sanitize_finite(garch_alpha, 0.08),
            garch_beta: sanitize_finite(garch_beta, 0.88),
            garch_cone,
            hurst_rs: sanitize_finite(hurst_rs, 0.5),
            variance_ratio_5: sanitize_finite(variance_ratio_5, 1.0),
            hmm_state,
            hmm_probs: probs,
            spectral_entropy: sanitize_finite(spectral_entropy, 1.0),
            dominant_cycle_bars: sanitize_finite(dominant_cycle_bars, 0.0),
            permutation_entropy: sanitize_finite(permutation_entropy, 1.0),
            fft_bins,
            vwap: sanitize_finite(vwap, 0.0),
            vwap_upper_1s: sanitize_finite(vwap_upper_1s, 0.0),
            vwap_lower_1s: sanitize_finite(vwap_lower_1s, 0.0),
            vwap_z_score: sanitize_finite(vwap_z_score, 0.0),
            vwap_series,
        }
    }

    fn compute_vwap_bands(&self) -> (f64, f64, f64, f64, Vec<f64>) {
        if self.candles.is_empty() {
            return (0.0, 0.0, 0.0, 0.0, Vec::new());
        }
        // Numerically stable West/Welford weighted online variance (avoids catastrophic cancellation on BTC)
        let mut cum_v = 0.0_f64;
        let mut mean = 0.0_f64;
        let mut m2 = 0.0_f64;
        let mut series = Vec::with_capacity(self.candles.len());
        let mut last_close = 0.0_f64;

        for c in &self.candles {
            let typical = (c.high + c.low + c.close) / 3.0;
            let vol = c.volume.max(1e-9);
            let new_cum_v = cum_v + vol;
            let delta = typical - mean;
            mean += (vol / new_cum_v) * delta;
            let delta2 = typical - mean;
            m2 += vol * delta * delta2;
            cum_v = new_cum_v;
            series.push(sanitize_finite(mean, c.close));
            last_close = c.close;
        }

        let vwap = sanitize_finite(mean, last_close);
        let var = if cum_v > 1e-12 {
            (m2 / cum_v).max(0.0)
        } else {
            0.0
        };
        let std = sanitize_finite(var.sqrt(), 0.0);
        let vwap_z = if std > 1e-9 {
            ((last_close - vwap) / std).clamp(-5.0, 5.0)
        } else {
            0.0
        };
        (vwap, vwap + std, (vwap - std).max(0.0), vwap_z, series)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hurst_and_fft_and_hmm_invariants() {
        // 1. Mean-reverting Ornstein-Uhlenbeck returns -> H < 0.48
        let mut ou_rets = Vec::with_capacity(180);
        let mut x = 0.0_f64;
        for i in 0..180 {
            let shock = if i % 2 == 0 { 0.01 } else { -0.01 };
            x = -0.6 * x + shock;
            ou_rets.push(x);
        }
        let h_ou = RegimeEngine::compute_hurst_rs(&ou_rets);
        assert!(h_ou < 0.48, "Expected OU Hurst < 0.48, got {h_ou}");

        // 2. Persistent trending returns (AR(1) with phi = 0.85) -> H > 0.58
        let mut trend_rets = Vec::with_capacity(180);
        let mut tr = 0.0_f64;
        for i in 0..180 {
            let shock = if (i / 11) % 2 == 0 { 0.002 } else { -0.0015 };
            tr = 0.85 * tr + shock;
            trend_rets.push(tr);
        }
        let h_tr = RegimeEngine::compute_hurst_rs(&trend_rets);
        assert!(h_tr > 0.58, "Expected Trend Hurst > 0.58, got {h_tr}");

        // 3. FFT detects 16-bar sine wave
        let sine: Vec<f64> = (0..128)
            .map(|i| 100.0 + 5.0 * (2.0 * PI * i as f64 / 16.0).sin())
            .collect();
        let (_, dom_cycle, _) = RegimeEngine::compute_fft_spectrum(&sine);
        assert!(
            (dom_cycle - 16.0).abs() < 1.5,
            "Expected dominant cycle ~16, got {dom_cycle}"
        );

        // 4. HMM posterior sums to 1.0 and GARCH cone widens
        let mut eng = RegimeEngine::new();
        let mut p = 100.0;
        for i in 0..60 {
            let move_pct = if i < 45 { 0.0005 } else { 0.015 };
            let next_p = p * (1.0 + if i % 2 == 0 { move_pct } else { -move_pct * 0.5 });
            eng.push_candle(Candle {
                open_time: i * 60_000,
                open: p,
                high: p.max(next_p) * (1.0 + move_pct),
                low: p.min(next_p) * (1.0 - move_pct),
                close: next_p,
                volume: 100.0,
            });
            p = next_p;
        }
        let m = eng.metrics();
        let prob_sum: f64 = m.hmm_probs.iter().sum();
        assert!((prob_sum - 1.0).abs() < 1e-6);
        assert!(m.garch_cone.len() == 20);
        assert!(m.garch_cone[19].sigma_pct > m.garch_cone[0].sigma_pct);
    }

    #[test]
    fn test_regime_nan_ohlcv_out_of_order_and_welford_vwap_precision() {
        let mut eng = RegimeEngine::new();

        // Reject malformed OHLCV candles (NaN high, high < low, negative volume)
        eng.push_candle(Candle {
            open_time: 60_000,
            open: 100.0,
            high: f64::NAN,
            low: 99.0,
            close: 100.0,
            volume: 10.0,
        });
        eng.push_candle(Candle {
            open_time: 120_000,
            open: 100.0,
            high: 98.0,
            low: 101.0,
            close: 100.0,
            volume: 10.0,
        });
        eng.push_candle(Candle {
            open_time: 180_000,
            open: 100.0,
            high: 101.0,
            low: 99.0,
            close: 100.0,
            volume: -5.0,
        });
        assert!(eng.candles().is_empty());

        // High-magnitude price with tiny variance (catastrophic cancellation test for Welford VWAP)
        let base = 100_000_000.0_f64;
        for i in 0..40u64 {
            let offset = if i % 2 == 0 { 1.0 } else { -1.0 };
            let px = base + offset;
            eng.push_candle(Candle {
                open_time: (i + 1) * 60_000,
                open: px,
                high: px,
                low: px,
                close: px,
                volume: 10.0,
            });
        }
        let m = eng.metrics();
        // Exact std of alternating +/- 1.0 is 1.0
        assert!(
            ((m.vwap_upper_1s - m.vwap) - 1.0).abs() < 1e-6,
            "Welford VWAP std lost precision: {}",
            m.vwap_upper_1s - m.vwap
        );

        // Out-of-order live tick earlier than latest candle must be ignored
        let count_before = eng.candles().len();
        let last_close_before = eng.candles().back().unwrap().close;
        eng.update_live_tick(1.0, 100.0, 60_000);
        assert_eq!(eng.candles().len(), count_before);
        assert_eq!(eng.candles().back().unwrap().close, last_close_before);
    }
}
