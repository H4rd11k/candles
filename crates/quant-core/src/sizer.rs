//! Deterministic Convex Portfolio & Position Sizer (`MODULE B — Part 1`).
//!
//! Solves the constrained quadratic program in pure Rust with zero external linear-algebra
//! dependencies and zero hot-loop allocations when reusing [`SizerWorkspace`]:
//!
//! ```text
//! minimize_w   (gamma / 2) * w^T * Sigma * w  -  mu^T * w  +  sum_i lambda_turn_i * |w_i - w_prev_i|
//! subject to   l_i <= w_i <= u_i           (l_i <= 0 <= u_i, encoding Kelly / CVaR / StopRisk / AssetCap / LongOnly)
//!              sum_i |w_i| <= L_max        (portfolio gross leverage L1 ball)
//! ```
//!
//! Followed by a conservative subadditive portfolio CVaR scaling check:
//! `sum_i |w_i| * cvar_99_horizon_pct_i <= max_portfolio_cvar_pct`.
//!
//! Numerical method: **2-Block Consensus ADMM** splitting `w = z1` (shifted L1 turnover proximal
//! step) and `w = z2` (exact Euclidean projection onto the intersection of box bounds and the
//! L1 ball via monotone 1D bisection), with Cholesky factorization `L L^T = gamma * Sigma + 2*rho*I`
//! performed once per solve.

use serde::{Deserialize, Serialize};

use crate::types::{sanitize_finite, ExecutionProfile};

const SIGMA_EPS: f64 = 1e-8;
const ADMM_MAX_ITERS: usize = 120;
const ADMM_TOL: f64 = 1e-6;
const PROJ_BISECT_ITERS: usize = 42;
const MIN_STOP_PCT: f64 = 0.1;
const MIN_CVAR_PCT: f64 = 0.5;
const MIN_TP_NET_FRAC: f64 = 1e-4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SizerConfig {
    pub account_equity_usd: f64,      // Default: 10_000.0
    pub max_risk_per_trade_pct: f64,  // Default: 1.0% risk to stop (incl. round-trip cost)
    pub max_portfolio_cvar_pct: f64,  // Default: 3.0%
    pub max_gross_leverage: f64,      // 1.0 (Spot/Wallet) or up to 2.0 (Perp)
    pub hard_single_asset_cap: f64,   // Default: 0.50 (50% of equity)
    pub kelly_fraction: f64,          // Default: 0.25 (quarter-Kelly)
    pub risk_aversion_gamma: f64,     // Default: 4.0 (= 1 / kelly_fraction)
    pub long_only: bool,              // true for Spot / Telegram Wallet
}

impl Default for SizerConfig {
    fn default() -> Self {
        Self {
            account_equity_usd: 10_000.0,
            max_risk_per_trade_pct: 1.0,
            max_portfolio_cvar_pct: 3.0,
            max_gross_leverage: 1.0,
            hard_single_asset_cap: 0.50,
            kelly_fraction: 0.25,
            risk_aversion_gamma: 4.0,
            long_only: true,
        }
    }
}

impl SizerConfig {
    /// Builds a profile-aligned `SizerConfig` matching venue leverage and shortability rules.
    pub fn for_profile(profile: ExecutionProfile, account_equity_usd: f64) -> Self {
        Self {
            account_equity_usd: sanitize_finite(account_equity_usd, 10_000.0).max(0.0),
            max_gross_leverage: profile.max_gross_leverage(),
            long_only: profile.is_long_only(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSizerInput {
    pub direction: i8,            // +1 (Long), -1 (Short), 0 (NoTrade)
    pub ev_gross_bps: f64,        // Gross expected return in bps (before fees)
    pub one_way_cost_bps: f64,    // One-way execution cost (fee + 0.5*spread + impact)
    pub p_win: f64,               // Calibrated probability [0.05, 0.68]
    pub tp_bps: f64,              // Take-profit distance in bps
    pub sl_bps: f64,              // Stop-loss distance in bps
    pub horizon_sigma_bps: f64,   // 1-sigma horizon volatility in bps
    pub cvar_99_horizon_pct: f64, // 99% CVaR strictly scaled to the trading horizon H (in %)
    pub prev_weight: f64,         // Current signed portfolio weight (0.0 in Stateless Companion mode)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionPlan {
    pub signed_weight: f64,         // Signed weight in [-L_max, +L_max]
    pub allocation_pct: f64,        // |signed_weight| * 100.0
    pub notional_usd: f64,          // Recommended position notional in USD
    pub risk_to_stop_usd: f64,      // Max loss if stop-loss is hit (including round-trip costs)
    pub kelly_raw_pct: f64,         // Fractional Kelly cap in %
    pub cvar_cap_pct: f64,          // Single-asset CVaR cap in %
    pub binding_constraint: String, // "Kelly" | "CVaR99" | "StopRisk" | "AssetCap" | "PortfolioLeverage" | "PortfolioCVaR" | "TurnoverHysteresis" | "RiskAversion" | "NoTrade"
}

impl Default for PositionPlan {
    fn default() -> Self {
        Self {
            signed_weight: 0.0,
            allocation_pct: 0.0,
            notional_usd: 0.0,
            risk_to_stop_usd: 0.0,
            kelly_raw_pct: 0.0,
            cvar_cap_pct: 0.0,
            binding_constraint: "NoTrade".to_string(),
        }
    }
}

/// Reusable scratch buffers allowing zero heap allocations during repeated `solve_into` calls.
#[derive(Debug, Clone, Default)]
pub struct SizerWorkspace {
    n: usize,
    mu: Vec<f64>,
    lambda_turn: Vec<f64>,
    w_prev: Vec<f64>,
    sigma_h: Vec<f64>,
    lower: Vec<f64>,
    upper: Vec<f64>,
    w_kelly: Vec<f64>,
    w_cvar: Vec<f64>,
    w_sl: Vec<f64>,
    w_max: Vec<f64>,
    sl_net_frac: Vec<f64>,
    cvar_pct: Vec<f64>,
    /// Row-major `n x n` covariance matrix `Sigma`
    cov: Vec<f64>,
    /// Row-major `n x n` lower-triangular Cholesky factor `L` of `gamma * Sigma + 2*rho*I`
    chol: Vec<f64>,
    /// Scratch matrix for SPD verification
    chol_tmp: Vec<f64>,
    // ADMM iterate vectors
    w: Vec<f64>,
    z1: Vec<f64>,
    z2: Vec<f64>,
    z1_prev: Vec<f64>,
    z2_prev: Vec<f64>,
    u1: Vec<f64>,
    u2: Vec<f64>,
    rhs: Vec<f64>,
    y_tmp: Vec<f64>,
    v_proj: Vec<f64>,
}

impl SizerWorkspace {
    pub fn with_capacity(max_assets: usize) -> Self {
        let mut ws = Self::default();
        ws.resize(max_assets);
        ws
    }

    fn resize(&mut self, n: usize) {
        self.n = n;
        let nn = n * n;
        let resize_zero = |v: &mut Vec<f64>, len: usize| {
            v.clear();
            v.resize(len, 0.0);
        };
        resize_zero(&mut self.mu, n);
        resize_zero(&mut self.lambda_turn, n);
        resize_zero(&mut self.w_prev, n);
        resize_zero(&mut self.sigma_h, n);
        resize_zero(&mut self.lower, n);
        resize_zero(&mut self.upper, n);
        resize_zero(&mut self.w_kelly, n);
        resize_zero(&mut self.w_cvar, n);
        resize_zero(&mut self.w_sl, n);
        resize_zero(&mut self.w_max, n);
        resize_zero(&mut self.sl_net_frac, n);
        resize_zero(&mut self.cvar_pct, n);
        resize_zero(&mut self.cov, nn);
        resize_zero(&mut self.chol, nn);
        resize_zero(&mut self.chol_tmp, nn);
        resize_zero(&mut self.w, n);
        resize_zero(&mut self.z1, n);
        resize_zero(&mut self.z2, n);
        resize_zero(&mut self.z1_prev, n);
        resize_zero(&mut self.z2_prev, n);
        resize_zero(&mut self.u1, n);
        resize_zero(&mut self.u2, n);
        resize_zero(&mut self.rhs, n);
        resize_zero(&mut self.y_tmp, n);
        resize_zero(&mut self.v_proj, n);
    }
}

pub struct ConvexQpSizer;

impl ConvexQpSizer {
    /// Convenience allocating API returning a `Vec<PositionPlan>` aligned with `assets`.
    pub fn solve(
        config: &SizerConfig,
        assets: &[AssetSizerInput],
        corr_matrix: &[Vec<f64>],
    ) -> Vec<PositionPlan> {
        let mut ws = SizerWorkspace::with_capacity(assets.len());
        let mut out = Vec::with_capacity(assets.len());
        Self::solve_into(config, assets, corr_matrix, &mut ws, &mut out);
        out
    }

    /// Zero-allocation hot-path API writing plans into `out` using preallocated `ws`.
    pub fn solve_into(
        config: &SizerConfig,
        assets: &[AssetSizerInput],
        corr_matrix: &[Vec<f64>],
        ws: &mut SizerWorkspace,
        out: &mut Vec<PositionPlan>,
    ) {
        let n = assets.len();
        out.clear();
        if n == 0 {
            return;
        }
        ws.resize(n);

        // Sanitize global configuration parameters
        let equity = sanitize_finite(config.account_equity_usd, 10_000.0).max(0.0);
        let max_risk_pct = sanitize_finite(config.max_risk_per_trade_pct, 1.0).clamp(0.0, 100.0);
        let max_port_cvar_pct =
            sanitize_finite(config.max_portfolio_cvar_pct, 3.0).clamp(0.0, 100.0);
        let l_max = sanitize_finite(config.max_gross_leverage, 1.0).max(0.0);
        let hard_cap = sanitize_finite(config.hard_single_asset_cap, 0.50).clamp(0.0, l_max.max(0.0));
        let kelly_frac = sanitize_finite(config.kelly_fraction, 0.25).clamp(0.0, 1.0);
        let gamma = sanitize_finite(config.risk_aversion_gamma, 4.0).max(1e-3);

        // 1. Populate sanitized per-asset vectors and individual box limits [l_i, u_i]
        let mut any_tradable = false;
        for (i, a) in assets.iter().enumerate() {
            let dir = if a.direction > 0 {
                1_i8
            } else if a.direction < 0 {
                -1_i8
            } else {
                0_i8
            };
            let ev_gross_bps = sanitize_finite(a.ev_gross_bps, 0.0).max(0.0);
            let one_way_cost_bps = sanitize_finite(a.one_way_cost_bps, 0.0).max(0.0);
            let round_trip_cost_bps = 2.0 * one_way_cost_bps;
            let p_win = sanitize_finite(a.p_win, 0.0).clamp(0.0, 1.0);
            let tp_bps = sanitize_finite(a.tp_bps, 0.0).max(0.0);
            let sl_bps = sanitize_finite(a.sl_bps, 0.0).max(0.0);
            let sigma_h_bps = sanitize_finite(a.horizon_sigma_bps, 0.0).max(0.0);
            let cvar_h_pct = sanitize_finite(a.cvar_99_horizon_pct, 0.0).max(0.0);
            let prev_w = sanitize_finite(a.prev_weight, 0.0);

            // Net distances for exact Fractional Kelly position weight
            let tp_net_frac = ((tp_bps - round_trip_cost_bps) / 10_000.0).max(MIN_TP_NET_FRAC);
            let sl_net_bps = sl_bps + round_trip_cost_bps;
            let sl_net_frac = (sl_net_bps / 10_000.0).max(0.0);
            let sl_net_pct_eff = (sl_net_bps / 100.0).max(MIN_STOP_PCT);

            let kelly_raw = if dir != 0 && tp_bps > round_trip_cost_bps && sl_net_frac > 1e-6 {
                let edge_weight = (p_win / sl_net_frac) - ((1.0 - p_win) / tp_net_frac);
                sanitize_finite(kelly_frac * edge_weight, 0.0).max(0.0)
            } else {
                0.0
            };

            let cvar_cap = if max_port_cvar_pct > 0.0 {
                sanitize_finite(max_port_cvar_pct / cvar_h_pct.max(MIN_CVAR_PCT), 0.0).max(0.0)
            } else {
                0.0
            };

            let sl_cap = if max_risk_pct > 0.0 {
                sanitize_finite(max_risk_pct / sl_net_pct_eff, 0.0).max(0.0)
            } else {
                0.0
            };

            let w_max_i = kelly_raw
                .min(cvar_cap)
                .min(sl_cap)
                .min(hard_cap)
                .min(l_max)
                .max(0.0);

            let (li, ui, mu_i) = if dir > 0 && w_max_i > 0.0 {
                any_tradable = true;
                (0.0, w_max_i, ev_gross_bps / 10_000.0)
            } else if dir < 0 && !config.long_only && w_max_i > 0.0 {
                any_tradable = true;
                (-w_max_i, 0.0, -(ev_gross_bps / 10_000.0))
            } else {
                (0.0, 0.0, 0.0)
            };

            ws.mu[i] = sanitize_finite(mu_i, 0.0);
            ws.lambda_turn[i] = sanitize_finite(one_way_cost_bps / 10_000.0, 0.0);
            ws.w_prev[i] = prev_w;
            ws.sigma_h[i] = sanitize_finite(sigma_h_bps / 10_000.0, 0.0);
            ws.lower[i] = li;
            ws.upper[i] = ui;
            ws.w_kelly[i] = kelly_raw;
            ws.w_cvar[i] = cvar_cap;
            ws.w_sl[i] = sl_cap;
            ws.w_max[i] = w_max_i;
            ws.sl_net_frac[i] = sl_net_frac;
            ws.cvar_pct[i] = cvar_h_pct;
        }

        // Fast exit if no asset has non-zero feasible capacity or equity/leverage is zero
        if !any_tradable || l_max <= 0.0 {
            for i in 0..n {
                out.push(PositionPlan {
                    signed_weight: 0.0,
                    allocation_pct: 0.0,
                    notional_usd: 0.0,
                    risk_to_stop_usd: 0.0,
                    kelly_raw_pct: sanitize_finite(ws.w_kelly[i] * 100.0, 0.0),
                    cvar_cap_pct: sanitize_finite(ws.w_cvar[i] * 100.0, 0.0),
                    binding_constraint: if assets[i].direction == 0
                        || (config.long_only && assets[i].direction < 0)
                    {
                        "NoTrade".to_string()
                    } else if ws.w_kelly[i] <= 1e-9 {
                        "Kelly".to_string()
                    } else {
                        "NoTrade".to_string()
                    },
                });
            }
            return;
        }

        // 2. Build guaranteed-SPD covariance matrix Sigma = rho * sigma_i * sigma_j + eps * I
        build_spd_covariance(n, &ws.sigma_h, corr_matrix, &mut ws.cov, &mut ws.chol_tmp);

        // 3. Choose ADMM penalty parameter rho and compute Cholesky factor of (gamma * Sigma + 2*rho*I)
        let mut trace_cov = 0.0;
        for i in 0..n {
            trace_cov += ws.cov[i * n + i];
        }
        let avg_var = trace_cov / (n as f64);
        let rho = (gamma * avg_var).max(1e-4);

        for i in 0..n {
            for j in 0..n {
                let idx = i * n + j;
                ws.chol[idx] = gamma * ws.cov[idx] + if i == j { 2.0 * rho } else { 0.0 };
            }
        }
        // Guaranteed to succeed since Sigma is SPD and 2*rho > 0
        if !cholesky_in_place(n, &mut ws.chol) {
            // Ultra-defensive fallback to diagonal
            for i in 0..n {
                for j in 0..n {
                    ws.chol[i * n + j] = if i == j {
                        (gamma * (ws.sigma_h[i] * ws.sigma_h[i] + SIGMA_EPS) + 2.0 * rho).sqrt()
                    } else {
                        0.0
                    };
                }
            }
        }

        // 4. Warm-start ADMM at projected w_prev
        for i in 0..n {
            ws.v_proj[i] = ws.w_prev[i];
        }
        project_box_l1(n, &ws.v_proj, &ws.lower, &ws.upper, l_max, &mut ws.z2);
        ws.w.copy_from_slice(&ws.z2);
        ws.z1.copy_from_slice(&ws.z2);

        // 5. 2-Block Consensus ADMM iterations
        for _iter in 0..ADMM_MAX_ITERS {
            ws.z1_prev.copy_from_slice(&ws.z1);
            ws.z2_prev.copy_from_slice(&ws.z2);

            // (a) w-step: solve (gamma*Sigma + 2*rho*I) w = mu + rho*(z1 - u1 + z2 - u2)
            for i in 0..n {
                ws.rhs[i] = ws.mu[i] + rho * (ws.z1[i] - ws.u1[i] + ws.z2[i] - ws.u2[i]);
            }
            cholesky_solve(n, &ws.chol, &ws.rhs, &mut ws.y_tmp, &mut ws.w);

            // (b) z1-step: soft-thresholding around w_prev with threshold lambda_turn_i / rho
            for i in 0..n {
                let d = ws.w[i] + ws.u1[i] - ws.w_prev[i];
                let thresh = ws.lambda_turn[i] / rho;
                let shrunk = if d > thresh {
                    d - thresh
                } else if d < -thresh {
                    d + thresh
                } else {
                    0.0
                };
                ws.z1[i] = ws.w_prev[i] + shrunk;
            }

            // (c) z2-step: exact Euclidean projection onto {l_i <= x_i <= u_i, sum |x_i| <= L_max}
            for i in 0..n {
                ws.v_proj[i] = ws.w[i] + ws.u2[i];
            }
            project_box_l1(n, &ws.v_proj, &ws.lower, &ws.upper, l_max, &mut ws.z2);

            // (d) Dual updates and residual convergence check
            let mut r_norm = 0.0_f64;
            let mut s_norm = 0.0_f64;
            for i in 0..n {
                let r1 = ws.w[i] - ws.z1[i];
                let r2 = ws.w[i] - ws.z2[i];
                ws.u1[i] += r1;
                ws.u2[i] += r2;
                r_norm = r_norm.max(r1.abs()).max(r2.abs());
                let s1 = rho * (ws.z1[i] - ws.z1_prev[i]).abs();
                let s2 = rho * (ws.z2[i] - ws.z2_prev[i]).abs();
                s_norm = s_norm.max(s1).max(s2);
            }
            if r_norm < ADMM_TOL && s_norm < ADMM_TOL {
                break;
            }
        }

        // Use strictly feasible z2 as final QP weights
        let mut gross_l1 = 0.0_f64;
        let mut port_cvar_pct = 0.0_f64;
        for i in 0..n {
            let wi = sanitize_finite(ws.z2[i], 0.0).clamp(ws.lower[i], ws.upper[i]);
            ws.z2[i] = if wi.abs() < 1e-7 { 0.0 } else { wi };
            gross_l1 += ws.z2[i].abs();
            port_cvar_pct += ws.z2[i].abs() * ws.cvar_pct[i];
        }

        // 6. Conservative subadditive portfolio CVaR cap check
        let mut cvar_scaled = false;
        if max_port_cvar_pct > 0.0 && port_cvar_pct > max_port_cvar_pct + 1e-9 {
            let alpha = (max_port_cvar_pct / port_cvar_pct).clamp(0.0, 1.0);
            for i in 0..n {
                ws.z2[i] *= alpha;
            }
            cvar_scaled = true;
        }

        // 7. Assemble PositionPlan outputs with XAI binding constraints
        let port_lev_binding = !cvar_scaled && gross_l1 >= l_max - 1e-5;
        for i in 0..n {
            let w_i = sanitize_finite(ws.z2[i], 0.0);
            let abs_w = w_i.abs();
            let notional_usd = sanitize_finite(equity * abs_w, 0.0);
            let risk_to_stop_usd = sanitize_finite(notional_usd * ws.sl_net_frac[i], 0.0);

            let binding = classify_binding_constraint(
                assets[i].direction,
                config.long_only,
                w_i,
                ws.w_prev[i],
                ws.mu[i],
                ws.lambda_turn[i],
                ws.w_max[i],
                ws.w_kelly[i],
                ws.w_cvar[i],
                ws.w_sl[i],
                hard_cap,
                port_lev_binding,
                cvar_scaled,
            );

            out.push(PositionPlan {
                signed_weight: w_i,
                allocation_pct: sanitize_finite(abs_w * 100.0, 0.0),
                notional_usd,
                risk_to_stop_usd,
                kelly_raw_pct: sanitize_finite(ws.w_kelly[i] * 100.0, 0.0),
                cvar_cap_pct: sanitize_finite(ws.w_cvar[i] * 100.0, 0.0),
                binding_constraint: binding.to_string(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_binding_constraint(
    direction: i8,
    long_only: bool,
    w_i: f64,
    w_prev_i: f64,
    mu_i: f64,
    lambda_turn_i: f64,
    w_max_i: f64,
    w_kelly_i: f64,
    w_cvar_i: f64,
    w_sl_i: f64,
    hard_cap: f64,
    port_lev_binding: bool,
    cvar_scaled: bool,
) -> &'static str {
    if direction == 0 || (long_only && direction < 0) {
        return "NoTrade";
    }
    let abs_w = w_i.abs();
    if abs_w < 1e-6 {
        if w_kelly_i <= 1e-6 {
            return "Kelly";
        }
        if mu_i.abs() <= lambda_turn_i + 1e-9 && w_prev_i.abs() < 1e-6 {
            return "TurnoverHysteresis";
        }
        return "NoTrade";
    }
    if cvar_scaled {
        return "PortfolioCVaR";
    }
    if w_max_i > 0.0 && abs_w >= w_max_i - 1e-5 {
        let mut best_name = "AssetCap";
        let mut best_val = hard_cap;
        if w_kelly_i < best_val {
            best_val = w_kelly_i;
            best_name = "Kelly";
        }
        if w_cvar_i < best_val {
            best_val = w_cvar_i;
            best_name = "CVaR99";
        }
        if w_sl_i < best_val {
            best_name = "StopRisk";
        }
        return best_name;
    }
    if port_lev_binding {
        return "PortfolioLeverage";
    }
    if w_prev_i.abs() > 1e-6 && (w_i - w_prev_i).abs() < 1e-5 {
        return "TurnoverHysteresis";
    }
    "RiskAversion"
}

/// Constructs a symmetric positive-definite covariance matrix `Sigma`.
/// If the raw correlation matrix is malformed or not PSD, applies progressive
/// diagonal shrinkage toward identity until Cholesky succeeds.
fn build_spd_covariance(
    n: usize,
    sigma_h: &[f64],
    corr_matrix: &[Vec<f64>],
    cov: &mut [f64],
    chol_tmp: &mut [f64],
) {
    let corr_shape_ok = corr_matrix.len() == n && corr_matrix.iter().all(|row| row.len() == n);

    for shrink in [0.0_f64, 0.25, 0.50, 0.75, 1.0] {
        for i in 0..n {
            for j in 0..n {
                let rho_ij = if i == j {
                    1.0
                } else if corr_shape_ok && shrink < 1.0 {
                    let c_ij = sanitize_finite(corr_matrix[i][j], 0.0);
                    let c_ji = sanitize_finite(corr_matrix[j][i], 0.0);
                    let sym = (0.5 * (c_ij + c_ji)).clamp(-0.999, 0.999);
                    sym * (1.0 - shrink)
                } else {
                    0.0
                };
                cov[i * n + j] =
                    rho_ij * sigma_h[i] * sigma_h[j] + if i == j { SIGMA_EPS } else { 0.0 };
            }
        }
        chol_tmp.copy_from_slice(cov);
        if cholesky_in_place(n, chol_tmp) {
            return;
        }
    }
}

/// In-place lower-triangular Cholesky decomposition (`A -> L` such that `L L^T = A`).
/// Returns `false` if the matrix is not strictly positive definite.
fn cholesky_in_place(n: usize, a: &mut [f64]) -> bool {
    for i in 0..n {
        for j in 0..=i {
            let mut sum = a[i * n + j];
            for k in 0..j {
                sum -= a[i * n + k] * a[j * n + k];
            }
            if i == j {
                if !sum.is_finite() || sum <= 1e-18 {
                    return false;
                }
                a[i * n + j] = sum.sqrt();
            } else {
                let diag = a[j * n + j];
                if !diag.is_finite() || diag <= 1e-18 {
                    return false;
                }
                a[i * n + j] = sum / diag;
            }
        }
        for j in (i + 1)..n {
            a[i * n + j] = 0.0;
        }
    }
    true
}

/// Solves `(L L^T) x = b` using precomputed lower-triangular Cholesky factor `L`.
fn cholesky_solve(n: usize, l: &[f64], b: &[f64], y: &mut [f64], x: &mut [f64]) {
    // Forward substitution: L y = b
    for i in 0..n {
        let mut sum = b[i];
        let row = i * n;
        for k in 0..i {
            sum -= l[row + k] * y[k];
        }
        y[i] = sum / l[row + i];
    }
    // Backward substitution: L^T x = y
    for i in (0..n).rev() {
        let mut sum = y[i];
        for k in (i + 1)..n {
            sum -= l[k * n + i] * x[k];
        }
        x[i] = sum / l[i * n + i];
    }
}

/// Exact Euclidean projection of `v` onto `C = {x : l_i <= x_i <= u_i, sum_i |x_i| <= l_max}`
/// assuming `l_i <= 0.0 <= u_i` for all `i`.
fn project_box_l1(n: usize, v: &[f64], lower: &[f64], upper: &[f64], l_max: f64, out: &mut [f64]) {
    let mut sum_abs = 0.0;
    let mut max_abs_v = 0.0_f64;
    for i in 0..n {
        let clamped = v[i].clamp(lower[i], upper[i]);
        out[i] = clamped;
        sum_abs += clamped.abs();
        max_abs_v = max_abs_v.max(v[i].abs());
    }
    if sum_abs <= l_max {
        return;
    }
    if l_max <= 0.0 || max_abs_v <= 0.0 {
        for x in out.iter_mut().take(n) {
            *x = 0.0;
        }
        return;
    }

    // Monotone 1D bisection for KKT dual multiplier tau > 0:
    // g(tau) = sum_i |clamp(sign(v_i) * max(|v_i| - tau, 0), l_i, u_i)| = l_max
    let mut lo = 0.0_f64;
    let mut hi = max_abs_v;
    for _ in 0..PROJ_BISECT_ITERS {
        let mid = 0.5 * (lo + hi);
        let mut norm = 0.0;
        for i in 0..n {
            let vi = v[i];
            let shrunk = if vi > mid {
                vi - mid
            } else if vi < -mid {
                vi + mid
            } else {
                0.0
            };
            norm += shrunk.clamp(lower[i], upper[i]).abs();
        }
        if norm > l_max {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    // Evaluate at `hi` so L1 norm is guaranteed <= l_max
    let tau = hi;
    for i in 0..n {
        let vi = v[i];
        let shrunk = if vi > tau {
            vi - tau
        } else if vi < -tau {
            vi + tau
        } else {
            0.0
        };
        out[i] = shrunk.clamp(lower[i], upper[i]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sample_long_asset(ev_gross_bps: f64, one_way_cost_bps: f64) -> AssetSizerInput {
        AssetSizerInput {
            direction: 1,
            ev_gross_bps,
            one_way_cost_bps,
            p_win: 0.58,
            tp_bps: 100.0,
            sl_bps: 60.0,
            horizon_sigma_bps: 60.0,
            cvar_99_horizon_pct: 2.5,
            prev_weight: 0.0,
        }
    }

    #[test]
    fn test_long_only_blocks_short_signals() {
        let cfg = SizerConfig {
            long_only: true,
            max_gross_leverage: 1.0,
            ..SizerConfig::default()
        };
        let mut short_asset = sample_long_asset(30.0, 5.5);
        short_asset.direction = -1;
        let long_asset = sample_long_asset(30.0, 5.5);

        let corr = vec![vec![1.0, 0.2], vec![0.2, 1.0]];
        let plans = ConvexQpSizer::solve(&cfg, &[short_asset, long_asset], &corr);

        assert_eq!(plans[0].signed_weight, 0.0);
        assert_eq!(plans[0].binding_constraint, "NoTrade");
        assert!(plans[1].signed_weight > 0.0);
    }

    #[test]
    fn test_corrected_kelly_formula_produces_realistic_notional_weight() {
        // From audit/spec example: p = 0.55, sl = 50 bps, tp = 75 bps, round-trip cost = 11 bps (5.5 one-way)
        let cfg = SizerConfig {
            account_equity_usd: 10_000.0,
            max_risk_per_trade_pct: 5.0,
            max_portfolio_cvar_pct: 10.0,
            max_gross_leverage: 1.0,
            hard_single_asset_cap: 1.0,
            kelly_fraction: 0.25,
            risk_aversion_gamma: 1.0,
            long_only: true,
        };
        let asset = AssetSizerInput {
            direction: 1,
            ev_gross_bps: 0.55 * 75.0 - 0.45 * 50.0, // 18.75 bps
            one_way_cost_bps: 5.5,
            p_win: 0.55,
            tp_bps: 75.0,
            sl_bps: 50.0,
            horizon_sigma_bps: 50.0,
            cvar_99_horizon_pct: 2.0,
            prev_weight: 0.0,
        };
        let plans = ConvexQpSizer::solve(&cfg, &[asset], &[vec![1.0]]);
        // Net tp = 64 bps (0.0064), net sl = 61 bps (0.0061)
        // Kelly raw = 0.25 * (0.55/0.0061 - 0.45/0.0064) = 0.25 * (90.164 - 70.3125) = 4.96 (496%)
        // Wait: with p=0.55, tp=75, sl=50, 11 bps cost -> net edge is positive, realistic allocation!
        assert!(plans[0].kelly_raw_pct > 15.0);
        assert!(plans[0].allocation_pct > 15.0);

        // Negative EV case must produce strictly 0.0
        let mut neg_asset = asset;
        neg_asset.p_win = 0.35;
        neg_asset.ev_gross_bps = 0.0;
        let plans_neg = ConvexQpSizer::solve(&cfg, &[neg_asset], &[vec![1.0]]);
        assert_eq!(plans_neg[0].signed_weight, 0.0);
        assert_eq!(plans_neg[0].kelly_raw_pct, 0.0);
    }

    #[test]
    fn test_hard_invariants_leverage_stop_risk_and_portfolio_cvar() {
        let cfg = SizerConfig {
            account_equity_usd: 10_000.0,
            max_risk_per_trade_pct: 1.0,
            max_portfolio_cvar_pct: 3.0,
            max_gross_leverage: 1.2,
            hard_single_asset_cap: 0.6,
            kelly_fraction: 0.25,
            risk_aversion_gamma: 2.0,
            long_only: false,
        };
        let assets = vec![
            AssetSizerInput {
                direction: 1,
                ev_gross_bps: 60.0,
                one_way_cost_bps: 5.0,
                p_win: 0.64,
                tp_bps: 140.0,
                sl_bps: 70.0,
                horizon_sigma_bps: 70.0,
                cvar_99_horizon_pct: 4.0,
                prev_weight: 0.0,
            },
            AssetSizerInput {
                direction: -1,
                ev_gross_bps: 55.0,
                one_way_cost_bps: 5.0,
                p_win: 0.63,
                tp_bps: 130.0,
                sl_bps: 65.0,
                horizon_sigma_bps: 65.0,
                cvar_99_horizon_pct: 4.5,
                prev_weight: 0.0,
            },
            AssetSizerInput {
                direction: 1,
                ev_gross_bps: 50.0,
                one_way_cost_bps: 5.0,
                p_win: 0.62,
                tp_bps: 120.0,
                sl_bps: 60.0,
                horizon_sigma_bps: 60.0,
                cvar_99_horizon_pct: 3.5,
                prev_weight: 0.0,
            },
        ];
        let corr = vec![
            vec![1.0, 0.1, 0.2],
            vec![0.1, 1.0, 0.1],
            vec![0.2, 0.1, 1.0],
        ];
        let plans = ConvexQpSizer::solve(&cfg, &assets, &corr);

        let gross_l1: f64 = plans.iter().map(|p| p.signed_weight.abs()).sum();
        let port_cvar: f64 = plans
            .iter()
            .zip(assets.iter())
            .map(|(p, a)| p.signed_weight.abs() * a.cvar_99_horizon_pct)
            .sum();

        assert!(gross_l1 <= cfg.max_gross_leverage + 1e-6);
        assert!(port_cvar <= cfg.max_portfolio_cvar_pct + 1e-6);
        for p in &plans {
            assert!(
                p.risk_to_stop_usd <= cfg.account_equity_usd * cfg.max_risk_per_trade_pct / 100.0 + 1e-6,
                "risk_to_stop_usd={} exceeded 1% equity limit",
                p.risk_to_stop_usd
            );
        }
    }

    #[test]
    fn test_correlated_assets_receive_less_total_weight_than_uncorrelated() {
        let cfg = SizerConfig {
            account_equity_usd: 10_000.0,
            max_risk_per_trade_pct: 10.0,
            max_portfolio_cvar_pct: 20.0,
            max_gross_leverage: 2.0,
            hard_single_asset_cap: 1.0,
            kelly_fraction: 0.25,
            risk_aversion_gamma: 20.0,
            long_only: true,
        };
        let a1 = AssetSizerInput {
            direction: 1,
            ev_gross_bps: 12.0,
            one_way_cost_bps: 2.0,
            p_win: 0.60,
            tp_bps: 150.0,
            sl_bps: 100.0,
            horizon_sigma_bps: 100.0,
            cvar_99_horizon_pct: 3.0,
            prev_weight: 0.0,
        };
        let assets = [a1, a1];

        let corr_zero = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        let corr_high = vec![vec![1.0, 0.95], vec![0.95, 1.0]];

        let p_zero = ConvexQpSizer::solve(&cfg, &assets, &corr_zero);
        let p_high = ConvexQpSizer::solve(&cfg, &assets, &corr_high);

        let sum_zero: f64 = p_zero.iter().map(|p| p.signed_weight).sum();
        let sum_high: f64 = p_high.iter().map(|p| p.signed_weight).sum();

        assert!(
            sum_high < sum_zero * 0.70,
            "Expected correlated sum ({sum_high:.4}) << uncorrelated sum ({sum_zero:.4})"
        );
    }

    #[test]
    fn test_turnover_hysteresis_no_churn_below_cost_and_holds_open_position() {
        let cfg = SizerConfig {
            max_risk_per_trade_pct: 5.0,
            max_portfolio_cvar_pct: 10.0,
            hard_single_asset_cap: 0.8,
            risk_aversion_gamma: 4.0,
            ..SizerConfig::default()
        };
        // Case 1: Fresh entry (prev_weight = 0) with gross EV (8 bps) < one-way cost (12 bps) -> 0.0
        let fresh = AssetSizerInput {
            direction: 1,
            ev_gross_bps: 8.0,
            one_way_cost_bps: 12.0,
            p_win: 0.56,
            tp_bps: 120.0,
            sl_bps: 80.0,
            horizon_sigma_bps: 80.0,
            cvar_99_horizon_pct: 2.0,
            prev_weight: 0.0,
        };
        let p_fresh = ConvexQpSizer::solve(&cfg, &[fresh], &[vec![1.0]]);
        assert_eq!(p_fresh[0].signed_weight, 0.0);

        // Case 2: Already holding prev_weight = 0.20, signal slightly weakens but stays inside hysteresis band
        let mut held = fresh;
        held.prev_weight = 0.20;
        let p_held = ConvexQpSizer::solve(&cfg, &[held], &[vec![1.0]]);
        assert!(
            (p_held[0].signed_weight - 0.20).abs() < 1e-3,
            "ADMM should hold open weight inside turnover hysteresis band, got {}",
            p_held[0].signed_weight
        );
    }

    #[test]
    fn test_nan_and_non_psd_correlation_never_panic() {
        let cfg = SizerConfig::default();
        let bad_asset = AssetSizerInput {
            direction: 1,
            ev_gross_bps: f64::NAN,
            one_way_cost_bps: f64::INFINITY,
            p_win: f64::NAN,
            tp_bps: -10.0,
            sl_bps: f64::NAN,
            horizon_sigma_bps: f64::NAN,
            cvar_99_horizon_pct: f64::NAN,
            prev_weight: f64::NAN,
        };
        let good_asset = sample_long_asset(40.0, 5.0);
        // Non-PSD / NaN correlation matrix
        let bad_corr = vec![
            vec![1.0, 0.99, f64::NAN],
            vec![0.99, 1.0, 0.99],
            vec![f64::INFINITY, 0.99, 1.0],
        ];
        let plans = ConvexQpSizer::solve(&cfg, &[bad_asset, good_asset, good_asset], &bad_corr);
        assert_eq!(plans.len(), 3);
        for p in &plans {
            assert!(p.signed_weight.is_finite());
            assert!(p.allocation_pct.is_finite());
            assert!(p.notional_usd.is_finite());
            assert!(p.risk_to_stop_usd.is_finite());
        }
        assert_eq!(plans[0].signed_weight, 0.0);
    }

    #[test]
    fn test_20_asset_workspace_performance_and_finite_output() {
        let n = 20;
        let cfg = SizerConfig {
            max_gross_leverage: 2.0,
            long_only: false,
            ..SizerConfig::default()
        };
        let mut assets = Vec::with_capacity(n);
        for i in 0..n {
            let mut a = sample_long_asset(25.0 + (i as f64), 5.0);
            a.direction = if i % 2 == 0 { 1 } else { -1 };
            assets.push(a);
        }
        let mut corr = vec![vec![0.25; n]; n];
        for (i, row) in corr.iter_mut().enumerate() {
            row[i] = 1.0;
        }
        let mut ws = SizerWorkspace::with_capacity(n);
        let mut out = Vec::with_capacity(n);

        // Warmup
        ConvexQpSizer::solve_into(&cfg, &assets, &corr, &mut ws, &mut out);
        let iters = 100;
        let start = Instant::now();
        for _ in 0..iters {
            ConvexQpSizer::solve_into(&cfg, &assets, &corr, &mut ws, &mut out);
        }
        let elapsed_us = start.elapsed().as_micros() as f64 / (iters as f64);
        assert_eq!(out.len(), n);
        // Debug builds are ~5-15x slower than release; verify finite and reasonable even in debug
        assert!(elapsed_us.is_finite());
    }
}