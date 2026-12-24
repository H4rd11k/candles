//! Proactive server-side signal alerts: background monitor + ring buffer + optional Telegram push.

use axum::{
    extract::{Query, State},
    response::IntoResponse,
    Json,
};
use quant_core::{ExecutionProfile, TradeAction, TradeDecision, VenueId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::ingest::{now_ms, SnapshotBundle};
use crate::registry::EngineRegistry;

pub const MAX_ALERTS: usize = 100;
pub const DEFAULT_COOLDOWN_SECS: u64 = 15 * 60;
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const TELEGRAM_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LIMIT: usize = MAX_ALERTS;
const DEFAULT_LIMIT: usize = 20;
const MAX_TELEGRAM_RATIONALE: usize = 3;
const SIZING_EQUITY_USD: f64 = 10_000.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalAlert {
    pub id: u64,
    pub ts_ms: u64,
    pub venue: String,
    pub symbol: String,
    pub profile: ExecutionProfile,
    pub action: TradeAction,
    pub entry_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub reward_risk_ratio: f64,
    pub p_win: f64,
    pub ev_net_bps: f64,
    pub total_cost_bps: f64,
    pub recommended_notional_usd: f64,
    pub rationale: Vec<String>,
    pub telegram_sent: bool,
}

/// `TradeAction` (quant-core) does not implement `Hash`, so the cooldown map uses this
/// local mirror of the side as the third key component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SideKey {
    Long,
    Short,
    NoTrade,
}

impl From<TradeAction> for SideKey {
    fn from(a: TradeAction) -> Self {
        match a {
            TradeAction::Long => SideKey::Long,
            TradeAction::Short => SideKey::Short,
            TradeAction::NoTrade => SideKey::NoTrade,
        }
    }
}

type CooldownKey = (String, String, SideKey);

pub struct SignalAlertHub {
    buffer: RwLock<VecDeque<SignalAlert>>,
    cooldowns: RwLock<HashMap<CooldownKey, u64>>,
    cooldown_ms: u64,
    next_id: AtomicU64,
    telegram_enabled: bool,
}

impl SignalAlertHub {
    pub fn new(telegram_enabled: bool) -> Self {
        let secs = std::env::var("SIGNAL_ALERT_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_COOLDOWN_SECS);
        Self::with_cooldown_secs(secs, telegram_enabled)
    }

    pub fn with_cooldown_secs(secs: u64, telegram_enabled: bool) -> Self {
        Self {
            buffer: RwLock::new(VecDeque::with_capacity(MAX_ALERTS)),
            cooldowns: RwLock::new(HashMap::new()),
            cooldown_ms: secs.saturating_mul(1000),
            next_id: AtomicU64::new(1),
            telegram_enabled,
        }
    }

    pub fn cooldown_secs(&self) -> u64 {
        self.cooldown_ms / 1000
    }

    pub fn telegram_enabled(&self) -> bool {
        self.telegram_enabled
    }

    /// Records the alert unless the same (venue, symbol, action) fired within the cooldown.
    /// Returns the stored alert (with assigned id) when accepted.
    pub fn try_record(&self, mut alert: SignalAlert) -> Option<SignalAlert> {
        let key: CooldownKey = (
            alert.venue.clone(),
            alert.symbol.clone(),
            alert.action.into(),
        );
        {
            let mut cd = self.cooldowns.write().unwrap_or_else(|e| e.into_inner());
            if let Some(&last) = cd.get(&key) {
                if alert.ts_ms.saturating_sub(last) < self.cooldown_ms {
                    return None;
                }
            }
            cd.insert(key, alert.ts_ms);
            // Bound the map: drop expired entries once it grows.
            if cd.len() > 1024 {
                let (now, ttl) = (alert.ts_ms, self.cooldown_ms);
                cd.retain(|_, &mut t| now.saturating_sub(t) < ttl);
            }
        }
        alert.id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = self.buffer.write().unwrap_or_else(|e| e.into_inner());
        while buf.len() >= MAX_ALERTS {
            buf.pop_front();
        }
        buf.push_back(alert.clone());
        Some(alert)
    }

    pub fn mark_telegram_sent(&self, id: u64) {
        let mut buf = self.buffer.write().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = buf.iter_mut().find(|a| a.id == id) {
            a.telegram_sent = true;
        }
    }

    /// Newest first.
    pub fn latest(&self, limit: usize) -> Vec<SignalAlert> {
        let buf = self.buffer.read().unwrap_or_else(|e| e.into_inner());
        buf.iter().rev().take(limit).cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.buffer.read().unwrap_or_else(|e| e.into_inner()).len()
    }
}

// ============================================================================
// HTTP
// ============================================================================

#[derive(Deserialize)]
pub struct AlertsQuery {
    limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AlertsResponse {
    count: usize,
    telegram_enabled: bool,
    cooldown_secs: u64,
    items: Vec<SignalAlert>,
}

pub async fn get_signal_alerts(
    State(hub): State<Arc<SignalAlertHub>>,
    Query(q): Query<AlertsQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let items = hub.latest(limit);
    Json(AlertsResponse {
        count: items.len(),
        telegram_enabled: hub.telegram_enabled(),
        cooldown_secs: hub.cooldown_secs(),
        items,
    })
}

// ============================================================================
// Telegram
// ============================================================================

#[derive(Clone)]
struct TelegramConfig {
    token: String,
    chat_id: String,
}

impl TelegramConfig {
    fn from_env() -> Option<Self> {
        let get = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Some(Self {
            token: get("TELEGRAM_BOT_TOKEN")?,
            chat_id: get("TELEGRAM_CHAT_ID")?,
        })
    }
}

/// Adaptive price precision: 2 decimals for >= 1000, 4 for >= 1,
/// and 4 significant digits for sub-dollar prices (e.g. 0.0004123 -> 7 decimals).
pub fn price_decimals(price: f64) -> usize {
    let p = price.abs();
    if !p.is_finite() || p == 0.0 {
        return 2;
    }
    if p >= 1000.0 {
        2
    } else if p >= 1.0 {
        4
    } else {
        let mag = p.log10().floor() as i32; // negative
        (3 - mag).clamp(4, 10) as usize
    }
}

pub fn fmt_price(price: f64) -> String {
    format!("{:.*}", price_decimals(price), price)
}

fn base_asset(symbol: &str) -> String {
    let s = symbol.trim();
    for suffix in ["-USDT", "USDT", "-USD"] {
        if let Some(b) = s.strip_suffix(suffix) {
            if !b.is_empty() {
                return b.to_string();
            }
        }
    }
    s.to_string()
}

pub fn format_telegram_card(a: &SignalAlert) -> String {
    let (icon, side) = match a.action {
        TradeAction::Long => ("🟢", "LONG"),
        TradeAction::Short => ("🔴", "SHORT"),
        TradeAction::NoTrade => ("⚪", "NO TRADE"),
    };
    let mut s = format!(
        "{icon} {side} {base} · {venue}\n\
         Profile: {profile:?}\n\
         Entry: {entry}\n\
         Stop-loss: {sl}\n\
         Take-profit: {tp}\n\
         R:R {rr:.2} · P(win) {pw:.1}%\n\
         EV net: {ev:+.1} bps (costs {cost:.1} bps)\n\
         Size: ${notional:.0}",
        base = base_asset(&a.symbol),
        venue = a.venue,
        profile = a.profile,
        entry = fmt_price(a.entry_price),
        sl = fmt_price(a.stop_loss_price),
        tp = fmt_price(a.take_profit_price),
        rr = a.reward_risk_ratio,
        pw = a.p_win * 100.0,
        ev = a.ev_net_bps,
        cost = a.total_cost_bps,
        notional = a.recommended_notional_usd,
    );
    if !a.rationale.is_empty() {
        s.push_str("\n\nWhy:");
        for r in a.rationale.iter().take(MAX_TELEGRAM_RATIONALE) {
            s.push_str("\n• ");
            s.push_str(r);
        }
    }
    s
}

async fn send_telegram(client: &reqwest::Client, cfg: &TelegramConfig, text: &str) -> bool {
    let url = format!("https://api.telegram.org/bot{}/sendMessage", cfg.token);
    let body = serde_json::json!({
        "chat_id": cfg.chat_id,
        "text": text,
        "disable_web_page_preview": true,
    });
    match client.post(url).json(&body).send().await {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            warn!("Telegram sendMessage rejected: HTTP {}", resp.status());
            false
        }
        Err(e) => {
            // `without_url` strips the request URL, which embeds the bot token.
            warn!("Telegram sendMessage failed: {}", e.without_url());
            false
        }
    }
}

// ============================================================================
// Background monitor
// ============================================================================

fn venue_label(v: VenueId) -> String {
    v.as_str().to_string()
}

fn profile_for_venue(v: VenueId) -> ExecutionProfile {
    match v {
        VenueId::OkxSwap => ExecutionProfile::OkxSwap,
        VenueId::BinanceSpot | VenueId::BybitSpot => ExecutionProfile::BinanceSpot,
        _ => ExecutionProfile::BybitPerp,
    }
}

/// Builds an alert candidate from a decision, or `None` if it is not actionable.
fn candidate_from_decision(
    venue: &str,
    symbol: &str,
    d: &TradeDecision,
    notional_usd: f64,
    ts_ms: u64,
) -> Option<SignalAlert> {
    if d.action == TradeAction::NoTrade {
        return None;
    }
    let min_ev = d.profile.to_decision_config().min_ev_bps;
    if !d.ev_net_bps.is_finite() || d.ev_net_bps < min_ev {
        return None;
    }
    if !d.entry_price.is_finite() || d.entry_price <= 0.0 {
        return None;
    }
    Some(SignalAlert {
        id: 0,
        ts_ms,
        venue: venue.to_string(),
        symbol: symbol.to_string(),
        profile: d.profile,
        action: d.action,
        entry_price: d.entry_price,
        stop_loss_price: d.stop_loss_price,
        take_profit_price: d.take_profit_price,
        reward_risk_ratio: d.reward_risk_ratio,
        p_win: d.p_win,
        ev_net_bps: d.ev_net_bps,
        total_cost_bps: d.cost.total_cost_bps,
        recommended_notional_usd: if notional_usd.is_finite() { notional_usd.abs() } else { 0.0 },
        rationale: d.rationale.clone(),
        telegram_sent: false,
    })
}

fn collect_candidates(
    snap_rx: &watch::Receiver<SnapshotBundle>,
    registry: &EngineRegistry,
    now: u64,
) -> Vec<SignalAlert> {
    let mut out = Vec::new();

    // 1. Binance live pairs (cheap: pre-computed payload behind the watch channel)
    let live = snap_rx.borrow().live_payload.clone();
    if live.feed_status != "stale" {
        for s in &live.symbols {
            if let Some(c) = candidate_from_decision(
                VenueId::BinanceSpot.as_str(),
                s.symbol.as_str(),
                &s.decision,
                s.position_plan.notional_usd,
                now,
            ) {
                out.push(c);
            }
        }
    }

    // 2. Dynamic instruments — never wait on a lock held by a writer
    let arcs: Vec<_> = registry
        .engines
        .iter()
        .map(|e| Arc::clone(e.value()))
        .collect();
    for arc in arcs {
        let Ok(mut rt) = arc.try_write() else {
            continue;
        };
        let key = rt.engine.meta.key.clone();
        let snap = rt
            .engine
            .snapshot(now, profile_for_venue(key.venue), SIZING_EQUITY_USD);
        drop(rt);
        if snap.last_tick_ms == 0 || now.saturating_sub(snap.last_tick_ms) > 30_000 {
            continue; // stale feed — do not alert on old data
        }
        if let Some(c) = candidate_from_decision(
            &venue_label(key.venue),
            key.symbol.as_str(),
            &snap.decision,
            snap.position_plan.notional_usd,
            now,
        ) {
            out.push(c);
        }
    }
    out
}

pub fn spawn_signal_alerts(
    hub: Arc<SignalAlertHub>,
    snap_rx: watch::Receiver<SnapshotBundle>,
    registry: Arc<EngineRegistry>,
) {
    let telegram = TelegramConfig::from_env();
    let tg_client = telegram.as_ref().and_then(|_| {
        reqwest::Client::builder()
            .timeout(TELEGRAM_TIMEOUT)
            .build()
            .ok()
    });

    tokio::spawn(async move {
        let mut iv = tokio::time::interval(SCAN_INTERVAL);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            iv.tick().await;
            let now = now_ms();
            for cand in collect_candidates(&snap_rx, &registry, now) {
                let Some(alert) = hub.try_record(cand) else {
                    continue;
                };
                info!(
                    "Signal alert #{}: {:?} {} {} entry={} ev_net={:.1}bps p_win={:.1}%",
                    alert.id,
                    alert.action,
                    alert.venue,
                    alert.symbol,
                    fmt_price(alert.entry_price),
                    alert.ev_net_bps,
                    alert.p_win * 100.0
                );
                if let (Some(cfg), Some(c)) = (telegram.clone(), tg_client.clone()) {
                    let hub = hub.clone();
                    // Detached so a slow Telegram never delays the next scan
                    tokio::spawn(async move {
                        let text = format_telegram_card(&alert);
                        if send_telegram(&c, &cfg, &text).await {
                            hub.mark_telegram_sent(alert.id);
                        }
                    });
                }
            }
        }
    });
}

/// True when both Telegram env vars are present and non-empty.
pub fn telegram_configured() -> bool {
    TelegramConfig::from_env().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(venue: &str, symbol: &str, action: TradeAction, ts_ms: u64) -> SignalAlert {
        SignalAlert {
            id: 0,
            ts_ms,
            venue: venue.into(),
            symbol: symbol.into(),
            profile: ExecutionProfile::BybitPerp,
            action,
            entry_price: 65_432.1,
            stop_loss_price: 64_900.0,
            take_profit_price: 66_800.55,
            reward_risk_ratio: 2.57,
            p_win: 0.583,
            ev_net_bps: 12.34,
            total_cost_bps: 11.0,
            recommended_notional_usd: 1_250.0,
            rationale: vec!["CVD surge".into(), "OBI +0.4".into()],
            telegram_sent: false,
        }
    }

    #[test]
    fn cooldown_dedups_then_expires() {
        let hub = SignalAlertHub::with_cooldown_secs(900, false);
        let t0 = 1_000_000;
        assert!(hub.try_record(alert("Binance", "BTCUSDT", TradeAction::Long, t0)).is_some());
        // Same key inside cooldown: dropped
        assert!(hub
            .try_record(alert("Binance", "BTCUSDT", TradeAction::Long, t0 + 899_999))
            .is_none());
        // Different side / symbol / venue are independent
        assert!(hub.try_record(alert("Binance", "BTCUSDT", TradeAction::Short, t0 + 1)).is_some());
        assert!(hub.try_record(alert("Binance", "ETHUSDT", TradeAction::Long, t0 + 1)).is_some());
        assert!(hub.try_record(alert("OkxSwap", "BTC-USDT", TradeAction::Long, t0 + 1)).is_some());
        // After expiry: passes again
        assert!(hub
            .try_record(alert("Binance", "BTCUSDT", TradeAction::Long, t0 + 900_000))
            .is_some());
        assert_eq!(hub.len(), 5);
    }

    #[test]
    fn ring_buffer_is_capped_and_newest_first() {
        let hub = SignalAlertHub::with_cooldown_secs(0, false);
        for i in 0..(MAX_ALERTS as u64 + 25) {
            let a = hub.try_record(alert("Binance", "BTCUSDT", TradeAction::Long, 1_000 + i));
            assert!(a.is_some());
        }
        assert_eq!(hub.len(), MAX_ALERTS);
        let items = hub.latest(1000);
        assert_eq!(items.len(), MAX_ALERTS);
        assert_eq!(items[0].id, MAX_ALERTS as u64 + 25);
        assert_eq!(items.last().unwrap().id, 26);
        assert_eq!(hub.latest(5).len(), 5);
    }

    #[test]
    fn mark_telegram_sent_updates_item() {
        let hub = SignalAlertHub::with_cooldown_secs(60, true);
        let a = hub
            .try_record(alert("Binance", "SOLUSDT", TradeAction::Short, 5))
            .unwrap();
        hub.mark_telegram_sent(a.id);
        assert!(hub.latest(1)[0].telegram_sent);
    }

    #[test]
    fn adaptive_price_precision() {
        assert_eq!(fmt_price(65_432.1), "65432.10");
        assert_eq!(fmt_price(3.14159), "3.1416");
        assert_eq!(fmt_price(0.5), "0.5000");
        assert_eq!(fmt_price(0.0004123), "0.0004123");
        assert_eq!(fmt_price(0.0), "0.00");
    }

    #[test]
    fn telegram_card_btc_and_not() {
        let card = format_telegram_card(&alert("Binance", "BTCUSDT", TradeAction::Long, 1));
        assert!(card.starts_with("🟢 LONG BTC · Binance"));
        assert!(card.contains("Entry: 65432.10"));
        assert!(card.contains("Stop-loss: 64900.00"));
        assert!(card.contains("Take-profit: 66800.55"));
        assert!(card.contains("R:R 2.57 · P(win) 58.3%"));
        assert!(card.contains("EV net: +12.3 bps (costs 11.0 bps)"));
        assert!(card.contains("Size: $1250"));
        assert!(card.contains("• CVD surge"));

        let mut not = alert("OkxSwap", "NOT-USDT", TradeAction::Short, 1);
        not.entry_price = 0.0004123;
        not.stop_loss_price = 0.0004210;
        not.take_profit_price = 0.0003950;
        let card = format_telegram_card(&not);
        assert!(card.starts_with("🔴 SHORT NOT · OkxSwap"));
        assert!(card.contains("Entry: 0.0004123"));
        assert!(card.contains("Stop-loss: 0.0004210"));
        assert!(card.contains("Take-profit: 0.0003950"));
    }

    #[test]
    fn no_trade_and_low_ev_filtered() {
        // Build a decision through serde to avoid depending on construction details.
        let mk = |action: &str, ev: f64, entry: f64| -> TradeDecision {
            serde_json::from_value(serde_json::json!({
                "profile": "BybitPerp", "longOnly": false, "action": action,
                "candidateSide": "Long", "horizonMins": 15, "entryPrice": entry,
                "stopLossPrice": 1.0, "takeProfitPrice": 3.0, "rewardRiskRatio": 2.0,
                "pWin": 0.6, "horizonSigmaBps": 10.0, "expectedGrossBps": 20.0,
                "cost": {"feeBps": 1.0, "spreadBps": 1.0, "impactBps": 1.0, "totalCostBps": 3.0},
                "evNetBps": ev, "modelName": "t", "onlineSamples": 0, "onlineBrier": 0.0,
                "onlineWeights": [0.0, 0.0, 0.0, 0.0], "vetoReasons": [], "rationale": []
            }))
            .expect("decision json")
        };
        assert!(candidate_from_decision("V", "S", &mk("NoTrade", 50.0, 2.0), 1.0, 1).is_none());
        assert!(candidate_from_decision("V", "S", &mk("Long", -5.0, 2.0), 1.0, 1).is_none());
        assert!(candidate_from_decision("V", "S", &mk("Long", 50.0, 0.0), 1.0, 1).is_none());
        assert!(candidate_from_decision("V", "S", &mk("Long", 50.0, 2.0), 1.0, 1).is_some());
    }
}
