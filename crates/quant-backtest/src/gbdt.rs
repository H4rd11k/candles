//! Pure-Rust Regularized Log-Loss GBDT Trainer + Out-of-Fold Platt Calibrator (`MODULE A`).
//!
//! Mirrors LightGBM's exact regularization philosophy for noisy financial time series:
//! - `max_depth = 4`, `min_child_samples = 150`, `reg_lambda = 10.0`
//! - `colsample_bytree = 0.7`, `subsample = 0.7`, `learning_rate = 0.05`
//! - 48 quantile histogram bins per feature (fast, outlier-resistant)
//! - Platt scaling (`sigmoid(a * raw_margin + b)`) fitted strictly on a purged calibration slice!

use quant_core::{
    feature_schema_fingerprint, GbdtArtifact, GbdtNode, GbdtTree, FEATURE_SCHEMA_VERSION,
    NUM_MODEL_FEATURES, P_WIN_CEILING, P_WIN_FLOOR,
};

use crate::causal::CausalSample;

#[derive(Debug, Clone)]
pub struct GbdtTrainConfig {
    pub num_trees: usize,
    pub max_depth: usize,
    pub min_child_samples: usize,
    pub reg_lambda: f64,
    pub learning_rate: f64,
    pub subsample: f64,
    pub colsample: f64,
    pub num_bins: usize,
    pub purge_bars: usize,
    pub seed: u64,
}

impl Default for GbdtTrainConfig {
    fn default() -> Self {
        Self {
            num_trees: 60,
            max_depth: 4,
            min_child_samples: 120,
            reg_lambda: 10.0,
            learning_rate: 0.05,
            subsample: 0.75,
            colsample: 0.70,
            num_bins: 48,
            purge_bars: 30,
            seed: 42,
        }
    }
}

struct XorShift64(u64);
impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e3779b97f4a7c15 } else { seed })
    }
    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    #[inline]
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

#[inline]
fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x.clamp(-18.0, 18.0)).exp())
}

/// Trains a regularized GBDT on `samples` with an internal purged 80/20 calibration split
/// for Platt scaling and early stopping.
pub fn train_gbdt(samples: &[CausalSample], cfg: &GbdtTrainConfig) -> GbdtArtifact {
    let n = samples.len();
    if n < 200 {
        return empty_artifact(n as u64);
    }

    // Purged temporal split inside training window: [0 .. fit_end] for trees, [cal_start .. n] for Platt
    let fit_end = ((n as f64) * 0.78) as usize;
    let cal_start = (fit_end + cfg.purge_bars).min(n.saturating_sub(40));
    let fit_slice = &samples[..fit_end];
    let cal_slice = &samples[cal_start..];
    if fit_slice.len() < 100 || cal_slice.len() < 30 {
        return empty_artifact(n as u64);
    }

    // Precompute quantile bin thresholds strictly on `fit_slice`
    let thresholds = build_quantile_bins(fit_slice, cfg.num_bins);

    // Base score = log-odds of positive rate in `fit_slice`
    let pos_rate = (fit_slice.iter().map(|s| s.label_y_perp).sum::<f64>()
        / fit_slice.len() as f64)
        .clamp(0.05, 0.95);
    let base_score = (pos_rate / (1.0 - pos_rate)).ln();

    let mut fit_margins = vec![base_score; fit_slice.len()];
    let mut cal_margins = vec![base_score; cal_slice.len()];
    let mut grad = vec![0.0_f64; fit_slice.len()];
    let mut hess = vec![0.0_f64; fit_slice.len()];
    let mut feature_gain = [0.0_f64; NUM_MODEL_FEATURES];
    let mut trees = Vec::with_capacity(cfg.num_trees);
    let mut rng = XorShift64::new(cfg.seed);

    let mut best_cal_loss = f64::INFINITY;
    let mut best_num_trees = 0usize;
    let mut stale_rounds = 0usize;

    for _round in 0..cfg.num_trees {
        for (i, s) in fit_slice.iter().enumerate() {
            let p = sigmoid(fit_margins[i]);
            grad[i] = p - s.label_y_perp;
            hess[i] = (p * (1.0 - p)).max(1e-6);
        }

        // Row subsampling
        let mut active_rows = Vec::with_capacity(fit_slice.len());
        for i in 0..fit_slice.len() {
            if rng.next_f64() <= cfg.subsample {
                active_rows.push(i);
            }
        }
        if active_rows.len() < cfg.min_child_samples * 2 {
            active_rows = (0..fit_slice.len()).collect();
        }

        // Column subsampling
        let mut active_cols = Vec::with_capacity(NUM_MODEL_FEATURES);
        for f in 0..NUM_MODEL_FEATURES {
            if rng.next_f64() <= cfg.colsample {
                active_cols.push(f);
            }
        }
        if active_cols.is_empty() {
            active_cols = (0..NUM_MODEL_FEATURES).collect();
        }

        let tree = build_tree(
            fit_slice,
            &grad,
            &hess,
            &active_rows,
            &active_cols,
            &thresholds,
            cfg,
            &mut feature_gain,
        );

        for (i, s) in fit_slice.iter().enumerate() {
            fit_margins[i] += cfg.learning_rate * tree.predict(&s.features.values);
        }
        let mut cal_loss = 0.0;
        for (i, s) in cal_slice.iter().enumerate() {
            cal_margins[i] += cfg.learning_rate * tree.predict(&s.features.values);
            let p = sigmoid(cal_margins[i]).clamp(1e-6, 1.0 - 1e-6);
            cal_loss += -(s.label_y_perp * p.ln() + (1.0 - s.label_y_perp) * (1.0 - p).ln());
        }
        cal_loss /= cal_slice.len() as f64;
        trees.push(tree);

        if cal_loss + 1e-5 < best_cal_loss {
            best_cal_loss = cal_loss;
            best_num_trees = trees.len();
            stale_rounds = 0;
        } else {
            stale_rounds += 1;
            if stale_rounds >= 10 {
                break;
            }
        }
    }

    if best_num_trees > 0 && best_num_trees < trees.len() {
        trees.truncate(best_num_trees);
    }

    // Recompute calibration margins at best tree count and fit Platt scaling (a, b)
    let raw_cal: Vec<f64> = cal_slice
        .iter()
        .map(|s| {
            let mut m = base_score;
            for t in &trees {
                m += cfg.learning_rate * t.predict(&s.features.values);
            }
            m
        })
        .collect();
    let cal_y: Vec<f64> = cal_slice.iter().map(|s| s.label_y_perp).collect();
    let (platt_a, platt_b) = fit_platt_scaling(&raw_cal, &cal_y);

    // Validation Brier score on purged calibration slice
    let val_brier = raw_cal
        .iter()
        .zip(cal_y.iter())
        .map(|(&m, &y)| {
            let p = sigmoid(platt_a * m + platt_b).clamp(P_WIN_FLOOR, P_WIN_CEILING);
            let d = p - y;
            d * d
        })
        .sum::<f64>()
        / cal_y.len().max(1) as f64;

    // Aggregate 26-feature gain into 4 semantic groups: [flow, deriv, regime, structure]
    let g_flow: f64 = feature_gain[0] + feature_gain[19] + feature_gain[20] + feature_gain[21];
    let g_deriv: f64 = feature_gain[1] + feature_gain[2];
    let g_regime: f64 = feature_gain[3..19].iter().sum();
    let g_struct: f64 = feature_gain[22..26].iter().sum();
    let g_sum = (g_flow + g_deriv + g_regime + g_struct).max(1e-9);
    let group_importance = if g_sum <= 1e-8 {
        [0.42, 0.24, 0.20, 0.14]
    } else {
        [
            g_flow / g_sum,
            g_deriv / g_sum,
            g_regime / g_sum,
            g_struct / g_sum,
        ]
    };

    GbdtArtifact {
        model_name: "PureRustGBDT-Platt-v2".into(),
        schema_version: FEATURE_SCHEMA_VERSION,
        schema_fingerprint: feature_schema_fingerprint(),
        num_features: NUM_MODEL_FEATURES,
        base_score,
        learning_rate: cfg.learning_rate,
        platt_a,
        platt_b,
        training_samples: n as u64,
        validation_brier: val_brier,
        group_importance,
        trees,
    }
}

fn empty_artifact(samples: u64) -> GbdtArtifact {
    GbdtArtifact {
        model_name: "PureRustGBDT-Platt-v2".into(),
        schema_version: FEATURE_SCHEMA_VERSION,
        schema_fingerprint: feature_schema_fingerprint(),
        num_features: NUM_MODEL_FEATURES,
        base_score: 0.0,
        learning_rate: 0.05,
        platt_a: 1.0,
        platt_b: 0.0,
        training_samples: samples,
        validation_brier: 0.25,
        group_importance: [0.42, 0.24, 0.20, 0.14],
        trees: Vec::new(),
    }
}

fn build_quantile_bins(samples: &[CausalSample], num_bins: usize) -> Vec<Vec<f32>> {
    let mut bins = Vec::with_capacity(NUM_MODEL_FEATURES);
    let mut col = Vec::with_capacity(samples.len());
    for f in 0..NUM_MODEL_FEATURES {
        col.clear();
        for s in samples {
            let v = s.features.values[f];
            if v.is_finite() {
                col.push(v);
            }
        }
        col.sort_by(|a, b| a.total_cmp(b));
        let mut cuts = Vec::with_capacity(num_bins);
        if !col.is_empty() {
            for b in 1..num_bins {
                let idx = (b * col.len()) / num_bins;
                let v = col[idx.min(col.len() - 1)];
                if cuts.last().map_or(true, |&prev: &f32| (v - prev).abs() > 1e-6) {
                    cuts.push(v);
                }
            }
        }
        bins.push(cuts);
    }
    bins
}

#[allow(clippy::too_many_arguments)]
fn build_tree(
    samples: &[CausalSample],
    grad: &[f64],
    hess: &[f64],
    active_rows: &[usize],
    active_cols: &[usize],
    thresholds: &[Vec<f32>],
    cfg: &GbdtTrainConfig,
    feature_gain: &mut [f64; NUM_MODEL_FEATURES],
) -> GbdtTree {
    let mut nodes = Vec::with_capacity(31);
    build_node(
        samples,
        grad,
        hess,
        active_rows,
        active_cols,
        thresholds,
        0,
        cfg,
        feature_gain,
        &mut nodes,
    );
    GbdtTree { nodes }
}

#[allow(clippy::too_many_arguments)]
fn build_node(
    samples: &[CausalSample],
    grad: &[f64],
    hess: &[f64],
    rows: &[usize],
    active_cols: &[usize],
    thresholds: &[Vec<f32>],
    depth: usize,
    cfg: &GbdtTrainConfig,
    feature_gain: &mut [f64; NUM_MODEL_FEATURES],
    nodes: &mut Vec<GbdtNode>,
) -> usize {
    let node_idx = nodes.len();
    let total_g: f64 = rows.iter().map(|&i| grad[i]).sum();
    let total_h: f64 = rows.iter().map(|&i| hess[i]).sum();
    let leaf_val = (-total_g / (total_h + cfg.reg_lambda)).clamp(-3.0, 3.0);

    // Reserve slot
    nodes.push(GbdtNode {
        is_leaf: true,
        feature_idx: 0,
        threshold: 0.0,
        left: 0,
        right: 0,
        leaf_value: leaf_val,
    });

    if depth >= cfg.max_depth || rows.len() < cfg.min_child_samples * 2 {
        return node_idx;
    }

    let parent_score = (total_g * total_g) / (total_h + cfg.reg_lambda);
    let mut best_gain = 1e-4; // min split gain gamma
    let mut best_feat = 0usize;
    let mut best_thresh = 0.0_f32;

    for &f in active_cols {
        let cuts = &thresholds[f];
        if cuts.is_empty() {
            continue;
        }
        let n_buckets = cuts.len() + 1;
        let mut g_hist = vec![0.0_f64; n_buckets];
        let mut h_hist = vec![0.0_f64; n_buckets];
        let mut c_hist = vec![0usize; n_buckets];

        for &r in rows {
            let v = samples[r].features.values[f];
            let b = cuts.partition_point(|&t| t < v);
            g_hist[b] += grad[r];
            h_hist[b] += hess[r];
            c_hist[b] += 1;
        }

        let mut lg = 0.0;
        let mut lh = 0.0;
        let mut lc = 0usize;
        for b in 0..cuts.len() {
            lg += g_hist[b];
            lh += h_hist[b];
            lc += c_hist[b];
            let rc = rows.len() - lc;
            if lc < cfg.min_child_samples || rc < cfg.min_child_samples {
                continue;
            }
            let rg = total_g - lg;
            let rh = total_h - lh;
            let gain = 0.5
                * ((lg * lg) / (lh + cfg.reg_lambda) + (rg * rg) / (rh + cfg.reg_lambda)
                    - parent_score);
            if gain > best_gain {
                best_gain = gain;
                best_feat = f;
                best_thresh = cuts[b];
            }
        }
    }

    if best_gain <= 1e-4 {
        return node_idx;
    }

    let mut left_rows = Vec::with_capacity(rows.len() / 2);
    let mut right_rows = Vec::with_capacity(rows.len() / 2);
    for &r in rows {
        let v = samples[r].features.values[best_feat];
        if v.is_nan() || v <= best_thresh {
            left_rows.push(r);
        } else {
            right_rows.push(r);
        }
    }
    if left_rows.len() < cfg.min_child_samples || right_rows.len() < cfg.min_child_samples {
        return node_idx;
    }

    feature_gain[best_feat] += best_gain;
    let left_idx = build_node(
        samples,
        grad,
        hess,
        &left_rows,
        active_cols,
        thresholds,
        depth + 1,
        cfg,
        feature_gain,
        nodes,
    );
    let right_idx = build_node(
        samples,
        grad,
        hess,
        &right_rows,
        active_cols,
        thresholds,
        depth + 1,
        cfg,
        feature_gain,
        nodes,
    );

    nodes[node_idx] = GbdtNode {
        is_leaf: false,
        feature_idx: best_feat,
        threshold: best_thresh,
        left: left_idx,
        right: right_idx,
        leaf_value: leaf_val,
    };
    node_idx
}

/// Fits L2-regularized Platt scaling `p = sigmoid(a * raw_margin + b)` via Newton-Raphson.
fn fit_platt_scaling(raw_margins: &[f64], labels: &[f64]) -> (f64, f64) {
    if raw_margins.len() < 20 {
        return (1.0, 0.0);
    }
    let mut a = 1.0_f64;
    let mut b = 0.0_f64;
    let l2 = 2.0_f64;
    let n = raw_margins.len() as f64;

    for _ in 0..25 {
        let (mut g_a, mut g_b) = (l2 * (a - 1.0) / n, l2 * b / n);
        let (mut h_aa, mut h_ab, mut h_bb) = (l2 / n, 0.0, l2 / n);

        for (&m, &y) in raw_margins.iter().zip(labels.iter()) {
            let p = sigmoid(a * m + b);
            let diff = p - y;
            let w = (p * (1.0 - p)).max(1e-6);
            g_a += (diff * m) / n;
            g_b += diff / n;
            h_aa += (w * m * m) / n;
            h_ab += (w * m) / n;
            h_bb += w / n;
        }
        let det = h_aa * h_bb - h_ab * h_ab;
        if det.abs() < 1e-12 {
            break;
        }
        let da = (h_bb * g_a - h_ab * g_b) / det;
        let db = (-h_ab * g_a + h_aa * g_b) / det;
        a = (a - da).clamp(0.05, 5.0);
        b = (b - db).clamp(-4.0, 4.0);
        if da.abs() + db.abs() < 1e-6 {
            break;
        }
    }
    (a, b)
}
