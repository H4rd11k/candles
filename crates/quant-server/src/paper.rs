use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use quant_core::{
    sanitize_finite, ExecutionProfile, MarketStatePayload, SymbolId, TradeAction,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use crate::ingest::{now_ms, AppState};

const INITIAL_CASH_USD: f64 = 10_000.0;
const MAX_OPEN_POSITIONS: usize = 4;
const MAX_CLOSED_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperPosition {
    pub id: u64,
    pub symbol: SymbolId,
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
    pub symbol: SymbolId,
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

    pub fn has_open_symbol(&self, symbol: SymbolId) -> bool {
        self.open_positions.iter().any(|p| p.symbol == symbol)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_position(
        &mut self,
        symbol: SymbolId,
        side: TradeAction,
        notional_usd: f64,
        entry_price: f64,
        stop_loss_price: f64,
        take_profit_price: f64,
        horizon_mins: usize,
        fee_bps_per_side: f64,
        now_ms: u64,
    ) -> Result<PaperPosition, String> {
        if side == TradeAction::NoTrade {
            return Err("Нельзя открыть сделку при сигнале NoTrade".into());
        }
        if self.open_positions.len() >= MAX_OPEN_POSITIONS {
            return Err(format!("Достигнут лимит открытых позиций ({MAX_OPEN_POSITIONS})"));
        }
        if self.has_open_symbol(symbol) {
            return Err(format!("По {} уже есть открытая Paper-позиция", symbol.short_name()));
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

    /// Marks all open positions to market, triggers SL / TP / 15m Timeout, and optionally auto-enters valid signals.
    pub fn on_market_tick(&mut self, payload: &MarketStatePayload, now_ms: u64) {
        let mut to_close: Vec<(u64, f64, &'static str)> = Vec::new();

        for pos in &mut self.open_positions {
            let Some(sym) = payload.symbols.iter().find(|s| s.symbol == pos.symbol) else {
                continue;
            };
            // Conservative executable exit price: best_bid for Long, best_ask for Short
            let exec_exit = match pos.side {
                TradeAction::Long => {
                    if sym.orderbook.best_bid > 0.0 {
                        sym.orderbook.best_bid
                    } else {
                        sym.price
                    }
                }
                TradeAction::Short => {
                    if sym.orderbook.best_ask > 0.0 {
                        sym.orderbook.best_ask
                    } else {
                        sym.price
                    }
                }
                TradeAction::NoTrade => sym.price,
            };
            if !exec_exit.is_finite() || exec_exit <= 0.0 {
                continue;
            }
            pos.mark_price = exec_exit;
            let gross = match pos.side {
                TradeAction::Long => (exec_exit - pos.entry_price) * pos.qty,
                TradeAction::Short => (pos.entry_price - exec_exit) * pos.qty,
                TradeAction::NoTrade => 0.0,
            };
            let est_exit_fee = (pos.notional_usd + gross).max(0.0) * (pos.fee_bps_per_side / 10_000.0);
            pos.unrealized_pnl_usd = sanitize_finite(gross - pos.entry_fee_usd - est_exit_fee, 0.0);
            pos.unrealized_pnl_bps = sanitize_finite((pos.unrealized_pnl_usd / pos.notional_usd) * 10_000.0, 0.0);

            // Check SL first (conservative), then TP, then Horizon Timeout
            let hit_sl = match pos.side {
                TradeAction::Long => pos.stop_loss_price > 0.0 && exec_exit <= pos.stop_loss_price,
                TradeAction::Short => pos.stop_loss_price > 0.0 && exec_exit >= pos.stop_loss_price,
                TradeAction::NoTrade => false,
            };
            let hit_tp = match pos.side {
                TradeAction::Long => pos.take_profit_price > 0.0 && exec_exit >= pos.take_profit_price,
                TradeAction::Short => pos.take_profit_price > 0.0 && exec_exit <= pos.take_profit_price,
                TradeAction::NoTrade => false,
            };

            if hit_sl {
                to_close.push((pos.id, exec_exit, "SL"));
            } else if hit_tp {
                to_close.push((pos.id, exec_exit, "TP"));
            } else if now_ms >= pos.expires_at_ms {
                to_close.push((pos.id, exec_exit, "TIMEOUT"));
            }
        }

        for (id, exit_px, reason) in to_close {
            let _ = self.close_position_by_id(id, exit_px, reason, now_ms);
        }

        // Optional Auto-Paper execution of strictly validated (non-vetoed) TradeDecisions
        if self.auto_trade {
            for sym in &payload.symbols {
                let d = &sym.decision;
                if d.action != TradeAction::NoTrade && !self.has_open_symbol(sym.symbol) {
                    let fee_per_side = (d.cost.fee_bps * 0.5).max(0.0);
                    let _ = self.open_position(
                        sym.symbol,
                        d.action,
                        self.order_notional_usd,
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
    pub symbol: SymbolId,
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
    let payload = state.snap_rx.borrow().payload.clone();
    let Some(sym) = payload.symbols.iter().find(|s| s.symbol == req.symbol) else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "Unknown symbol" }))).into_response();
    };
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
    let default_notional = if sym.position_plan.notional_usd >= 50.0 {
        sym.position_plan.notional_usd
    } else {
        paper.order_notional_usd
    };
    let notional = req.notional_usd.unwrap_or(default_notional);
    match paper.open_position(
        sym.symbol,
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
        Err(msg) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": msg }))).into_response(),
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
    let payload = state.snap_rx.borrow().payload.clone();
    let mut paper = state.paper.write().await;
    let exit_px = paper
        .open_positions
        .iter()
        .find(|p| p.id == req.id)
        .and_then(|pos| {
            payload.symbols.iter().find(|s| s.symbol == pos.symbol).map(|sym| match pos.side {
                TradeAction::Long if sym.orderbook.best_bid > 0.0 => sym.orderbook.best_bid,
                TradeAction::Short if sym.orderbook.best_ask > 0.0 => sym.orderbook.best_ask,
                _ => sym.price,
            })
        })
        .unwrap_or(0.0);

    match paper.close_position_by_id(req.id, exit_px, "MANUAL", now_ms()) {
        Ok(_) => Json(paper.snapshot()).into_response(),
        Err(msg) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": msg }))).into_response(),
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
                SymbolId::BTCUSDT,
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

        // Open $1,000 Short ETH at 2,000, hit SL at 2,040 (-2% = -$20 gross, ~$1.98 fees -> ~-$21.98 net)
        let pos2 = ledger
            .open_position(
                SymbolId::ETHUSDT,
                TradeAction::Short,
                1_000.0,
                2_000.0,
                2_040.0,
                1_940.0,
                15,
                10.0,
                t0 + 120_000,
            )
            .expect("open short");
        let closed2 = ledger
            .close_position_by_id(pos2.id, 2_040.0, "SL", t0 + 180_000)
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
}
