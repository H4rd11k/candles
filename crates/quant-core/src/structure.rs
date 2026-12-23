//! Strictly Causal Price Structure Detector (`MODULE B — Part 2`).
//!
//! Computes three statistically measurable, zero-repainting microstructure phenomena:
//! 1. **Volatility Squeeze ("Tunnel")**: 20-bar Bollinger Band width vs 20-bar Wilder Keltner
//!    Channel width + 200-bar empirical GARCH volatility percentile rank.
//! 2. **Liquidity Sweep ("Hook")**: Confirmed 3+3 swing fractals with mandatory 3-bar causal lag
//!    (`t >= j + 3`), minimum penetration filter `max(2 bps, 0.15 * ATR_20)`, and either L2/flow
//!    absorption confirmation or a deterministic OHLCV wick+volume fallback.
//! 3. **Volume Profile Key Levels (`POC`, `VAH`, `VAL`)**: Fixed 64-bin session volume histogram
//!    with canonical Market Profile 2-bin expansion for the 70% Value Area.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::types::{sanitize_finite, Candle, StructureFeatures};

const BB_PERIOD: usize = 20;
const KC_PERIOD: usize = 20;
const GARCH_RANK_WINDOW: usize = 200;
const SWING_MIN_HISTORY: usize = 20;
const SWING_LOOKBACK_BARS: usize = 60;
const FRACTAL_WING: usize = 3;
const VP_WINDOW_BARS: usize = 240;
const VP_BINS: usize = 64;
const VOL_SHORT_BARS: usize = 5;
const VOL_LONG_BARS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SweepDirection {
    None,
    BullishSweep,
    BearishSweep,
}

/// Optional L2 / OrderFlow confirmation passed in live mode.
/// When `None` (Spot / DEX / OHLCV-only backtest), the detector uses a deterministic wick + volume fallback.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderFlowConfirmation {
    pub absorption_score: f64,
    pub cvd_divergence_score: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeProfileLevels {
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquiditySweepEvent {
    pub direction: SweepDirection,
    pub swept_level: f64,
    pub penetration_bps: f64,
    pub confirmed_by_flow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureMetrics {
    pub is_ready: bool,
    pub is_squeeze: bool,
    pub squeeze_intensity: f64,
    pub garch_pct_rank: f64,
    pub bb_width: f64,
    pub kc_width: f64,
    pub atr_20: f64,
    pub tunnel_upper: f64,
    pub tunnel_lower: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swing_high: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swing_low: Option<f64>,
    pub sweep: LiquiditySweepEvent,
    pub volume_profile: VolumeProfileLevels,
    pub features: StructureFeatures,
}

impl Default for StructureMetrics {
    fn default() -> Self {
        Self {
            is_ready: false,
            is_squeeze: false,
            squeeze_intensity: 0.0,
            garch_pct_rank: 1.0,
            bb_width: 0.0,
            kc_width: 0.0,
            atr_20: 0.0,
            tunnel_upper: 0.0,
            tunnel_lower: 0.0,
            swing_high: None,
            swing_low: None,
            sweep: LiquiditySweepEvent {
                direction: SweepDirection::None,
                swept_level: 0.0,
                penetration_bps: 0.0,
                confirmed_by_flow: false,
            },
            volume_profile: VolumeProfileLevels {
                poc: 0.0,
                vah: 0.0,
                val: 0.0,
            },
            features: StructureFeatures::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ConfirmedSwing {
    bar_idx: u64,
    price: f64,
}

/// Incremental, strictly causal price structure engine.
/// State advances only on closed candles so evaluation at bar `t` on prefix `0..=t`
/// is bit-for-bit identical to bar `t` inside a longer history `0..=t+K`.
#[derive(Debug, Clone)]
pub struct StructureEngine {
    bar_count: u64,
    candles: VecDeque<Candle>,
    garch_history: VecDeque<f64>,
    ema_20: Option<f64>,
    atr_20: Option<f64>,
    tr_warmup_sum: f64,
    tr_warmup_count: usize,
    prev_close: Option<f64>,
    swing_highs: VecDeque<ConfirmedSwing>,
    swing_lows: VecDeque<ConfirmedSwing>,
    last_metrics: Option<StructureMetrics>,
}

impl Default for StructureEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl StructureEngine {
    pub fn new() -> Self {
        Self {
            bar_count: 0,
            candles: VecDeque::with_capacity(VP_WINDOW_BARS + 8),
            garch_history: VecDeque::with_capacity(GARCH_RANK_WINDOW + 4),
            ema_20: None,
            atr_20: None,
            tr_warmup_sum: 0.0,
            tr_warmup_count: 0,
            prev_close: None,
            swing_highs: VecDeque::with_capacity(32),
            swing_lows: VecDeque::with_capacity(32),
            last_metrics: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn last_metrics(&self) -> Option<&StructureMetrics> {
        self.last_metrics.as_ref()
    }

    /// Ingests one newly closed candle and returns strictly causal [`StructureMetrics`].
    pub fn push_candle(
        &mut self,
        candle: Candle,
        garch_sigma_pct: f64,
        horizon_sigma_bps: f64,
        flow_confirm: Option<OrderFlowConfirmation>,
    ) -> StructureMetrics {
        let close = sanitize_finite(candle.close, 0.0).max(0.0);
        let high = sanitize_finite(candle.high, close).max(close);
        let low = sanitize_finite(candle.low, close).min(close).max(0.0);
        let open = sanitize_finite(candle.open, close).clamp(low, high);
        let volume = sanitize_finite(candle.volume, 0.0).max(0.0);
        let clean = Candle {
            open_time: candle.open_time,
            open,
            high,
            low,
            close,
            volume,
        };

        let cur_idx = self.bar_count;
        self.bar_count = self.bar_count.saturating_add(1);

        // 1. Update EMA_20 and Wilder ATR_20
        let alpha_ema = 2.0 / (KC_PERIOD as f64 + 1.0);
        let ema_20 = match self.ema_20 {
            Some(prev) => prev + alpha_ema * (close - prev),
            None => close,
        };
        self.ema_20 = Some(ema_20);

        let tr = match self.prev_close {
            Some(pc) => (high - low).max((high - pc).abs()).max((low - pc).abs()),
            None => high - low,
        };
        self.prev_close = Some(close);

        let atr_20 = if let Some(prev_atr) = self.atr_20 {
            let next = (prev_atr * (KC_PERIOD as f64 - 1.0) + tr) / (KC_PERIOD as f64);
            self.atr_20 = Some(next);
            next
        } else {
            self.tr_warmup_sum += tr;
            self.tr_warmup_count += 1;
            if self.tr_warmup_count >= KC_PERIOD {
                let init_atr = self.tr_warmup_sum / (KC_PERIOD as f64);
                self.atr_20 = Some(init_atr);
                init_atr
            } else {
                self.tr_warmup_sum / (self.tr_warmup_count as f64)
            }
        };

        // 2. Append candle to rolling buffer
        if self.candles.len() >= VP_WINDOW_BARS {
            self.candles.pop_front();
        }
        self.candles.push_back(clean);

        // 3. Append GARCH volatility to 200-bar percentile window
        let garch_clean = sanitize_finite(garch_sigma_pct, 0.0).max(0.0);
        if self.garch_history.len() >= GARCH_RANK_WINDOW {
            self.garch_history.pop_front();
        }
        self.garch_history.push_back(garch_clean);

        // 4. Volatility Squeeze (Bollinger 20 vs Keltner 20 + 200-bar GARCH percentile)
        let (bb_upper, bb_lower, bb_width) = self.compute_bollinger_20(close);
        let kc_upper = ema_20 + 1.5 * atr_20;
        let kc_lower = ema_20 - 1.5 * atr_20;
        let kc_width = (kc_upper - kc_lower).max(0.0);

        let is_ready = self.garch_history.len() >= GARCH_RANK_WINDOW && self.candles.len() >= BB_PERIOD;
        let garch_pct_rank = if is_ready {
            let le_count = self
                .garch_history
                .iter()
                .filter(|&&v| v <= garch_clean + 1e-12)
                .count();
            (le_count as f64) / (self.garch_history.len() as f64)
        } else {
            1.0
        };

        let squeeze_intensity = if is_ready && kc_width > 1e-9 {
            sanitize_finite((kc_width - bb_width) / kc_width, 0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let is_squeeze = is_ready && (bb_width < kc_width) && (garch_pct_rank < 0.25);

        // 5. Causal 3+3 Swing Fractals (bar j = cur_idx - 3 is only confirmed at cur_idx)
        self.update_confirmed_fractals(cur_idx);
        let min_window_idx = cur_idx.saturating_sub(SWING_LOOKBACK_BARS as u64);
        while let Some(front) = self.swing_highs.front() {
            if front.bar_idx < min_window_idx {
                self.swing_highs.pop_front();
            } else {
                break;
            }
        }
        while let Some(front) = self.swing_lows.front() {
            if front.bar_idx < min_window_idx {
                self.swing_lows.pop_front();
            } else {
                break;
            }
        }

        let swing_high = if self.candles.len() >= SWING_MIN_HISTORY {
            self.swing_highs
                .iter()
                .map(|s| s.price)
                .reduce(f64::max)
        } else {
            None
        };
        let swing_low = if self.candles.len() >= SWING_MIN_HISTORY {
            self.swing_lows
                .iter()
                .map(|s| s.price)
                .reduce(f64::min)
        } else {
            None
        };

        // 6. Liquidity Sweep Detection (with L2 confirmation or OHLCV wick+volume fallback)
        let vol_ratio_5m_60m = self.compute_volume_ratio();
        let sweep = detect_liquidity_sweep(
            &clean,
            atr_20,
            swing_low,
            swing_high,
            flow_confirm,
            vol_ratio_5m_60m,
        );

        // 7. Volume Profile (64 bins, 70% Market Profile Value Area)
        let volume_profile = compute_volume_profile(&self.candles, close);

        // 8. Export stationary StructureFeatures for Module A
        let sweep_signal_raw = match sweep.direction {
            SweepDirection::BullishSweep => 1.0,
            SweepDirection::BearishSweep => -1.0,
            SweepDirection::None => 0.0,
        };
        let sigma_h_frac = (sanitize_finite(horizon_sigma_bps, 0.0) / 10_000.0).max(1e-4);
        let denom_poc = (sigma_h_frac * close).max(1e-9);
        let dist_to_poc_sigma_signed = if close > 0.0 {
            sanitize_finite((close - volume_profile.poc) / denom_poc, 0.0).clamp(-6.0, 6.0)
        } else {
            0.0
        };
        let va_span = volume_profile.vah - volume_profile.val;
        let va_position = if va_span > 1e-9 {
            sanitize_finite(2.0 * (close - volume_profile.val) / va_span - 1.0, 0.0)
                .clamp(-2.0, 2.0)
        } else {
            0.0
        };

        let metrics = StructureMetrics {
            is_ready,
            is_squeeze,
            squeeze_intensity,
            garch_pct_rank: sanitize_finite(garch_pct_rank, 1.0).clamp(0.0, 1.0),
            bb_width: sanitize_finite(bb_width, 0.0).max(0.0),
            kc_width: sanitize_finite(kc_width, 0.0).max(0.0),
            atr_20: sanitize_finite(atr_20, 0.0).max(0.0),
            tunnel_upper: sanitize_finite(bb_upper, close),
            tunnel_lower: sanitize_finite(bb_lower, close),
            swing_high,
            swing_low,
            sweep,
            volume_profile,
            features: StructureFeatures {
                squeeze_intensity,
                sweep_signal_raw,
                dist_to_poc_sigma_signed,
                va_position,
            },
        };
        self.last_metrics = Some(metrics.clone());
        metrics
    }

    fn compute_bollinger_20(&self, fallback_close: f64) -> (f64, f64, f64) {
        let len = self.candles.len();
        if len < BB_PERIOD {
            return (fallback_close, fallback_close, 0.0);
        }
        let start = len - BB_PERIOD;
        let mut sum = 0.0;
        for i in start..len {
            sum += self.candles[i].close;
        }
        let mean = sum / (BB_PERIOD as f64);
        let mut var = 0.0;
        for i in start..len {
            let d = self.candles[i].close - mean;
            var += d * d;
        }
        let std = (var / (BB_PERIOD as f64)).sqrt();
        let upper = mean + 2.0 * std;
        let lower = mean - 2.0 * std;
        (upper, lower, (upper - lower).max(0.0))
    }

    /// Evaluates whether bar `j = cur_idx - 3` is a confirmed 3+3 swing fractal.
    /// Never looks beyond `cur_idx`, guaranteeing zero repainting.
    fn update_confirmed_fractals(&mut self, cur_idx: u64) {
        let needed = 2 * FRACTAL_WING + 1; // 7 bars: [j-3, j-2, j-1, j, j+1, j+2, j+3]
        let len = self.candles.len();
        if len < needed || cur_idx < (2 * FRACTAL_WING as u64) {
            return;
        }
        let mid = len - 1 - FRACTAL_WING; // corresponds to bar_idx = cur_idx - 3
        let pivot_idx = cur_idx - (FRACTAL_WING as u64);

        let h_mid = self.candles[mid].high;
        let is_swing_high = (1..=FRACTAL_WING).all(|k| h_mid > self.candles[mid - k].high)
            && (1..=FRACTAL_WING).all(|k| h_mid >= self.candles[mid + k].high)
            && h_mid > self.candles[mid + FRACTAL_WING].high;
        if is_swing_high {
            self.swing_highs.push_back(ConfirmedSwing {
                bar_idx: pivot_idx,
                price: h_mid,
            });
        }

        let l_mid = self.candles[mid].low;
        let is_swing_low = (1..=FRACTAL_WING).all(|k| l_mid < self.candles[mid - k].low)
            && (1..=FRACTAL_WING).all(|k| l_mid <= self.candles[mid + k].low)
            && l_mid < self.candles[mid + FRACTAL_WING].low;
        if is_swing_low {
            self.swing_lows.push_back(ConfirmedSwing {
                bar_idx: pivot_idx,
                price: l_mid,
            });
        }
    }

    fn compute_volume_ratio(&self) -> f64 {
        let len = self.candles.len();
        if len == 0 {
            return 1.0;
        }
        let s_n = len.min(VOL_SHORT_BARS);
        let l_n = len.min(VOL_LONG_BARS);
        let s_avg = self.candles.iter().rev().take(s_n).map(|c| c.volume).sum::<f64>() / (s_n as f64);
        let l_avg = self.candles.iter().rev().take(l_n).map(|c| c.volume).sum::<f64>() / (l_n as f64);
        if l_avg > 1e-12 {
            sanitize_finite(s_avg / l_avg, 1.0)
        } else {
            1.0
        }
    }
}

fn detect_liquidity_sweep(
    candle: &Candle,
    atr_20: f64,
    swing_low: Option<f64>,
    swing_high: Option<f64>,
    flow_confirm: Option<OrderFlowConfirmation>,
    vol_ratio_5m_60m: f64,
) -> LiquiditySweepEvent {
    let body = (candle.close - candle.open).abs();
    let lower_wick = (candle.open.min(candle.close) - candle.low).max(0.0);
    let upper_wick = (candle.high - candle.open.max(candle.close)).max(0.0);

    let (flow_ok, has_flow) = match flow_confirm {
        Some(fc) => {
            let abs_sc = sanitize_finite(fc.absorption_score, 0.0);
            let cvd_div = sanitize_finite(fc.cvd_divergence_score, 0.0);
            (abs_sc > 0.45 || cvd_div > 0.35, true)
        }
        None => (false, false),
    };

    // Check Bullish Sweep below confirmed swing_low
    if let Some(sl) = swing_low {
        if sl > 0.0 && candle.close > sl {
            let min_pen = (sl * 2.0 / 10_000.0).max(0.15 * atr_20);
            let pen = sl - candle.low;
            if pen >= min_pen {
                let ohlcv_ok = !has_flow
                    && lower_wick >= 1.5 * body.max(1e-9)
                    && vol_ratio_5m_60m > 1.8;
                if flow_ok || ohlcv_ok {
                    return LiquiditySweepEvent {
                        direction: SweepDirection::BullishSweep,
                        swept_level: sl,
                        penetration_bps: sanitize_finite((pen / sl) * 10_000.0, 0.0),
                        confirmed_by_flow: flow_ok,
                    };
                }
            }
        }
    }

    // Check Bearish Sweep above confirmed swing_high
    if let Some(sh) = swing_high {
        if sh > 0.0 && candle.close < sh {
            let min_pen = (sh * 2.0 / 10_000.0).max(0.15 * atr_20);
            let pen = candle.high - sh;
            if pen >= min_pen {
                let ohlcv_ok = !has_flow
                    && upper_wick >= 1.5 * body.max(1e-9)
                    && vol_ratio_5m_60m > 1.8;
                if flow_ok || ohlcv_ok {
                    return LiquiditySweepEvent {
                        direction: SweepDirection::BearishSweep,
                        swept_level: sh,
                        penetration_bps: sanitize_finite((pen / sh) * 10_000.0, 0.0),
                        confirmed_by_flow: flow_ok,
                    };
                }
            }
        }
    }

    LiquiditySweepEvent {
        direction: SweepDirection::None,
        swept_level: 0.0,
        penetration_bps: 0.0,
        confirmed_by_flow: false,
    }
}

/// Computes fixed 64-bin Volume Profile (`POC`, `VAH`, `VAL`) using canonical 2-bin
/// Market Profile Value Area expansion up to 70% of total session volume.
fn compute_volume_profile(candles: &VecDeque<Candle>, fallback_price: f64) -> VolumeProfileLevels {
    if candles.is_empty() {
        return VolumeProfileLevels {
            poc: fallback_price,
            vah: fallback_price,
            val: fallback_price,
        };
    }

    let mut min_low = f64::INFINITY;
    let mut max_high = f64::NEG_INFINITY;
    let mut total_vol = 0.0_f64;
    for c in candles {
        min_low = min_low.min(c.low);
        max_high = max_high.max(c.high);
        total_vol += c.volume.max(0.0);
    }

    let span = max_high - min_low;
    if !span.is_finite() || span <= 1e-12 || total_vol <= 1e-12 {
        return VolumeProfileLevels {
            poc: fallback_price,
            vah: fallback_price,
            val: fallback_price,
        };
    }

    let mut bins = [0.0_f64; VP_BINS];
    let bin_width = span / (VP_BINS as f64);

    for c in candles {
        if c.volume <= 0.0 {
            continue;
        }
        let b_lo = (((c.low - min_low) / bin_width).floor() as isize).clamp(0, (VP_BINS - 1) as isize)
            as usize;
        let b_hi = (((c.high - min_low) / bin_width).floor() as isize)
            .clamp(0, (VP_BINS - 1) as isize) as usize;
        let (lo_i, hi_i) = if b_lo <= b_hi { (b_lo, b_hi) } else { (b_hi, b_lo) };
        let count = (hi_i - lo_i + 1) as f64;
        let share = c.volume / count;
        for b in &mut bins[lo_i..=hi_i] {
            *b += share;
        }
    }

    let mut max_bin_vol = -1.0_f64;
    for &vol in &bins {
        if vol > max_bin_vol {
            max_bin_vol = vol;
        }
    }
    // Break flat-plateau ties symmetrically by choosing the center bin of the max-volume plateau
    let tie_eps = (max_bin_vol * 1e-9).max(1e-12);
    let mut tie_sum = 0usize;
    let mut tie_cnt = 0usize;
    for (idx, &vol) in bins.iter().enumerate() {
        if (max_bin_vol - vol).abs() <= tie_eps {
            tie_sum += idx;
            tie_cnt += 1;
        }
    }
    let poc_idx = if tie_cnt > 0 { tie_sum / tie_cnt } else { 0 };

    // Canonical 2-bin Market Profile Value Area expansion until >= 70% of total volume
    let target_vol = 0.70 * total_vol;
    let mut va_lo = poc_idx;
    let mut va_hi = poc_idx;
    let mut acc_vol = bins[poc_idx];

    while acc_vol < target_vol && (va_lo > 0 || va_hi + 1 < VP_BINS) {
        let up_1 = if va_hi + 1 < VP_BINS { bins[va_hi + 1] } else { -1.0 };
        let up_2 = if va_hi + 2 < VP_BINS { bins[va_hi + 2] } else { 0.0 };
        let up_pair = if up_1 >= 0.0 { up_1 + up_2 } else { -1.0 };

        let dn_1 = if va_lo >= 1 { bins[va_lo - 1] } else { -1.0 };
        let dn_2 = if va_lo >= 2 { bins[va_lo - 2] } else { 0.0 };
        let dn_pair = if dn_1 >= 0.0 { dn_1 + dn_2 } else { -1.0 };

        if up_pair >= dn_pair && up_pair >= 0.0 {
            if va_hi + 1 < VP_BINS {
                va_hi += 1;
                acc_vol += bins[va_hi];
            }
            if acc_vol < target_vol && va_hi + 1 < VP_BINS {
                va_hi += 1;
                acc_vol += bins[va_hi];
            }
        } else if dn_pair >= 0.0 {
            if va_lo >= 1 {
                va_lo -= 1;
                acc_vol += bins[va_lo];
            }
            if acc_vol < target_vol && va_lo >= 1 {
                va_lo -= 1;
                acc_vol += bins[va_lo];
            }
        } else {
            break;
        }
    }

    let poc = min_low + (poc_idx as f64 + 0.5) * bin_width;
    let val = min_low + (va_lo as f64) * bin_width;
    let vah = min_low + ((va_hi + 1) as f64) * bin_width;

    VolumeProfileLevels {
        poc: sanitize_finite(poc, fallback_price),
        vah: sanitize_finite(vah, fallback_price),
        val: sanitize_finite(val, fallback_price),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_candle(i: u64, o: f64, h: f64, l: f64, c: f64, v: f64) -> Candle {
        Candle {
            open_time: 1_700_000_000_000 + i * 60_000,
            open: o,
            high: h,
            low: l,
            close: c,
            volume: v,
        }
    }

    #[test]
    fn test_squeeze_warmup_compression_and_breakout() {
        let mut eng = StructureEngine::new();

        // First 180 bars: normal wide volatility (high GARCH ~ 60%)
        for i in 0..180u64 {
            let base = 100.0 + ((i as f64) * 0.4).sin() * 2.5;
            let c = mk_candle(i, base, base + 1.2, base - 1.2, base + 0.3, 100.0);
            let m = eng.push_candle(c, 60.0, 50.0, None);
            assert!(!m.is_ready, "Must not be ready before 200 bars");
            assert!(!m.is_squeeze);
        }

        // Next 25 bars: tight sideways compression (low close std vs lingering ATR + low GARCH = 15%)
        let mut saw_squeeze = false;
        for i in 180..205u64 {
            let base = 100.0 + if i % 2 == 0 { 0.02 } else { -0.02 };
            let c = mk_candle(i, base, base + 0.25, base - 0.25, base, 90.0);
            let m = eng.push_candle(c, 15.0, 20.0, None);
            if i >= 199 && m.is_squeeze {
                saw_squeeze = true;
                assert!(m.squeeze_intensity > 0.0);
                assert!(m.garch_pct_rank < 0.25);
            }
        }
        assert!(saw_squeeze, "Tight compression after warmup must trigger is_squeeze == true");

        // Impulse breakout: large candle moves + high GARCH -> is_squeeze must turn false
        let mut last_m = None;
        for i in 205..215u64 {
            let step = (i - 204) as f64;
            let px = 100.0 + step * 3.0;
            let c = mk_candle(i, px - 2.0, px + 1.5, px - 2.5, px, 500.0);
            last_m = Some(eng.push_candle(c, 85.0, 90.0, None));
        }
        let m_break = last_m.unwrap();
        assert!(m_break.is_ready);
        assert!(!m_break.is_squeeze, "Impulse breakout must exit squeeze");
    }

    #[test]
    fn test_causal_invariance_zero_repainting() {
        let mut series = Vec::new();
        for i in 0..260u64 {
            let base = 50.0 + ((i as f64) * 0.25).sin() * 1.5 + ((i as f64) * 0.05).cos();
            series.push(mk_candle(i, base, base + 0.4, base - 0.4, base + 0.1, 100.0 + (i % 7) as f64 * 10.0));
        }

        let target_t = 210usize;
        let mut eng_prefix = StructureEngine::new();
        let mut res_prefix = None;
        for (idx, &c) in series.iter().take(target_t + 1).enumerate() {
            let g = 40.0 + (idx % 10) as f64;
            res_prefix = Some(eng_prefix.push_candle(c, g, 45.0, None));
        }

        let mut eng_full = StructureEngine::new();
        let mut res_at_t_in_full = None;
        for (idx, &c) in series.iter().enumerate() {
            let g = 40.0 + (idx % 10) as f64;
            let m = eng_full.push_candle(c, g, 45.0, None);
            if idx == target_t {
                res_at_t_in_full = Some(m);
            }
        }

        let a = res_prefix.unwrap();
        let b = res_at_t_in_full.unwrap();
        assert_eq!(a.is_ready, b.is_ready);
        assert_eq!(a.is_squeeze, b.is_squeeze);
        assert_eq!(a.squeeze_intensity.to_bits(), b.squeeze_intensity.to_bits());
        assert_eq!(a.swing_low.map(f64::to_bits), b.swing_low.map(f64::to_bits));
        assert_eq!(a.swing_high.map(f64::to_bits), b.swing_high.map(f64::to_bits));
        assert_eq!(a.volume_profile.poc.to_bits(), b.volume_profile.poc.to_bits());
        assert_eq!(a.features.sweep_signal_raw.to_bits(), b.features.sweep_signal_raw.to_bits());
    }

    #[test]
    fn test_bullish_liquidity_sweep_requires_penetration_and_confirmation() {
        let mut eng = StructureEngine::new();

        // Build 25 bars with a crisp confirmed 3+3 swing_low at bar 15 (low = 98.0)
        for i in 0..25u64 {
            let low = match i {
                12 => 99.6,
                13 => 99.3,
                14 => 99.0,
                15 => 98.0, // pivot low
                16 => 99.0,
                17 => 99.3,
                18 => 99.7,
                _ => 99.8,
            };
            let c = mk_candle(i, low + 0.4, low + 0.7, low, low + 0.5, 100.0);
            eng.push_candle(c, 45.0, 40.0, None);
        }

        // 1) Microscopic 1-tick touch below 98.0 -> must NOT trigger sweep
        let mut eng_touch = eng.clone();
        let tiny_touch = mk_candle(25, 98.5, 98.7, 97.999, 98.4, 100.0);
        let m_touch = eng_touch.push_candle(
            tiny_touch,
            45.0,
            40.0,
            Some(OrderFlowConfirmation {
                absorption_score: 0.80,
                cvd_divergence_score: 0.50,
            }),
        );
        assert_eq!(m_touch.sweep.direction, SweepDirection::None);

        // 2) Valid penetration below 98.0 with close > 98.0, but NO absorption confirmation -> None
        let mut eng_noconf = eng.clone();
        let sweep_bar = mk_candle(25, 98.5, 98.8, 97.4, 98.4, 100.0);
        let m_noconf = eng_noconf.push_candle(
            sweep_bar,
            45.0,
            40.0,
            Some(OrderFlowConfirmation {
                absorption_score: 0.10,
                cvd_divergence_score: 0.05,
            }),
        );
        assert_eq!(m_noconf.sweep.direction, SweepDirection::None);

        // 3) Valid penetration + strong absorption -> BullishSweep
        let mut eng_ok = eng.clone();
        let m_ok = eng_ok.push_candle(
            sweep_bar,
            45.0,
            40.0,
            Some(OrderFlowConfirmation {
                absorption_score: 0.72,
                cvd_divergence_score: 0.20,
            }),
        );
        assert_eq!(m_ok.sweep.direction, SweepDirection::BullishSweep);
        assert!((m_ok.sweep.swept_level - 98.0).abs() < 1e-9);
        assert_eq!(m_ok.features.sweep_signal_raw, 1.0);

        // 4) OHLCV fallback (flow_confirm = None) with long lower wick + volume spike -> BullishSweep
        let mut eng_ohlcv = eng.clone();
        let sweep_bar_vol = mk_candle(25, 98.5, 98.6, 97.2, 98.4, 900.0);
        let m_ohlcv = eng_ohlcv.push_candle(sweep_bar_vol, 45.0, 40.0, None);
        assert_eq!(m_ohlcv.sweep.direction, SweepDirection::BullishSweep);
        assert!(!m_ohlcv.sweep.confirmed_by_flow);
    }

    #[test]
    fn test_volume_profile_poc_and_value_area_ordering() {
        let mut eng = StructureEngine::new();
        // Heavy volume cluster around 100.0, lighter tails at 95.0 and 105.0
        for i in 0..60u64 {
            let (low, high, close, vol) = if i < 10 {
                (95.0, 96.5, 95.8, 10.0)
            } else if i < 50 {
                (99.5, 100.5, 100.0, 200.0)
            } else {
                (103.5, 105.0, 104.2, 10.0)
            };
            eng.push_candle(mk_candle(i, close, high, low, close, vol), 40.0, 40.0, None);
        }
        let m = eng.last_metrics().unwrap();
        let vp = m.volume_profile;
        assert!(vp.val <= vp.poc && vp.poc <= vp.vah);
        assert!(
            (vp.poc - 100.0).abs() < 0.5,
            "Expected POC near heavy cluster 100.0, got {}",
            vp.poc
        );
    }
}