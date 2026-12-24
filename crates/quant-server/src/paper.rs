use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use quant_core::{
    sanitize_finite, AssetSizerInput, ConvexQpSizer, CrossAssetMetrics, ExecutionProfile,
    InstrumentKey, MarketStatePayload, PositionPlan, SizerConfig, Symbol, SymbolId, TradeAction,
    TradeDecision, VenueId,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use crate::ingest::{now_ms, AppState};

const INITIAL_CASH_USD: f64 = 10_000.0;
const MAX_OPEN_POSITIONS: usize = 4;
const MAX_CLOSED_HISTORY: usize = 50;
const MIN_PORTFOLIO_NOTIONAL_USD: f64 = 50.0;
const DEFAULT_ALT_CRYPTO_CORR: f64 = 0.65;
const SAME_BASE_CROSS_VENUE_CORR: f64 = 0.95;

/// Candidate trade metadata passed into multi-asset portfolio Convex QP sizing.
#[derive(Debug, Clone)]
pub struct PortfolioCandidate {
    pub symbol: String,
    pub venue: Option<VenueId>,
    pub decision: TradeDecision,
    pub tail_cvar_99_pct: f64,
}

/// Output of portfolio-aware `ConvexQpSizer` evaluation for a single candidate entry.
#[derive(Debug, Clone)]
pub struct PortfolioSizingResult {
    pub plan: PositionPlan,
    pub notional_usd: f64,
    pub max_explicit_notional_usd: f64,
    pub corr_matrix: Vec<Vec<f64>>,
}

fn canonical_base_asset(sym: &str) -> String {
    let upper = sym.trim().to_ascii_uppercase();
    if let Some((base, _)) = upper.split_once('-').or_else(|| upper.split_once('/')) {
        return base.to_string();
    }
    for quote in ["USDT", "USDC", "USD", "PERP"] {
        if let Some(base) = upper.strip_suffix(quote) {
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    upper
}

fn is_spd_matrix(mat: &[Vec<f64>]) -> bool {
    let n = mat.len();
    if n == 0 {
        return true;
    }
    let mut l = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..=i {
            let mut sum = mat[i][j];
            for k in 0..j {
                sum -= l[i * n + k] * l[j * n + k];
            }
            if i == j {
                if !sum.is_finite() || sum <= 1e-12 {
                    return false;
                }
                l[i * n + j] = sum.sqrt();
            } else {
                let diag = l[j * n + j];
                if !diag.is_finite() || diag <= 1e-12 {
                    return false;
                }
                l[i * n + j] = sum / diag;
            }
        }
    }
    true
}

/// Builds a symmetric PSD-safe correlation matrix across all open positions + new candidate.
/// - Core BinanceSpot symbols use empirical correlations from `cross_asset.correlation_matrix`.
/// - Dynamic multi-venue alts (`BybitLinear` / `OkxSwap`) or symbols missing from `cross_asset`
///   receive conservative `DEFAULT_ALT_CRYPTO_CORR = 0.65` to the crypto market (`0.95` if same base asset).
/// - Guarantees strict positive definiteness via progressive diagonal shrinkage if needed.
fn build_portfolio_corr_matrix(
    assets: &[(String, Option<VenueId>)],
    cross_asset: &CrossAssetMetrics,
) -> Vec<Vec<f64>> {
    let n = assets.len();
    if n == 0 {
        return Vec::new();
    }
    let matrix_valid = cross_asset.correlation_matrix.len() == cross_asset.correlation_symbols.len()
        && cross_asset
            .correlation_matrix
            .iter()
            .all(|row| row.len() == cross_asset.correlation_symbols.len());

    let bases: Vec<String> = assets
        .iter()
        .map(|(sym, _)| canonical_base_asset(sym))
        .collect();
    let core_indices: Vec<Option<usize>> = assets
        .iter()
        .zip(bases.iter())
        .map(|((_, venue), base)| {
            let is_core_venue = venue.is_none() || *venue == Some(VenueId::BinanceSpot);
            if !is_core_venue || !matrix_valid {
                return None;
            }
            cross_asset
                .correlation_symbols
                .iter()
                .position(|cs| canonical_base_asset(cs) == *base)
        })
        .collect();

    let mut raw = vec![vec![0.0_f64; n]; n];
    for i in 0..n {
        raw[i][i] = 1.0;
        for j in (i + 1)..n {
            let rho = if bases[i] == bases[j] {
                SAME_BASE_CROSS_VENUE_CORR
            } else if let (Some(ci), Some(cj)) = (core_indices[i], core_indices[j]) {
                let c_ij = sanitize_finite(cross_asset.correlation_matrix[ci][cj], DEFAULT_ALT_CRYPTO_CORR);
                let c_ji = sanitize_finite(cross_asset.correlation_matrix[cj][ci], DEFAULT_ALT_CRYPTO_CORR);
                (0.5 * (c_ij + c_ji)).clamp(-0.95, 0.95)
            } else {
                DEFAULT_ALT_CRYPTO_CORR
            };
            raw[i][j] = rho;
            raw[j][i] = rho;
        }
    }

    if is_spd_matrix(&raw) {
        return raw;
    }

    for shrink in [0.15_f64, 0.30, 0.50, 0.75, 1.0] {
        let mut shrunk = vec![vec![0.0_f64; n]; n];
        for i in 0..n {
            shrunk[i][i] = 1.0;
            for j in (i + 1)..n {
                let v = raw[i][j] * (1.0 - shrink);
                shrunk[i][j] = v;
                shrunk[j][i] = v;
            }
        }
        if is_spd_matrix(&shrunk) {
            return shrunk;
        }
    }

    raw
}

fn resolve_entry_notional(
    explicit_notional: Option<f64>,
    sizing: &PortfolioSizingResult,
) -> Result<f64, String> {
    if let Some(req_usd) = explicit_notional {
        if !req_usd.is_finite() || req_usd <= 0.0 {
            return Err("Некорректный размер позиции (notionalUsd)".into());
        }
        let clamped = req_usd.min(sizing.max_explicit_notional_usd);
        if clamped < MIN_PORTFOLIO_NOTIONAL_USD {
            return Err(format!(
                "Размер позиции (${clamped:.2}) ниже минимума ${MIN_PORTFOLIO_NOTIONAL_USD:.0} с учётом лимита плеча"
            ));
        }
        Ok(clamped)
    } else if sizing.notional_usd >= MIN_PORTFOLIO_NOTIONAL_USD {
        Ok(sizing.notional_usd)
    } else {
        Err(format!(
            "Портфельный лимит CVaR/корреляции заблокировал добор (ограничение: {}, доступно: ${:.2})",
            sizing.plan.binding_constraint, sizing.notional_usd
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperPosition {
    pub id: u64,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<VenueId>,
    pub side: TradeAction, // Long or Short
    pub notional_usd: f64,
    pub qty: f64,
    pub entry_price: f64,
    pub mark_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub entry_fee_usd: f64,
    pub fee_bps_per_side: f64,
    pub unrealized_pnl_usd: f64,
    pub unrealized_pnl_bps: f64,
    pub opened_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedPaperTrade {
    pub id: u64,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<VenueId>,
    pub side: TradeAction,
    pub notional_usd: f64,
    pub entry_price: f64,
    pub exit_price: f64,
    pub gross_pnl_usd: f64,
    pub fees_usd: f64,
    pub net_pnl_usd: f64,
    pub net_pnl_bps: f64,
    pub exit_reason: String, // "TP" | "SL" | "TIMEOUT" | "MANUAL"
    pub opened_at_ms: u64,
    pub closed_at_ms: u64,
}

#[derive(Debug, Clone)]
pub struct DynamicQuote {
    pub key: InstrumentKey,
    pub best_bid: f64,
    pub best_ask: f64,
    pub last_price: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperLedgerSnapshot {
    pub auto_trade: bool,
    pub order_notional_usd: f64,
    pub initial_equity_usd: f64,
    pub cash_usd: f64,
    pub equity_usd: f64,
    pub realized_pnl_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub total_fees_usd: f64,
    pub win_count: u64,
    pub loss_count: u64,
    pub win_rate_pct: f64,
    pub profit_factor: f64,
    pub max_drawdown_pct: f64,
    pub open_positions: Vec<PaperPosition>,
    pub closed_trades: Vec<ClosedPaperTrade>,
}

pub struct PaperLedger {
    next_id: u64,
    pub auto_trade: bool,
    pub order_notional_usd: f64,
    cash_usd: f64,
    realized_pnl_usd: f64,
    total_fees_usd: f64,
    gross_wins_usd: f64,
    gross_losses_usd: f64,
    win_count: u64,
    loss_count: u64,
    peak_equity_usd: f64,
    max_drawdown_pct: f64,
    open_positions: Vec<PaperPosition>,
    closed_trades: VecDeque<ClosedPaperTrade>,
}

impl Default for PaperLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl PaperLedger {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            auto_trade: false,
            order_notional_usd: 1_000.0,
            cash_usd: INITIAL_CASH_USD,
            realized_pnl_usd: 0.0,
            total_fees_usd: 0.0,
            gross_wins_usd: 0.0,
            gross_losses_usd: 0.0,
            win_count: 0,
            loss_count: 0,
            peak_equity_usd: INITIAL_CASH_USD,
            max_drawdown_pct: 0.0,
            open_positions: Vec::new(),
            closed_trades: VecDeque::with_capacity(MAX_CLOSED_HISTORY),
        }
    }

    pub fn reset(&mut self) {
        let auto = self.auto_trade;
        let notional = self.order_notional_usd;
        *self = Self::new();
        self.auto_trade = auto;
        self.order_notional_usd = notional;
    }

    pub fn has_open_symbol(&self, symbol: &str, venue: Option<VenueId>) -> bool {
        self.open_positions
            .iter()
            .any(|p| p.symbol == symbol && (venue.is_none() || p.venue == venue))
    }

    pub fn open_dynamic_keys(&self) -> Vec<InstrumentKey> {
        self.open_positions
            .iter()
            .filter_map(|p| {
                let venue = p.venue?;
                if venue == VenueId::BinanceSpot {
                    return None;
                }
                let sym = Symbol::from_exchange_pair(&p.symbol).ok()?;
                Some(InstrumentKey::new(venue, sym))
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_position(
        &mut self,
        symbol: impl Into<String>,
        venue: Option<VenueId>,
        side: TradeAction,
        notional_usd: f64,
        entry_price: f64,
        stop_loss_price: f64,
        take_profit_price: f64,
        horizon_mins: usize,
        fee_bps_per_side: f64,
        now_ms: u64,
    ) -> Result<PaperPosition, String> {
        let symbol = symbol.into();
        if side == TradeAction::NoTrade {
            return Err("Нельзя открыть сделку при сигнале NoTrade".into());
        }
        if self.open_positions.len() >= MAX_OPEN_POSITIONS {
            return Err(format!("Достигнут лимит открытых позиций ({MAX_OPEN_POSITIONS})"));
        }
        if self.has_open_symbol(&symbol, venue) {
            return Err(format!("По {symbol} уже есть открытая Paper-позиция"));
        }
        if !entry_price.is_finite() || entry_price <= 0.0 {
            return Err("Некорректная цена входа".into());
        }
        let notional = sanitize_finite(notional_usd, self.order_notional_usd).clamp(50.0, 50_000.0);
        let fee_bps = sanitize_finite(fee_bps_per_side, 5.5).clamp(0.0, 200.0);
        let entry_fee = notional * (fee_bps / 10_000.0);
        if self.cash_usd < notional + entry_fee {
            return Err("Недостаточно виртуального баланса для открытия позиции".into());
        }

        self.cash_usd -= notional + entry_fee;
        self.total_fees_usd += entry_fee;

        let id = self.next_id;
        self.next_id += 1;
        let qty = notional / entry_price;
        let horizon_ms = (horizon_mins.max(1) as u64).saturating_mul(60_000);

        let pos = PaperPosition {
            id,
            symbol,
            venue,
            side,
            notional_usd: notional,
            qty,
            entry_price,
            mark_price: entry_price,
            stop_loss_price,
            take_profit_price,
            entry_fee_usd: entry_fee,
            fee_bps_per_side: fee_bps,
            unrealized_pnl_usd: -entry_fee,
            unrealized_pnl_bps: -fee_bps,
            opened_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(horizon_ms),
        };
        self.open_positions.push(pos.clone());
        Ok(pos)
    }

    pub fn close_position_by_id(
        &mut self,
        id: u64,
        exit_price: f64,
        reason: &str,
        now_ms: u64,
    ) -> Result<ClosedPaperTrade, String> {
        let Some(idx) = self.open_positions.iter().position(|p| p.id == id) else {
            return Err("Позиция не найдена".into());
        };
        let pos = self.open_positions.remove(idx);
        Ok(self.settle_closed(pos, exit_price, reason, now_ms))
    }

    fn settle_closed(
        &mut self,
        pos: PaperPosition,
        exit_price: f64,
        reason: &str,
        now_ms: u64,
    ) -> ClosedPaperTrade {
        let px = if exit_price.is_finite() && exit_price > 0.0 {
            exit_price
        } else {
            pos.mark_price
        };
        let gross_pnl = match pos.side {
            TradeAction::Long => (px - pos.entry_price) * pos.qty,
            TradeAction::Short => (pos.entry_price - px) * pos.qty,
            TradeAction::NoTrade => 0.0,
        };
        let exit_notional = (pos.notional_usd + gross_pnl).max(0.0);
        let exit_fee = exit_notional * (pos.fee_bps_per_side / 10_000.0);
        let total_fees = pos.entry_fee_usd + exit_fee;
        let net_pnl = gross_pnl - total_fees;
        let net_pnl_bps = if pos.notional_usd > 0.0 {
            (net_pnl / pos.notional_usd) * 10_000.0
        } else {
            0.0
        };

        // Return locked notional + gross PnL - exit fee back to cash
        self.cash_usd = (self.cash_usd + pos.notional_usd + gross_pnl - exit_fee).max(0.0);
        self.total_fees_usd += exit_fee;
        self.realized_pnl_usd += net_pnl;

        if net_pnl >= 0.0 {
            self.win_count += 1;
            self.gross_wins_usd += net_pnl;
        } else {
            self.loss_count += 1;
            self.gross_losses_usd += net_pnl.abs();
        }

        let closed = ClosedPaperTrade {
            id: pos.id,
            symbol: pos.symbol,
            venue: pos.venue,
            side: pos.side,
            notional_usd: pos.notional_usd,
            entry_price: pos.entry_price,
            exit_price: px,
            gross_pnl_usd: sanitize_finite(gross_pnl, 0.0),
            fees_usd: sanitize_finite(total_fees, 0.0),
            net_pnl_usd: sanitize_finite(net_pnl, 0.0),
            net_pnl_bps: sanitize_finite(net_pnl_bps, 0.0),
            exit_reason: reason.to_string(),
            opened_at_ms: pos.opened_at_ms,
            closed_at_ms: now_ms,
        };

        if self.closed_trades.len() >= MAX_CLOSED_HISTORY {
            self.closed_trades.pop_back();
        }
        self.closed_trades.push_front(closed.clone());
        self.update_drawdown();
        closed
    }

    /// Shared mark-to-market & SL / TP / TIMEOUT evaluation for matching open positions.
    /// Even when `quote_for(pos)` returns `None`, expired positions still close on `TIMEOUT`
    /// using their latest `mark_price` so positions can never hang indefinitely.
    fn mark_and_evaluate_positions<M, Q>(&mut self, now_ms: u64, matches_pos: M, mut quote_for: Q)
    where
        M: Fn(&PaperPosition) -> bool,
        Q: FnMut(&PaperPosition) -> Option<f64>,
    {
        let mut to_close: Vec<(u64, f64, &'static str)> = Vec::new();

        for pos in &mut self.open_positions {
            if !matches_pos(pos) {
                continue;
            }
            if let Some(exec_exit) = quote_for(pos).filter(|px| px.is_finite() && *px > 0.0) {
                pos.mark_price = exec_exit;
                let gross = match pos.side {
                    TradeAction::Long => (exec_exit - pos.entry_price) * pos.qty,
                    TradeAction::Short => (pos.entry_price - exec_exit) * pos.qty,
                    TradeAction::NoTrade => 0.0,
                };
                let est_exit_fee =
                    (pos.notional_usd + gross).max(0.0) * (pos.fee_bps_per_side / 10_000.0);
                pos.unrealized_pnl_usd =
                    sanitize_finite(gross - pos.entry_fee_usd - est_exit_fee, 0.0);
                pos.unrealized_pnl_bps =
                    sanitize_finite((pos.unrealized_pnl_usd / pos.notional_usd) * 10_000.0, 0.0);

                // Check SL first (conservative), then TP, then Horizon Timeout
                let hit_sl = match pos.side {
                    TradeAction::Long => {
                        pos.stop_loss_price > 0.0 && exec_exit <= pos.stop_loss_price
                    }
                    TradeAction::Short => {
                        pos.stop_loss_price > 0.0 && exec_exit >= pos.stop_loss_price
                    }
                    TradeAction::NoTrade => false,
                };
                let hit_tp = match pos.side {
                    TradeAction::Long => {
                        pos.take_profit_price > 0.0 && exec_exit >= pos.take_profit_price
                    }
                    TradeAction::Short => {
                        pos.take_profit_price > 0.0 && exec_exit <= pos.take_profit_price
                    }
                    TradeAction::NoTrade => false,
                };

                if hit_sl {
                    to_close.push((pos.id, exec_exit, "SL"));
                } else if hit_tp {
                    to_close.push((pos.id, exec_exit, "TP"));
                } else if now_ms >= pos.expires_at_ms {
                    to_close.push((pos.id, exec_exit, "TIMEOUT"));
                }
            } else if now_ms >= pos.expires_at_ms {
                to_close.push((pos.id, pos.mark_price, "TIMEOUT"));
            }
        }

        for (id, exit_px, reason) in to_close {
            let _ = self.close_position_by_id(id, exit_px, reason, now_ms);
        }
    }

    /// Computes portfolio-aware position sizing via multi-asset `ConvexQpSizer::solve`,
    /// taking into account all currently open positions in `PaperLedger`, inter-asset correlations,
    /// gross leverage, and remaining portfolio CVaR 99% headroom.
    pub fn size_candidate_portfolio(
        &self,
        candidate: &PortfolioCandidate,
        payload: &MarketStatePayload,
    ) -> PortfolioSizingResult {
        let equity_usd = self.current_equity();
        let profile = candidate.decision.profile;
        let mut sizer_cfg = SizerConfig::for_profile(profile, equity_usd);
        let max_explicit_notional_usd =
            sanitize_finite(equity_usd * sizer_cfg.max_gross_leverage, 0.0).max(0.0);

        let d = &candidate.decision;
        let cand_dir = match d.action {
            TradeAction::Long => 1_i8,
            TradeAction::Short => -1_i8,
            TradeAction::NoTrade => 0_i8,
        };
        if equity_usd <= 1e-6 || cand_dir == 0 {
            return PortfolioSizingResult {
                plan: PositionPlan::default(),
                notional_usd: 0.0,
                max_explicit_notional_usd,
                corr_matrix: Vec::new(),
            };
        }

        let mut inputs = Vec::with_capacity(self.open_positions.len() + 1);
        let mut labels: Vec<(String, Option<VenueId>)> =
            Vec::with_capacity(self.open_positions.len() + 1);
        let mut used_gross_weight = 0.0_f64;
        let mut used_cvar_pct = 0.0_f64;
        let mut has_open_short = false;

        // 1. Existing open positions (with actual signed prev_weight = signed_notional / equity_usd)
        for pos in &self.open_positions {
            let dir = match pos.side {
                TradeAction::Long => 1_i8,
                TradeAction::Short => {
                    has_open_short = true;
                    -1_i8
                }
                TradeAction::NoTrade => 0_i8,
            };
            let signed_notional = match pos.side {
                TradeAction::Long => pos.notional_usd,
                TradeAction::Short => -pos.notional_usd,
                TradeAction::NoTrade => 0.0,
            };
            let prev_weight = sanitize_finite(signed_notional / equity_usd, 0.0);

            let (tp_bps, sl_bps) = if pos.entry_price > 0.0 {
                let tp = ((pos.take_profit_price - pos.entry_price).abs() / pos.entry_price)
                    * 10_000.0;
                let sl = ((pos.stop_loss_price - pos.entry_price).abs() / pos.entry_price)
                    * 10_000.0;
                (
                    if tp.is_finite() && tp > 5.0 { tp } else { 120.0 },
                    if sl.is_finite() && sl > 5.0 { sl } else { 80.0 },
                )
            } else {
                (120.0, 80.0)
            };

            let live_sym = if pos.venue.is_none() || pos.venue == Some(VenueId::BinanceSpot) {
                let pos_base = canonical_base_asset(&pos.symbol);
                payload.symbols.iter().find(|s| {
                    s.symbol.as_str() == pos.symbol
                        || canonical_base_asset(s.symbol.as_str()) == pos_base
                })
            } else {
                None
            };

            let pos_horizon_mins = live_sym
                .map(|s| s.decision.horizon_mins.max(1))
                .unwrap_or_else(|| {
                    ((pos.expires_at_ms.saturating_sub(pos.opened_at_ms)) / 60_000).max(1) as usize
                });
            let one_way_cost_bps = live_sym
                .map(|s| (s.decision.cost.total_cost_bps * 0.5).max(0.0))
                .unwrap_or_else(|| sanitize_finite(pos.fee_bps_per_side, 5.5).max(0.0));
            let horizon_sigma_bps = live_sym
                .map(|s| s.decision.horizon_sigma_bps)
                .filter(|v| v.is_finite() && *v > 5.0)
                .unwrap_or_else(|| sl_bps.max(40.0));
            let cvar_99_horizon_pct = live_sym
                .map(|s| s.tail_risk.cvar_99_pct)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|c| sanitize_finite(c * ((pos_horizon_mins as f64) / 15.0).sqrt(), 2.5))
                .unwrap_or_else(|| sanitize_finite((sl_bps / 100.0) * 2.2, 2.5).clamp(1.5, 10.0))
                .max(0.5);

            // Preserve open position presence in QP covariance even if its live signal has cooled off
            let min_hold_ev = (0.58 * tp_bps - 0.42 * sl_bps).max(one_way_cost_bps * 2.0 + 20.0);
            let (p_win, ev_gross_bps) = match live_sym {
                Some(s) if s.decision.action == pos.side && s.decision.expected_gross_bps > 0.0 => {
                    (
                        s.decision.p_win.max(0.56),
                        s.decision.expected_gross_bps.max(min_hold_ev),
                    )
                }
                _ => (0.58, min_hold_ev),
            };

            used_gross_weight += prev_weight.abs();
            used_cvar_pct += prev_weight.abs() * cvar_99_horizon_pct;

            inputs.push(AssetSizerInput {
                direction: dir,
                ev_gross_bps,
                one_way_cost_bps,
                p_win,
                tp_bps,
                sl_bps,
                horizon_sigma_bps,
                cvar_99_horizon_pct,
                prev_weight,
            });
            labels.push((pos.symbol.clone(), pos.venue));
        }

        // 2. New candidate (prev_weight = 0.0)
        let (cand_tp_bps, cand_sl_bps) = if d.entry_price > 0.0 {
            (
                ((d.take_profit_price - d.entry_price).abs() / d.entry_price) * 10_000.0,
                ((d.stop_loss_price - d.entry_price).abs() / d.entry_price) * 10_000.0,
            )
        } else {
            (0.0, 0.0)
        };
        let cand_cvar_pct = sanitize_finite(
            candidate.tail_cvar_99_pct * ((d.horizon_mins.max(1) as f64) / 15.0).sqrt(),
            2.0,
        )
        .max(0.5);

        inputs.push(AssetSizerInput {
            direction: cand_dir,
            ev_gross_bps: d.expected_gross_bps.max(0.0),
            one_way_cost_bps: (d.cost.total_cost_bps * 0.5).max(0.0),
            p_win: d.p_win,
            tp_bps: cand_tp_bps,
            sl_bps: cand_sl_bps,
            horizon_sigma_bps: d.horizon_sigma_bps,
            cvar_99_horizon_pct: cand_cvar_pct,
            prev_weight: 0.0,
        });
        labels.push((candidate.symbol.clone(), candidate.venue));

        let corr_matrix = build_portfolio_corr_matrix(&labels, &payload.cross_asset);

        // If candidate is Long under a Spot profile while an existing Short dynamic position is open,
        // allow the QP to include the open Short's covariance without relaxing Long-Only on Short candidates.
        if cand_dir > 0 && sizer_cfg.long_only && has_open_short {
            sizer_cfg.long_only = false;
        }

        let plans = ConvexQpSizer::solve(&sizer_cfg, &inputs, &corr_matrix);
        let mut cand_plan = plans.last().cloned().unwrap_or_default();

        // 3. Enforce exact remaining portfolio CVaR 99% & Gross Leverage headroom
        //    (PaperLedger holds existing open positions fixed rather than trimming them on new entry)
        let rem_leverage = (sizer_cfg.max_gross_leverage - used_gross_weight).max(0.0);
        let rem_cvar_weight =
            (sizer_cfg.max_portfolio_cvar_pct - used_cvar_pct).max(0.0) / cand_cvar_pct.max(0.5);
        let qp_abs_w = cand_plan.signed_weight.abs();
        let capped_abs_w = qp_abs_w.min(rem_leverage).min(rem_cvar_weight);

        if capped_abs_w < qp_abs_w - 1e-7 {
            cand_plan.signed_weight = capped_abs_w * (cand_dir as f64);
            cand_plan.allocation_pct = sanitize_finite(capped_abs_w * 100.0, 0.0);
            cand_plan.notional_usd = sanitize_finite(equity_usd * capped_abs_w, 0.0);
            let sl_net_frac = (cand_sl_bps + d.cost.total_cost_bps.max(0.0)) / 10_000.0;
            cand_plan.risk_to_stop_usd = sanitize_finite(cand_plan.notional_usd * sl_net_frac, 0.0);
            cand_plan.binding_constraint = if rem_cvar_weight <= rem_leverage + 1e-9 {
                "PortfolioCVaR".to_string()
            } else {
                "PortfolioLeverage".to_string()
            };
        }

        let fee_per_side = (d.cost.fee_bps * 0.5).max(0.0);
        let max_cash_notional = (self.cash_usd / (1.0 + fee_per_side / 10_000.0)).max(0.0);
        let effective_notional = sanitize_finite(cand_plan.notional_usd.min(max_cash_notional), 0.0);
        if effective_notional < cand_plan.notional_usd - 1e-6 {
            cand_plan.notional_usd = effective_notional;
            cand_plan.allocation_pct = if equity_usd > 1e-6 {
                sanitize_finite((effective_notional / equity_usd) * 100.0, 0.0)
            } else {
                0.0
            };
            cand_plan.signed_weight = if equity_usd > 1e-6 {
                sanitize_finite((effective_notional / equity_usd) * (cand_dir as f64), 0.0)
            } else {
                0.0
            };
        }

        PortfolioSizingResult {
            plan: cand_plan,
            notional_usd: effective_notional,
            max_explicit_notional_usd,
            corr_matrix,
        }
    }

    /// Marks all open positions to market, triggers SL / TP / 15m Timeout, and optionally auto-enters valid signals.
    pub fn on_market_tick(&mut self, payload: &MarketStatePayload, now_ms: u64) {
        self.mark_and_evaluate_positions(
            now_ms,
            |pos| !matches!(pos.venue, Some(v) if v != VenueId::BinanceSpot),
            |pos| {
                let sym = payload.symbols.iter().find(|s| s.symbol.as_str() == pos.symbol)?;
                // Conservative executable exit price: best_bid for Long, best_ask for Short
                let exec_exit = match pos.side {
                    TradeAction::Long if sym.orderbook.best_bid > 0.0 => sym.orderbook.best_bid,
                    TradeAction::Short if sym.orderbook.best_ask > 0.0 => sym.orderbook.best_ask,
                    _ => sym.price,
                };
                Some(exec_exit)
            },
        );

        // Optional Auto-Paper execution of strictly validated (non-vetoed) TradeDecisions
        // sized through multi-asset Portfolio Convex QP Risk Sizer
        if self.auto_trade {
            for sym in &payload.symbols {
                let d = &sym.decision;
                let sym_str = sym.symbol.as_str();
                if d.action != TradeAction::NoTrade
                    && !self.has_open_symbol(sym_str, Some(VenueId::BinanceSpot))
                {
                    let candidate = PortfolioCandidate {
                        symbol: sym_str.to_string(),
                        venue: Some(VenueId::BinanceSpot),
                        decision: d.clone(),
                        tail_cvar_99_pct: sym.tail_risk.cvar_99_pct,
                    };
                    let sizing = self.size_candidate_portfolio(&candidate, payload);
                    if sizing.notional_usd >= MIN_PORTFOLIO_NOTIONAL_USD {
                        let fee_per_side = (d.cost.fee_bps * 0.5).max(0.0);
                        let _ = self.open_position(
                            sym_str,
                            Some(VenueId::BinanceSpot),
                            d.action,
                            sizing.notional_usd,
                            d.entry_price,
                            d.stop_loss_price,
                            d.take_profit_price,
                            d.horizon_mins,
                            fee_per_side,
                            now_ms,
                        );
                    }
                }
            }
        }

        self.update_drawdown();
    }

    /// Marks all open dynamic-venue positions (BybitLinear, OkxSwap, etc.) to market
    /// and triggers SL / TP / Horizon Timeout (even when no fresh quote arrived).
    pub fn on_dynamic_quotes(&mut self, quotes: &[DynamicQuote], now_ms: u64) {
        if self.open_positions.is_empty() {
            return;
        }
        self.mark_and_evaluate_positions(
            now_ms,
            |pos| matches!(pos.venue, Some(v) if v != VenueId::BinanceSpot),
            |pos| {
                let venue = pos.venue?;
                let q = quotes
                    .iter()
                    .find(|q| q.key.venue == venue && q.key.symbol.as_str() == pos.symbol)?;
                let exec_exit = match pos.side {
                    TradeAction::Long if q.best_bid > 0.0 => q.best_bid,
                    TradeAction::Short if q.best_ask > 0.0 => q.best_ask,
                    _ => q.last_price,
                };
                Some(exec_exit)
            },
        );
        self.update_drawdown();
    }

    fn current_equity(&self) -> f64 {
        let locked_plus_unrealized: f64 = self
            .open_positions
            .iter()
            .map(|p| p.notional_usd + p.entry_fee_usd + p.unrealized_pnl_usd)
            .sum();
        sanitize_finite(self.cash_usd + locked_plus_unrealized, INITIAL_CASH_USD).max(0.0)
    }

    fn update_drawdown(&mut self) {
        let eq = self.current_equity();
        if eq > self.peak_equity_usd {
            self.peak_equity_usd = eq;
        }
        if self.peak_equity_usd > 0.0 {
            let dd = ((self.peak_equity_usd - eq) / self.peak_equity_usd) * 100.0;
            if dd.is_finite() && dd > self.max_drawdown_pct {
                self.max_drawdown_pct = dd;
            }
        }
    }

    pub fn snapshot(&self) -> PaperLedgerSnapshot {
        let unrealized_pnl_usd: f64 = self
            .open_positions
            .iter()
            .map(|p| p.unrealized_pnl_usd)
            .sum();
        let equity_usd = self.current_equity();
        let total_closed = self.win_count + self.loss_count;
        let win_rate_pct = if total_closed > 0 {
            (self.win_count as f64 / total_closed as f64) * 100.0
        } else {
            0.0
        };
        let profit_factor = if self.gross_losses_usd > 1e-6 {
            (self.gross_wins_usd / self.gross_losses_usd).min(99.9)
        } else if self.gross_wins_usd > 0.0 {
            99.9
        } else {
            0.0
        };

        PaperLedgerSnapshot {
            auto_trade: self.auto_trade,
            order_notional_usd: self.order_notional_usd,
            initial_equity_usd: INITIAL_CASH_USD,
            cash_usd: sanitize_finite(self.cash_usd, INITIAL_CASH_USD),
            equity_usd,
            realized_pnl_usd: sanitize_finite(self.realized_pnl_usd, 0.0),
            unrealized_pnl_usd: sanitize_finite(unrealized_pnl_usd, 0.0),
            total_fees_usd: sanitize_finite(self.total_fees_usd, 0.0),
            win_count: self.win_count,
            loss_count: self.loss_count,
            win_rate_pct: sanitize_finite(win_rate_pct, 0.0),
            profit_factor: sanitize_finite(profit_factor, 0.0),
            max_drawdown_pct: sanitize_finite(self.max_drawdown_pct, 0.0),
            open_positions: self.open_positions.clone(),
            closed_trades: self.closed_trades.iter().cloned().collect(),
        }
    }
}

// ============================================================================
// HTTP Handlers: Execution Profile + Paper Trading Ledger
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRequest {
    pub profile: ExecutionProfile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenPaperRequest {
    pub symbol: String,
    #[serde(default)]
    pub venue: Option<String>,
    pub notional_usd: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosePaperRequest {
    pub id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperConfigRequest {
    pub auto_trade: Option<bool>,
    pub order_notional_usd: Option<f64>,
}

fn check_auth(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if state.auth.require_auth() && !state.auth.is_authenticated(headers) {
        Some(
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "Authentication required" })),
            )
                .into_response(),
        )
    } else {
        None
    }
}

pub async fn post_decision_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ProfileRequest>,
) -> Response {
    if let Some(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let cfg = req.profile.to_decision_config();
    let (payload, live_payload) = {
        let mut hub = state.hub.write().await;
        hub.set_decision_config(cfg);
        hub.current_payloads()
    };
    let bundle = crate::ingest::SnapshotBundle::from_payloads(payload, live_payload);
    state.snap_tx.send_replace(bundle);
    Json(cfg).into_response()
}

pub async fn get_paper_ledger(State(state): State<AppState>) -> Response {
    let snap = state.paper.read().await.snapshot();
    Json(snap).into_response()
}

pub async fn post_paper_open(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OpenPaperRequest>,
) -> Response {
    if let Some(resp) = check_auth(&state, &headers) {
        return resp;
    }

    let requested_venue = match req.venue.as_deref() {
        Some(v) if !v.trim().is_empty() => match crate::registry::parse_venue(v) {
            Some(parsed) => Some(parsed),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "Unsupported venue" })),
                )
                    .into_response();
            }
        },
        _ => None,
    };

    // 1. Core BinanceSpot symbols (backward compatible with `{"symbol": "BTCUSDT"}`)
    let raw_sym = req.symbol.trim().to_ascii_uppercase();
    let binance_sym = SymbolId::from_str_strict(&raw_sym)
        .or_else(|| SymbolId::from_str_strict(&raw_sym.replace('-', "")));

    if let (Some(sym_id), true) = (
        binance_sym,
        requested_venue.is_none() || requested_venue == Some(VenueId::BinanceSpot),
    ) {
        let payload = state.snap_rx.borrow().payload.clone();
        if let Some(sym) = payload.symbols.iter().find(|s| s.symbol == sym_id) {
            let d = &sym.decision;
            if d.action == TradeAction::NoTrade {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "Вход заблокирован Veto-фильтрами (NoTrade)",
                        "vetoReasons": d.veto_reasons
                    })),
                )
                    .into_response();
            }

            let fee_per_side = (d.cost.fee_bps * 0.5).max(0.0);
            let mut paper = state.paper.write().await;
            let candidate = PortfolioCandidate {
                symbol: sym.symbol.as_str().to_string(),
                venue: Some(VenueId::BinanceSpot),
                decision: d.clone(),
                tail_cvar_99_pct: sym.tail_risk.cvar_99_pct,
            };
            let sizing = paper.size_candidate_portfolio(&candidate, &payload);
            let notional = match resolve_entry_notional(req.notional_usd, &sizing) {
                Ok(n) => n,
                Err(msg) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": msg,
                            "bindingConstraint": sizing.plan.binding_constraint
                        })),
                    )
                        .into_response();
                }
            };
            return match paper.open_position(
                sym.symbol.as_str(),
                Some(VenueId::BinanceSpot),
                d.action,
                notional,
                d.entry_price,
                d.stop_loss_price,
                d.take_profit_price,
                d.horizon_mins,
                fee_per_side,
                now_ms(),
            ) {
                Ok(_) => Json(paper.snapshot()).into_response(),
                Err(msg) => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": msg })),
                )
                    .into_response(),
            };
        }
    }

    // 2. Dynamic multi-venue instruments from EngineRegistry (BybitLinear, OkxSwap, etc.)
    let Ok(canon_sym) = Symbol::from_exchange_pair(&raw_sym) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Unknown or invalid symbol format" })),
        )
            .into_response();
    };

    let venue = if let Some(v) = requested_venue {
        v
    } else if let Some(v) = state.registry.resolve_venue_for_symbol(&canon_sym).await {
        v
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("Инструмент {canon_sym} не найден в каталоге") })),
        )
            .into_response();
    };

    let profile = state.hub.read().await.live_engines[0].decision_config.profile;
    let equity = state.paper.read().await.snapshot().equity_usd;

    let analytics = match state
        .registry
        .snapshot_instrument(venue, &canon_sym, profile, equity)
        .await
    {
        Ok(a) => a,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response();
        }
    };

    let d = &analytics.decision;
    if d.action == TradeAction::NoTrade {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Вход заблокирован Veto-фильтрами (NoTrade)",
                "vetoReasons": d.veto_reasons
            })),
        )
            .into_response();
    }

    let fee_per_side = (d.cost.fee_bps * 0.5).max(0.0);
    let payload = state.snap_rx.borrow().payload.clone();
    let mut paper = state.paper.write().await;
    let candidate = PortfolioCandidate {
        symbol: canon_sym.as_str().to_string(),
        venue: Some(venue),
        decision: d.clone(),
        tail_cvar_99_pct: analytics.tail_risk.cvar_99_pct,
    };
    let sizing = paper.size_candidate_portfolio(&candidate, &payload);
    let notional = match resolve_entry_notional(req.notional_usd, &sizing) {
        Ok(n) => n,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": msg,
                    "bindingConstraint": sizing.plan.binding_constraint
                })),
            )
                .into_response();
        }
    };
    match paper.open_position(
        canon_sym.as_str(),
        Some(venue),
        d.action,
        notional,
        d.entry_price,
        d.stop_loss_price,
        d.take_profit_price,
        d.horizon_mins,
        fee_per_side,
        now_ms(),
    ) {
        Ok(_) => Json(paper.snapshot()).into_response(),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

pub async fn post_paper_close(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ClosePaperRequest>,
) -> Response {
    if let Some(resp) = check_auth(&state, &headers) {
        return resp;
    }

    let pos_info = {
        let paper = state.paper.read().await;
        paper
            .open_positions
            .iter()
            .find(|p| p.id == req.id)
            .map(|p| (p.symbol.clone(), p.venue, p.side))
    };

    let exit_px = match pos_info {
        Some((symbol, venue, side)) => {
            if venue.is_none() || venue == Some(VenueId::BinanceSpot) {
                let payload = state.snap_rx.borrow().payload.clone();
                payload
                    .symbols
                    .iter()
                    .find(|s| s.symbol.as_str() == symbol)
                    .map(|sym| match side {
                        TradeAction::Long if sym.orderbook.best_bid > 0.0 => sym.orderbook.best_bid,
                        TradeAction::Short if sym.orderbook.best_ask > 0.0 => sym.orderbook.best_ask,
                        _ => sym.price,
                    })
                    .unwrap_or(0.0)
            } else if let (Some(v), Ok(canon_sym)) = (venue, Symbol::from_exchange_pair(&symbol)) {
                let key = InstrumentKey::new(v, canon_sym);
                if let Some(entry) = state.registry.engines.get(&key) {
                    let rt_arc = std::sync::Arc::clone(entry.value());
                    drop(entry);
                    let rt = rt_arc.read().await;
                    let ob = rt.engine.book.metrics();
                    match side {
                        TradeAction::Long if ob.best_bid > 0.0 => ob.best_bid,
                        TradeAction::Short if ob.best_ask > 0.0 => ob.best_ask,
                        _ => rt.engine.last_price,
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        None => 0.0,
    };

    let mut paper = state.paper.write().await;
    match paper.close_position_by_id(req.id, exit_px, "MANUAL", now_ms()) {
        Ok(_) => Json(paper.snapshot()).into_response(),
        Err(msg) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

pub async fn post_paper_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PaperConfigRequest>,
) -> Response {
    if let Some(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let mut paper = state.paper.write().await;
    if let Some(auto) = req.auto_trade {
        paper.auto_trade = auto;
    }
    if let Some(n) = req.order_notional_usd {
        if n.is_finite() {
            paper.order_notional_usd = n.clamp(50.0, 25_000.0);
        }
    }
    Json(paper.snapshot()).into_response()
}

pub async fn post_paper_reset(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(resp) = check_auth(&state, &headers) {
        return resp;
    }
    let mut paper = state.paper.write().await;
    paper.reset();
    Json(paper.snapshot()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paper_ledger_long_tp_and_short_sl_with_fees() {
        let mut ledger = PaperLedger::new();
        let t0 = 1_700_000_000_000u64;

        // Open $1,000 Long BTC at 50,000 with 10 bps fee/side ($1 entry fee)
        let pos = ledger
            .open_position(
                SymbolId::BTCUSDT.as_str(),
                Some(VenueId::BinanceSpot),
                TradeAction::Long,
                1_000.0,
                50_000.0,
                49_500.0,
                51_000.0,
                15,
                10.0,
                t0,
            )
            .expect("open long");
        assert!((pos.entry_fee_usd - 1.0).abs() < 1e-6);

        // Close at TP = 51,000 (+2% = +$20 gross, ~$2.02 total fees -> +$17.98 net)
        let closed = ledger
            .close_position_by_id(pos.id, 51_000.0, "TP", t0 + 60_000)
            .expect("close tp");
        assert_eq!(closed.exit_reason, "TP");
        assert!(closed.net_pnl_usd > 17.5 && closed.net_pnl_usd < 18.5);

        // Open $1,000 Short SUI-USDT (BybitLinear) at 2.0, hit SL at 2.04 (-2% = -$20 gross)
        let pos2 = ledger
            .open_position(
                "SUI-USDT",
                Some(VenueId::BybitLinear),
                TradeAction::Short,
                1_000.0,
                2.0,
                2.04,
                1.94,
                15,
                10.0,
                t0 + 120_000,
            )
            .expect("open short dynamic");
        assert_eq!(pos2.symbol, "SUI-USDT");
        assert_eq!(pos2.venue, Some(VenueId::BybitLinear));
        let closed2 = ledger
            .close_position_by_id(pos2.id, 2.04, "SL", t0 + 180_000)
            .expect("close sl");
        assert_eq!(closed2.exit_reason, "SL");
        assert!(closed2.net_pnl_usd < -21.0);

        let snap = ledger.snapshot();
        assert_eq!(snap.win_count, 1);
        assert_eq!(snap.loss_count, 1);
        assert!((snap.win_rate_pct - 50.0).abs() < 1e-6);
        assert!(snap.max_drawdown_pct > 0.1);
        assert!(snap.open_positions.is_empty());
        assert_eq!(snap.closed_trades.len(), 2);

        ledger.reset();
        let after_reset = ledger.snapshot();
        assert!((after_reset.equity_usd - INITIAL_CASH_USD).abs() < 1e-6);
        assert_eq!(after_reset.closed_trades.len(), 0);
    }

    #[test]
    fn test_paper_ledger_dynamic_quotes_mark_to_market_and_tp() {
        let mut ledger = PaperLedger::new();
        let t0 = 1_700_000_000_000u64;
        let sym = Symbol::new("TON-USDT").unwrap();
        let key = InstrumentKey::new(VenueId::OkxSwap, sym);

        let pos = ledger
            .open_position(
                "TON-USDT",
                Some(VenueId::OkxSwap),
                TradeAction::Long,
                1_000.0,
                5.0,
                4.9,
                5.1,
                15,
                5.0,
                t0,
            )
            .expect("open TON-USDT");
        assert_eq!(ledger.open_dynamic_keys(), vec![key.clone()]);

        // Mid-flight tick
        ledger.on_dynamic_quotes(
            &[DynamicQuote {
                key: key.clone(),
                best_bid: 5.05,
                best_ask: 5.06,
                last_price: 5.055,
            }],
            t0 + 10_000,
        );
        let snap = ledger.snapshot();
        assert_eq!(snap.open_positions.len(), 1);
        assert!(snap.open_positions[0].unrealized_pnl_usd > 0.0);

        // TP hit
        ledger.on_dynamic_quotes(
            &[DynamicQuote {
                key,
                best_bid: 5.11,
                best_ask: 5.12,
                last_price: 5.115,
            }],
            t0 + 20_000,
        );
        let snap2 = ledger.snapshot();
        assert!(snap2.open_positions.is_empty());
        assert_eq!(snap2.closed_trades.len(), 1);
        assert_eq!(snap2.closed_trades[0].id, pos.id);
        assert_eq!(snap2.closed_trades[0].exit_reason, "TP");
        assert_eq!(snap2.closed_trades[0].venue, Some(VenueId::OkxSwap));
    }

    #[test]
    fn test_paper_ledger_dynamic_timeout_without_fresh_quotes() {
        let mut ledger = PaperLedger::new();
        let t0 = 1_700_000_000_000u64;

        let pos = ledger
            .open_position(
                "NOT-USDT",
                Some(VenueId::OkxSwap),
                TradeAction::Long,
                1_000.0,
                0.01,
                0.009,
                0.012,
                5, // 5 minutes
                5.0,
                t0,
            )
            .expect("open NOT-USDT");

        // No fresh quotes arrive, but horizon expires -> must still close via TIMEOUT at mark_price
        ledger.on_dynamic_quotes(&[], t0 + 5 * 60_000);
        let snap = ledger.snapshot();
        assert!(snap.open_positions.is_empty());
        assert_eq!(snap.closed_trades.len(), 1);
        assert_eq!(snap.closed_trades[0].id, pos.id);
        assert_eq!(snap.closed_trades[0].exit_reason, "TIMEOUT");
        assert!((snap.closed_trades[0].exit_price - 0.01).abs() < 1e-12);
    }

    fn make_strong_long_decision(
        profile: ExecutionProfile,
        entry: f64,
        horizon_mins: usize,
        sigma_bps: f64,
        ev_gross_bps: f64,
    ) -> TradeDecision {
        let tp_bps = sigma_bps * 1.6;
        let sl_bps = sigma_bps;
        let fee_bps = 2.0 * profile.taker_fee_bps();
        let spread_bps = 1.0;
        let total_cost_bps = fee_bps + spread_bps;
        TradeDecision {
            profile,
            long_only: profile.is_long_only(),
            action: TradeAction::Long,
            candidate_side: TradeAction::Long,
            horizon_mins,
            entry_price: entry,
            stop_loss_price: entry * (1.0 - sl_bps / 10_000.0),
            take_profit_price: entry * (1.0 + tp_bps / 10_000.0),
            reward_risk_ratio: tp_bps / sl_bps,
            p_win: 0.62,
            horizon_sigma_bps: sigma_bps,
            expected_gross_bps: ev_gross_bps,
            cost: quant_core::ExecutionCostBreakdown {
                fee_bps,
                spread_bps,
                impact_bps: 0.0,
                total_cost_bps,
            },
            ev_net_bps: ev_gross_bps - total_cost_bps,
            model_name: "TestModel".into(),
            online_samples: 200,
            online_brier: 0.22,
            online_weights: [0.42, 0.24, 0.20, 0.14],
            veto_reasons: vec![],
            rationale: vec![],
        }
    }

    fn make_correlated_payload(
        profile: ExecutionProfile,
        cvar_99_pct: f64,
        sigma_bps: f64,
        ev_gross_bps: f64,
        rho: f64,
    ) -> MarketStatePayload {
        let hub = crate::ingest::EngineHub::new_bootstrapped();
        let mut payload = (*hub.current_payloads().0).clone();
        payload.cross_asset.correlation_symbols = vec![
            "BTC".into(),
            "ETH".into(),
            "SOL".into(),
            "BNB".into(),
        ];
        payload.cross_asset.correlation_matrix = vec![
            vec![1.0, rho, rho, rho],
            vec![rho, 1.0, rho, rho],
            vec![rho, rho, 1.0, rho],
            vec![rho, rho, rho, 1.0],
        ];
        let prices = [50_000.0, 3_000.0, 150.0, 600.0];
        for (sym, px) in payload.symbols.iter_mut().zip(prices.iter()) {
            sym.price = *px;
            sym.orderbook.best_bid = px * 0.9999;
            sym.orderbook.best_ask = px * 1.0001;
            sym.tail_risk.cvar_99_pct = cvar_99_pct;
            sym.decision = make_strong_long_decision(profile, *px, 15, sigma_bps, ev_gross_bps);
        }
        payload
    }

    #[test]
    fn test_portfolio_sizer_reduces_second_correlated_signal_and_blocks_cvar_exhaustion() {
        let t0 = 1_700_000_000_000u64;
        // High correlation (0.85) + 4.0% CVaR so single position takes a major slice of 3.0% portfolio CVaR
        let payload = make_correlated_payload(
            ExecutionProfile::BybitPerp,
            4.0,
            100.0,
            42.0,
            0.85,
        );
        let mut ledger = PaperLedger::new();

        // 1. First signal (BTCUSDT Long) on empty portfolio
        let btc_cand = PortfolioCandidate {
            symbol: "BTCUSDT".into(),
            venue: Some(VenueId::BinanceSpot),
            decision: payload.symbols[0].decision.clone(),
            tail_cvar_99_pct: payload.symbols[0].tail_risk.cvar_99_pct,
        };
        let sizing_first = ledger.size_candidate_portfolio(&btc_cand, &payload);
        assert!(
            sizing_first.notional_usd >= 1_000.0,
            "first signal should receive substantial notional, got {}",
            sizing_first.notional_usd
        );

        // Open first position at portfolio-sized notional
        let d0 = &payload.symbols[0].decision;
        ledger
            .open_position(
                "BTCUSDT",
                Some(VenueId::BinanceSpot),
                TradeAction::Long,
                sizing_first.notional_usd,
                d0.entry_price,
                d0.stop_loss_price,
                d0.take_profit_price,
                d0.horizon_mins,
                d0.cost.fee_bps * 0.5,
                t0,
            )
            .expect("open first BTC position");

        // 2. Second correlated signal (ETHUSDT Long, rho=0.85) must receive strictly smaller notional
        let eth_cand = PortfolioCandidate {
            symbol: "ETHUSDT".into(),
            venue: Some(VenueId::BinanceSpot),
            decision: payload.symbols[1].decision.clone(),
            tail_cvar_99_pct: payload.symbols[1].tail_risk.cvar_99_pct,
        };
        let sizing_second = ledger.size_candidate_portfolio(&eth_cand, &payload);
        assert!(
            sizing_second.notional_usd < sizing_first.notional_usd,
            "second correlated signal ({:.2}) must be strictly smaller than first ({:.2})",
            sizing_second.notional_usd,
            sizing_first.notional_usd
        );
        assert!((sizing_second.corr_matrix[0][1] - 0.85).abs() < 1e-6);

        // 3. Dynamic alt (BybitLinear:SUI-USDT) uses conservative 0.65 default correlation and PSD-safe matrix
        let sui_cand = PortfolioCandidate {
            symbol: "SUI-USDT".into(),
            venue: Some(VenueId::BybitLinear),
            decision: make_strong_long_decision(ExecutionProfile::BybitPerp, 2.0, 15, 100.0, 42.0),
            tail_cvar_99_pct: 4.0,
        };
        let sizing_sui = ledger.size_candidate_portfolio(&sui_cand, &payload);
        assert!((sizing_sui.corr_matrix[0][1] - DEFAULT_ALT_CRYPTO_CORR).abs() < 1e-6);
        assert!((sizing_sui.corr_matrix[0][0] - 1.0).abs() < 1e-9);
        assert!((sizing_sui.corr_matrix[1][1] - 1.0).abs() < 1e-9);
        assert!(is_spd_matrix(&sizing_sui.corr_matrix));
        assert!(sizing_sui.notional_usd < sizing_first.notional_usd);

        // 4. Exhaust portfolio CVaR (3.0%) with second large position -> third entry must be blocked (< $50)
        if sizing_second.notional_usd >= MIN_PORTFOLIO_NOTIONAL_USD {
            let d1 = &payload.symbols[1].decision;
            ledger
                .open_position(
                    "ETHUSDT",
                    Some(VenueId::BinanceSpot),
                    TradeAction::Long,
                    sizing_second.notional_usd,
                    d1.entry_price,
                    d1.stop_loss_price,
                    d1.take_profit_price,
                    d1.horizon_mins,
                    d1.cost.fee_bps * 0.5,
                    t0,
                )
                .expect("open second ETH position");
        }
        let sol_cand = PortfolioCandidate {
            symbol: "SOLUSDT".into(),
            venue: Some(VenueId::BinanceSpot),
            decision: payload.symbols[2].decision.clone(),
            tail_cvar_99_pct: payload.symbols[2].tail_risk.cvar_99_pct,
        };
        let sizing_third = ledger.size_candidate_portfolio(&sol_cand, &payload);
        assert!(
            sizing_third.notional_usd < MIN_PORTFOLIO_NOTIONAL_USD,
            "third correlated entry after CVaR exhaustion should be blocked (<$50), got {:.2}",
            sizing_third.notional_usd
        );
        let err = resolve_entry_notional(None, &sizing_third)
            .expect_err("resolve_entry_notional must reject when portfolio CVaR is exhausted");
        assert!(
            err.contains("Портфельный лимит CVaR/корреляции"),
            "unexpected rejection message: {err}"
        );

        // 5. Explicit req.notional_usd remains backward-compatible and clamps by equity * max_gross_leverage
        let explicit_ok = resolve_entry_notional(Some(500.0), &sizing_third).expect("explicit 500");
        assert!((explicit_ok - 500.0).abs() < 1e-6);
        let explicit_clamped =
            resolve_entry_notional(Some(99_999.0), &sizing_third).expect("explicit clamped");
        assert!(
            (explicit_clamped - sizing_third.max_explicit_notional_usd).abs() < 1e-6,
            "explicit notional must clamp to equity * max_gross_leverage"
        );
    }

    #[test]
    fn test_auto_trade_respects_portfolio_cvar_and_correlation_limits() {
        let t0 = 1_700_000_000_000u64;
        // All 4 Binance symbols fire simultaneous Long signals with 0.85 correlation and 4.5% CVaR
        let payload = make_correlated_payload(
            ExecutionProfile::BinanceSpot,
            4.5,
            90.0,
            45.0,
            0.85,
        );
        let mut ledger = PaperLedger::new();
        ledger.auto_trade = true;

        ledger.on_market_tick(&payload, t0);
        let snap = ledger.snapshot();
        assert!(
            !snap.open_positions.is_empty(),
            "auto_trade must open at least the first valid signal"
        );
        // With 4.5% CVaR per asset and 3.0% max portfolio CVaR, total weight cannot exceed 3.0 / 4.5 = 66.7%
        // so auto_trade must NOT blindly stack 4 correlated positions beyond the portfolio CVaR cap!
        let total_notional: f64 = snap.open_positions.iter().map(|p| p.notional_usd).sum();
        let total_cvar_pct = (total_notional / snap.initial_equity_usd) * 4.5;
        assert!(
            total_cvar_pct <= 3.0 + 1e-3,
            "auto_trade portfolio CVaR ({total_cvar_pct:.3}%) exceeded 3.0% limit (positions={})",
            snap.open_positions.len()
        );
        if snap.open_positions.len() >= 2 {
            assert!(
                snap.open_positions[1].notional_usd < snap.open_positions[0].notional_usd,
                "second auto_trade correlated position ({:.2}) must be smaller than first ({:.2})",
                snap.open_positions[1].notional_usd,
                snap.open_positions[0].notional_usd
            );
        }
    }
}
