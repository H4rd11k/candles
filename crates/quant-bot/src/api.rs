use std::fmt;
use std::time::Duration;

use reqwest::header::COOKIE;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const HTTP_TIMEOUT_SECS: u64 = 6;

#[derive(Debug, Clone)]
pub enum ApiError {
    Network(String),
    HttpStatus { status: u16, body: String },
    Parse(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Network(msg) => write!(f, "network error: {msg}"),
            ApiError::HttpStatus { status, body } => {
                if body.is_empty() {
                    write!(f, "HTTP {status}")
                } else {
                    write!(f, "HTTP {status}: {body}")
                }
            }
            ApiError::Parse(msg) => write!(f, "invalid JSON payload: {msg}"),
        }
    }
}

impl std::error::Error for ApiError {}

// ============================================================================
// Typed API Response Models (aligned with quant-server JSON contracts)
// ============================================================================

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HealthStatus {
    pub mode: String,
    pub feed_status: String,
    pub live_age_ms: Option<u64>,
    pub ws_clients: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactDecision {
    pub action: String,
    pub ev_net_bps: f64,
    #[allow(dead_code)]
    pub p_win: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WidgetSymbolRow {
    pub symbol: String,
    pub price: f64,
    #[serde(alias = "change24h")]
    pub change_24h_pct: f64,
    #[serde(alias = "regime")]
    pub regime_label: String,
    #[serde(alias = "action")]
    pub decision_action: Option<String>,
    pub ev_net_bps: Option<f64>,
    pub decision: Option<CompactDecision>,
}

impl WidgetSymbolRow {
    pub fn effective_action(&self) -> &str {
        if let Some(a) = self.decision_action.as_deref() {
            if !a.is_empty() {
                return a;
            }
        }
        if let Some(d) = self.decision.as_ref() {
            if !d.action.is_empty() {
                return &d.action;
            }
        }
        "NoTrade"
    }

    pub fn effective_ev_net_bps(&self) -> Option<f64> {
        self.ev_net_bps
            .or_else(|| self.decision.as_ref().map(|d| d.ev_net_bps))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WidgetSummary {
    #[allow(dead_code)]
    pub mode: String,
    #[allow(dead_code)]
    pub feed_status: String,
    #[serde(alias = "items", alias = "assets")]
    pub symbols: Vec<WidgetSymbolRow>,
}

#[derive(Debug, Clone, Default)]
pub struct WatchlistItem {
    pub venue: String,
    pub symbol: String,
    pub price: f64,
    pub change_24h_pct: f64,
    pub regime_label: String,
    pub decision_action: String,
    pub ev_net_bps: Option<f64>,
}

impl WatchlistItem {
    pub fn effective_action(&self) -> &str {
        if !self.decision_action.is_empty() {
            &self.decision_action
        } else {
            "NoTrade"
        }
    }

    pub fn effective_ev_net_bps(&self) -> Option<f64> {
        self.ev_net_bps
    }
}

#[derive(Debug, Clone, Default)]
pub struct WatchlistStrip {
    pub bybit_connected: bool,
    pub okx_connected: bool,
    pub items: Vec<WatchlistItem>,
}

#[derive(Debug, Clone, Default)]
pub struct InstrumentSearchItem {
    pub venue: String,
    pub symbol: String,
    pub price: Option<f64>,
    pub change_24h_pct: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OrderBookView {
    pub spread_bps: f64,
    #[allow(dead_code)]
    pub obi_l5: f64,
    #[allow(dead_code)]
    pub spoofing_churn_score: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OrderFlowView {
    pub vpin: f64,
    #[allow(dead_code)]
    pub cvd_1m: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegimeView {
    pub hurst_rs: f64,
    #[allow(dead_code)]
    pub garch_sigma_pct: f64,
    #[allow(dead_code)]
    pub permutation_entropy: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DerivativesView {
    pub funding_rate_pct: f64,
    pub annualized_funding_pct: f64,
    pub open_interest: f64,
    pub oi_change_pct: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CostBreakdownView {
    pub total_cost_bps: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionView {
    pub action: String,
    #[allow(dead_code)]
    pub candidate_side: String,
    pub horizon_mins: usize,
    pub entry_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub reward_risk_ratio: f64,
    pub p_win: f64,
    pub expected_gross_bps: f64,
    pub ev_net_bps: f64,
    #[serde(alias = "beBps", alias = "breakEvenBps", alias = "breakevenCostBps")]
    pub breakeven_bps: Option<f64>,
    pub cost: CostBreakdownView,
    pub veto_reasons: Vec<String>,
    #[allow(dead_code)]
    pub rationale: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PositionPlanView {
    pub allocation_pct: f64,
    pub notional_usd: f64,
    pub risk_to_stop_usd: f64,
    pub binding_constraint: String,
}

#[derive(Debug, Clone, Default)]
pub struct InstrumentDetail {
    pub venue: String,
    pub symbol: String,
    pub price: f64,
    pub change_24h_pct: f64,
    pub regime_label: String,
    pub confidence_quality: f64,
    pub orderbook: Option<OrderBookView>,
    pub orderflow: Option<OrderFlowView>,
    pub regime: Option<RegimeView>,
    pub derivatives: Option<DerivativesView>,
    pub decision: Option<DecisionView>,
    pub position_plan: Option<PositionPlanView>,
}

#[derive(Debug, Clone, Default)]
pub struct PaperPosition {
    pub id: String,
    pub venue: String,
    pub symbol: String,
    pub side: String,
    pub entry_price: f64,
    pub mark_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub notional_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub unrealized_pnl_pct: f64,
}

#[derive(Debug, Clone, Default)]
pub struct PaperClosedTrade {
    pub id: String,
    pub symbol: String,
    pub side: String,
    pub realized_pnl_usd: f64,
    pub realized_pnl_pct: f64,
    pub exit_reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct PaperState {
    pub equity_usd: f64,
    pub total_pnl_usd: f64,
    pub total_pnl_pct: f64,
    pub realized_pnl_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub win_rate_pct: f64,
    pub profit_factor: f64,
    pub max_drawdown_pct: f64,
    pub profile: Option<String>,
    pub open_positions: Vec<PaperPosition>,
    pub closed_trades: Vec<PaperClosedTrade>,
}

#[derive(Debug, Clone)]
pub struct PaperOpenResponse {
    pub id: String,
    pub symbol: String,
    pub venue: String,
    pub side: String,
    pub entry_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub notional_usd: f64,
}

#[derive(Debug, Clone)]
pub enum PaperOpenResult {
    Opened(PaperOpenResponse),
    Vetoed {
        message: String,
        veto_reasons: Vec<String>,
    },
    Unauthorized(String),
}

#[derive(Debug, Clone)]
pub struct PaperCloseResponse {
    pub id: String,
    pub symbol: String,
    pub realized_pnl_usd: f64,
    pub realized_pnl_pct: f64,
}

#[derive(Debug, Clone)]
pub enum PaperCloseResult {
    Closed(PaperCloseResponse),
    Rejected(String),
    Unauthorized(String),
}

#[derive(Debug, Clone)]
pub enum ProfileSetResult {
    Updated { profile: String },
    Rejected(String),
    Unauthorized(String),
}

#[derive(Debug, Clone, Default)]
pub struct SignalAlert {
    pub id: u64,
    pub venue: String,
    pub symbol: String,
    pub action: String,
    pub entry_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub p_win: f64,
    pub reward_risk_ratio: f64,
    pub ev_net_bps: f64,
    pub total_cost_bps: f64,
    pub horizon_mins: usize,
    pub regime_label: String,
    pub allocation_pct: Option<f64>,
    pub notional_usd: Option<f64>,
    pub rationale: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum SignalsPollResult {
    Available(Vec<SignalAlert>),
    NotAvailable,
}

// ============================================================================
// HTTP Client Implementation
// ============================================================================

#[derive(Clone)]
pub struct QuantApiClient {
    http: Client,
    base_url: String,
    cookie: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PaperOpenRequest<'a> {
    symbol: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    venue: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notional_usd: Option<f64>,
}

#[derive(Serialize)]
struct PaperCloseRequest {
    id: u64,
}

#[derive(Serialize)]
struct SetProfileRequest<'a> {
    profile: &'a str,
}

impl QuantApiClient {
    pub fn new(base_url: String, cookie: Option<String>) -> Result<Self, ApiError> {
        let http = Client::builder()
            .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
            .build()
            .map_err(|e| ApiError::Network(e.to_string()))?;

        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            cookie,
        })
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if let Some(cookie) = self.cookie.as_deref() {
            req.header(COOKIE, cookie)
        } else {
            req
        }
    }

    async fn send_json_value(&self, req: RequestBuilder) -> Result<(StatusCode, Value), ApiError> {
        let resp = self
            .apply_auth(req)
            .send()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        if text.trim().is_empty() {
            return Ok((status, Value::Null));
        }
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => Ok((status, v)),
            Err(_) if !status.is_success() => Ok((status, Value::String(text))),
            Err(e) => Err(ApiError::Parse(e.to_string())),
        }
    }

    pub async fn get_health(&self) -> Result<HealthStatus, ApiError> {
        let url = format!("{}/healthz", self.base_url);
        let (status, val) = self.send_json_value(self.http.get(&url)).await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        serde_json::from_value(val).map_err(|e| ApiError::Parse(e.to_string()))
    }

    pub async fn get_widget_summary(&self) -> Result<WidgetSummary, ApiError> {
        let url = format!("{}/api/v1/widget/summary", self.base_url);
        let (status, val) = self.send_json_value(self.http.get(&url)).await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        if val.is_array() {
            let symbols = serde_json::from_value(val).map_err(|e| ApiError::Parse(e.to_string()))?;
            return Ok(WidgetSummary {
                symbols,
                ..WidgetSummary::default()
            });
        }
        serde_json::from_value(val).map_err(|e| ApiError::Parse(e.to_string()))
    }

    pub async fn get_watchlist_strip(&self) -> Result<WatchlistStrip, ApiError> {
        let url = format!("{}/api/v1/watchlist/strip", self.base_url);
        let (status, val) = self.send_json_value(self.http.get(&url)).await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        Ok(parse_watchlist_strip(&val))
    }

    pub async fn search_instruments(
        &self,
        query: &str,
        venue: Option<&str>,
        limit: usize,
    ) -> Result<Vec<InstrumentSearchItem>, ApiError> {
        let url = format!("{}/api/v1/instruments", self.base_url);
        let limit_str = limit.clamp(1, 25).to_string();
        let mut params: Vec<(&str, &str)> = vec![("q", query), ("limit", &limit_str)];
        if let Some(v) = venue {
            params.push(("venue", v));
        }

        let (status, val) = self
            .send_json_value(self.http.get(&url).query(&params))
            .await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        Ok(parse_instrument_search_list(&val))
    }

    pub async fn get_instrument(
        &self,
        venue: &str,
        symbol: &str,
    ) -> Result<InstrumentDetail, ApiError> {
        let url = format!(
            "{}/api/v1/instrument/{}/{}",
            self.base_url,
            encode_path_segment(venue),
            encode_path_segment(symbol)
        );
        let (status, val) = self.send_json_value(self.http.get(&url)).await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        Ok(parse_instrument_detail(&val, venue, symbol))
    }

    pub async fn get_paper(&self) -> Result<PaperState, ApiError> {
        let url = format!("{}/api/v1/paper", self.base_url);
        let (status, val) = self.send_json_value(self.http.get(&url)).await?;
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }
        Ok(parse_paper_state(&val))
    }

    pub async fn open_paper(
        &self,
        symbol: &str,
        venue: Option<&str>,
        notional_usd: Option<f64>,
    ) -> Result<PaperOpenResult, ApiError> {
        let url = format!("{}/api/v1/paper/open", self.base_url);
        let payload = PaperOpenRequest {
            symbol,
            venue,
            notional_usd,
        };
        let (status, val) = self
            .send_json_value(self.http.post(&url).json(&payload))
            .await?;

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Ok(PaperOpenResult::Unauthorized(extract_error_text(&val)));
        }
        if status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY {
            let veto_reasons = extract_string_array(&val, &["vetoReasons", "veto_reasons"]);
            let message = extract_error_text(&val);
            return Ok(PaperOpenResult::Vetoed {
                message,
                veto_reasons,
            });
        }
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }

        // `quant-server` returns the full `PaperLedgerSnapshot`; locate the newly opened position.
        let open_arr = extract_array(&val, &["openPositions", "positions"]);
        let target_compact = symbol.replace('-', "").to_ascii_uppercase();
        let pos = open_arr
            .iter()
            .rev()
            .find(|p| {
                let ps = get_str(p, &["symbol"]).unwrap_or_default();
                ps.eq_ignore_ascii_case(symbol)
                    || ps.replace('-', "").to_ascii_uppercase() == target_compact
            })
            .or_else(|| open_arr.last())
            .or_else(|| val.get("position"))
            .unwrap_or(&val);

        Ok(PaperOpenResult::Opened(PaperOpenResponse {
            id: get_id_string(pos, &["id", "positionId"]).unwrap_or_else(|| "?".to_string()),
            symbol: get_str(pos, &["symbol"]).unwrap_or_else(|| symbol.to_string()),
            venue: get_str(pos, &["venue"])
                .or_else(|| venue.map(str::to_string))
                .unwrap_or_else(|| "BinanceSpot".to_string()),
            side: get_str(pos, &["side", "action"]).unwrap_or_else(|| "OPEN".to_string()),
            entry_price: get_f64(pos, &["entryPrice", "entry_price"]).unwrap_or(0.0),
            stop_loss_price: get_f64(pos, &["stopLossPrice", "stopLoss", "slPrice"]).unwrap_or(0.0),
            take_profit_price: get_f64(pos, &["takeProfitPrice", "takeProfit", "tpPrice"])
                .unwrap_or(0.0),
            notional_usd: get_f64(pos, &["notionalUsd", "notional"]).unwrap_or(0.0),
        }))
    }

    pub async fn close_paper(&self, id: &str) -> Result<PaperCloseResult, ApiError> {
        let parsed_id = match id.trim().parse::<u64>() {
            Ok(n) => n,
            Err(_) => {
                return Ok(PaperCloseResult::Rejected(format!(
                    "Ожидается числовой ID позиции, получено '{id}'"
                )));
            }
        };
        let url = format!("{}/api/v1/paper/close", self.base_url);
        let payload = PaperCloseRequest { id: parsed_id };
        let (status, val) = self
            .send_json_value(self.http.post(&url).json(&payload))
            .await?;

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Ok(PaperCloseResult::Unauthorized(extract_error_text(&val)));
        }
        if status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND {
            return Ok(PaperCloseResult::Rejected(extract_error_text(&val)));
        }
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }

        // `quant-server` returns the full `PaperLedgerSnapshot` with newest closed trade at index 0.
        let closed_arr = extract_array(&val, &["closedTrades", "trades", "history"]);
        let trade = closed_arr
            .iter()
            .find(|t| get_u64(t, &["id", "positionId"]) == Some(parsed_id))
            .or_else(|| closed_arr.first())
            .or_else(|| val.get("trade"))
            .or_else(|| val.get("closed"))
            .unwrap_or(&val);

        let pnl_pct = get_f64(trade, &["realizedPnlPct", "pnlPct"])
            .or_else(|| get_f64(trade, &["netPnlBps"]).map(|b| b / 100.0))
            .unwrap_or(0.0);

        Ok(PaperCloseResult::Closed(PaperCloseResponse {
            id: get_id_string(trade, &["id", "positionId"]).unwrap_or_else(|| id.to_string()),
            symbol: get_str(trade, &["symbol"]).unwrap_or_default(),
            realized_pnl_usd: get_f64(trade, &["realizedPnlUsd", "pnlUsd", "netPnlUsd"])
                .unwrap_or(0.0),
            realized_pnl_pct: pnl_pct,
        }))
    }

    pub async fn set_profile(&self, profile: &str) -> Result<ProfileSetResult, ApiError> {
        let url = format!("{}/api/v1/decision/profile", self.base_url);
        let payload = SetProfileRequest { profile };
        let (status, val) = self
            .send_json_value(self.http.post(&url).json(&payload))
            .await?;

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Ok(ProfileSetResult::Unauthorized(extract_error_text(&val)));
        }
        if status == StatusCode::BAD_REQUEST {
            return Ok(ProfileSetResult::Rejected(extract_error_text(&val)));
        }
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }

        let confirmed = get_str(&val, &["profile", "executionProfile"])
            .unwrap_or_else(|| profile.to_string());
        Ok(ProfileSetResult::Updated { profile: confirmed })
    }

    pub async fn get_signals(&self, limit: usize) -> Result<SignalsPollResult, ApiError> {
        let url = format!("{}/api/v1/alerts/signals", self.base_url);
        let limit_str = limit.clamp(1, 50).to_string();
        let (status, val) = self
            .send_json_value(self.http.get(&url).query(&[("limit", limit_str.as_str())]))
            .await?;

        if status == StatusCode::NOT_FOUND {
            return Ok(SignalsPollResult::NotAvailable);
        }
        if !status.is_success() {
            return Err(ApiError::HttpStatus {
                status: status.as_u16(),
                body: extract_error_text(&val),
            });
        }

        let arr = extract_array(&val, &["signals", "items", "alerts", "data"]);
        let signals = arr.iter().map(parse_signal_alert).collect();
        Ok(SignalsPollResult::Available(signals))
    }
}

// ============================================================================
// Flexible JSON Extraction Helpers
// ============================================================================

fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn extract_error_text(val: &Value) -> String {
    if let Some(s) = val.as_str() {
        return s.trim().to_string();
    }
    get_str(val, &["error", "message", "detail"]).unwrap_or_else(|| {
        if val.is_null() {
            String::new()
        } else {
            val.to_string()
        }
    })
}

fn extract_array<'a>(val: &'a Value, keys: &[&str]) -> &'a [Value] {
    if let Some(arr) = val.as_array() {
        return arr;
    }
    for k in keys {
        if let Some(arr) = val.get(*k).and_then(Value::as_array) {
            return arr;
        }
    }
    &[]
}

fn extract_string_array(val: &Value, keys: &[&str]) -> Vec<String> {
    for k in keys {
        if let Some(arr) = val.get(*k).and_then(Value::as_array) {
            return arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
    }
    Vec::new()
}

fn get_str(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = val.get(*k).and_then(Value::as_str) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn get_id_string(val: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = val.get(*k) {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            } else if let Some(n) = v.as_u64() {
                return Some(n.to_string());
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn get_u64(val: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = val.get(*k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn get_f64(val: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(v) = val.get(*k) {
            if let Some(n) = v.as_f64() {
                if n.is_finite() {
                    return Some(n);
                }
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<f64>() {
                    if n.is_finite() {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

pub fn parse_watchlist_strip(val: &Value) -> WatchlistStrip {
    let bybit_connected = val
        .get("bybitConnected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let okx_connected = val
        .get("okxConnected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let arr = extract_array(val, &["items", "symbols", "pinned", "instruments"]);
    let mut items = Vec::with_capacity(arr.len());
    for it in arr {
        let key = it.get("key");
        let venue = get_str(it, &["venue"])
            .or_else(|| key.and_then(|k| get_str(k, &["venue"])))
            .unwrap_or_default();
        let symbol = get_str(it, &["symbol"])
            .or_else(|| key.and_then(|k| get_str(k, &["symbol"])))
            .unwrap_or_default();
        if symbol.is_empty() {
            continue;
        }
        items.push(WatchlistItem {
            venue,
            symbol,
            price: get_f64(it, &["price", "lastPrice"]).unwrap_or(0.0),
            change_24h_pct: get_f64(it, &["change24hPct", "change24h"]).unwrap_or(0.0),
            regime_label: get_str(it, &["regimeLabel", "regime"]).unwrap_or_default(),
            decision_action: get_str(it, &["decisionAction", "action"])
                .unwrap_or_else(|| "NoTrade".to_string()),
            ev_net_bps: get_f64(it, &["evNetBps"]),
        });
    }
    WatchlistStrip {
        bybit_connected,
        okx_connected,
        items,
    }
}

fn parse_instrument_search_list(val: &Value) -> Vec<InstrumentSearchItem> {
    let arr = extract_array(val, &["instruments", "items", "results", "data"]);
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let key = item.get("key");
        let venue = get_str(item, &["venue"])
            .or_else(|| key.and_then(|k| get_str(k, &["venue"])))
            .unwrap_or_default();
        let symbol = get_str(item, &["symbol"])
            .or_else(|| key.and_then(|k| get_str(k, &["symbol"])))
            .unwrap_or_default();
        if symbol.is_empty() {
            continue;
        }
        out.push(InstrumentSearchItem {
            venue,
            symbol,
            price: get_f64(item, &["price", "lastPrice"]),
            change_24h_pct: get_f64(item, &["change24hPct", "change24h"]),
        });
    }
    out
}

fn parse_instrument_detail(
    val: &Value,
    fallback_venue: &str,
    fallback_symbol: &str,
) -> InstrumentDetail {
    let root = val
        .get("instrument")
        .or_else(|| val.get("analytics"))
        .or_else(|| val.get("data"))
        .unwrap_or(val);
    let meta = root.get("meta");
    let key = root.get("key").or_else(|| meta.and_then(|m| m.get("key")));

    let venue = get_str(root, &["venue"])
        .or_else(|| key.and_then(|k| get_str(k, &["venue"])))
        .unwrap_or_else(|| fallback_venue.to_string());
    let symbol = get_str(root, &["symbol"])
        .or_else(|| key.and_then(|k| get_str(k, &["symbol"])))
        .unwrap_or_else(|| fallback_symbol.to_string());

    InstrumentDetail {
        venue,
        symbol,
        price: get_f64(root, &["price", "lastPrice"]).unwrap_or(0.0),
        change_24h_pct: get_f64(root, &["change24hPct", "change24h"]).unwrap_or(0.0),
        regime_label: get_str(root, &["regimeLabel"]).unwrap_or_else(|| "Unknown".to_string()),
        confidence_quality: get_f64(root, &["confidenceQuality"]).unwrap_or(0.0),
        orderbook: root
            .get("orderbook")
            .and_then(|v| serde_json::from_value::<OrderBookView>(v.clone()).ok()),
        orderflow: root
            .get("orderflow")
            .and_then(|v| serde_json::from_value::<OrderFlowView>(v.clone()).ok()),
        regime: root
            .get("regime")
            .and_then(|v| serde_json::from_value::<RegimeView>(v.clone()).ok()),
        derivatives: root
            .get("derivatives")
            .and_then(|v| serde_json::from_value::<DerivativesView>(v.clone()).ok()),
        decision: root
            .get("decision")
            .and_then(|v| serde_json::from_value::<DecisionView>(v.clone()).ok()),
        position_plan: root
            .get("positionPlan")
            .and_then(|v| serde_json::from_value::<PositionPlanView>(v.clone()).ok()),
    }
}

pub fn parse_paper_state(val: &Value) -> PaperState {
    let stats = val
        .get("stats")
        .or_else(|| val.get("summary"))
        .unwrap_or(val);

    let initial_equity = get_f64(val, &["initialEquityUsd"]).unwrap_or(10_000.0);
    let equity_usd = get_f64(val, &["equityUsd", "equity"])
        .or_else(|| get_f64(stats, &["equityUsd", "equity"]))
        .unwrap_or(0.0);
    let realized_pnl_usd = get_f64(val, &["realizedPnlUsd", "realizedPnl"])
        .or_else(|| get_f64(stats, &["realizedPnlUsd", "realizedPnl"]))
        .unwrap_or(0.0);
    let unrealized_pnl_usd = get_f64(val, &["unrealizedPnlUsd", "unrealizedPnl"])
        .or_else(|| get_f64(stats, &["unrealizedPnlUsd", "unrealizedPnl"]))
        .unwrap_or(0.0);
    let total_pnl_usd = get_f64(val, &["totalPnlUsd", "netPnlUsd", "pnlUsd"])
        .or_else(|| get_f64(stats, &["totalPnlUsd", "netPnlUsd", "pnlUsd"]))
        .unwrap_or(realized_pnl_usd + unrealized_pnl_usd);
    let total_pnl_pct = get_f64(val, &["totalPnlPct", "returnPct", "pnlPct"])
        .or_else(|| get_f64(stats, &["totalPnlPct", "returnPct", "pnlPct"]))
        .unwrap_or_else(|| {
            if initial_equity > 0.0 {
                (total_pnl_usd / initial_equity) * 100.0
            } else {
                0.0
            }
        });
    let win_rate_pct = get_f64(val, &["winRatePct", "winRate"])
        .or_else(|| get_f64(stats, &["winRatePct", "winRate"]))
        .map(|w| if w > 0.0 && w <= 1.0 { w * 100.0 } else { w })
        .unwrap_or(0.0);
    let profit_factor = get_f64(val, &["profitFactor"])
        .or_else(|| get_f64(stats, &["profitFactor"]))
        .unwrap_or(0.0);
    let max_drawdown_pct = get_f64(val, &["maxDrawdownPct", "maxDrawdown"])
        .or_else(|| get_f64(stats, &["maxDrawdownPct", "maxDrawdown"]))
        .unwrap_or(0.0);
    let profile = get_str(val, &["profile", "executionProfile"])
        .or_else(|| get_str(stats, &["profile", "executionProfile"]));

    let open_positions = extract_array(val, &["openPositions", "positions"])
        .iter()
        .map(|p| PaperPosition {
            id: get_id_string(p, &["id", "positionId"]).unwrap_or_else(|| "?".to_string()),
            venue: get_str(p, &["venue"]).unwrap_or_default(),
            symbol: get_str(p, &["symbol"]).unwrap_or_default(),
            side: get_str(p, &["side", "action"]).unwrap_or_else(|| "LONG".to_string()),
            entry_price: get_f64(p, &["entryPrice"]).unwrap_or(0.0),
            mark_price: get_f64(p, &["markPrice", "currentPrice", "lastPrice"]).unwrap_or(0.0),
            stop_loss_price: get_f64(p, &["stopLossPrice", "stopLoss"]).unwrap_or(0.0),
            take_profit_price: get_f64(p, &["takeProfitPrice", "takeProfit"]).unwrap_or(0.0),
            notional_usd: get_f64(p, &["notionalUsd", "notional"]).unwrap_or(0.0),
            unrealized_pnl_usd: get_f64(p, &["unrealizedPnlUsd", "pnlUsd"]).unwrap_or(0.0),
            unrealized_pnl_pct: get_f64(p, &["unrealizedPnlPct", "pnlPct"])
                .or_else(|| get_f64(p, &["unrealizedPnlBps"]).map(|b| b / 100.0))
                .unwrap_or(0.0),
        })
        .collect();

    let closed_trades = extract_array(val, &["closedTrades", "trades", "history"])
        .iter()
        .map(|t| PaperClosedTrade {
            id: get_id_string(t, &["id", "tradeId"]).unwrap_or_else(|| "?".to_string()),
            symbol: get_str(t, &["symbol"]).unwrap_or_default(),
            side: get_str(t, &["side", "action"]).unwrap_or_default(),
            realized_pnl_usd: get_f64(t, &["realizedPnlUsd", "pnlUsd", "netPnlUsd"])
                .unwrap_or(0.0),
            realized_pnl_pct: get_f64(t, &["realizedPnlPct", "pnlPct"])
                .or_else(|| get_f64(t, &["netPnlBps"]).map(|b| b / 100.0))
                .unwrap_or(0.0),
            exit_reason: get_str(t, &["exitReason", "reason", "closeReason"]).unwrap_or_default(),
        })
        .collect();

    PaperState {
        equity_usd,
        total_pnl_usd,
        total_pnl_pct,
        realized_pnl_usd,
        unrealized_pnl_usd,
        win_rate_pct,
        profit_factor,
        max_drawdown_pct,
        profile,
        open_positions,
        closed_trades,
    }
}

fn parse_signal_alert(val: &Value) -> SignalAlert {
    let dec = val.get("decision");
    let key = val.get("key");
    let plan = val.get("positionPlan");

    SignalAlert {
        id: get_u64(val, &["id", "signalId", "seq"]).unwrap_or(0),
        venue: get_str(val, &["venue"])
            .or_else(|| key.and_then(|k| get_str(k, &["venue"])))
            .unwrap_or_else(|| "BybitLinear".to_string()),
        symbol: get_str(val, &["symbol"])
            .or_else(|| key.and_then(|k| get_str(k, &["symbol"])))
            .unwrap_or_default(),
        action: get_str(val, &["action", "side"])
            .or_else(|| dec.and_then(|d| get_str(d, &["action"])))
            .unwrap_or_else(|| "NoTrade".to_string()),
        entry_price: get_f64(val, &["entryPrice", "price"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["entryPrice"])))
            .unwrap_or(0.0),
        stop_loss_price: get_f64(val, &["stopLossPrice", "stopLoss"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["stopLossPrice"])))
            .unwrap_or(0.0),
        take_profit_price: get_f64(val, &["takeProfitPrice", "takeProfit"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["takeProfitPrice"])))
            .unwrap_or(0.0),
        p_win: get_f64(val, &["pWin"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["pWin"])))
            .unwrap_or(0.0),
        reward_risk_ratio: get_f64(val, &["rewardRiskRatio", "rr"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["rewardRiskRatio"])))
            .unwrap_or(0.0),
        ev_net_bps: get_f64(val, &["evNetBps"])
            .or_else(|| dec.and_then(|d| get_f64(d, &["evNetBps"])))
            .unwrap_or(0.0),
        total_cost_bps: get_f64(val, &["totalCostBps"])
            .or_else(|| {
                dec.and_then(|d| d.get("cost"))
                    .and_then(|c| get_f64(c, &["totalCostBps"]))
            })
            .unwrap_or(0.0),
        horizon_mins: get_u64(val, &["horizonMins"])
            .or_else(|| dec.and_then(|d| get_u64(d, &["horizonMins"])))
            .unwrap_or(15) as usize,
        regime_label: get_str(val, &["regimeLabel"]).unwrap_or_default(),
        allocation_pct: get_f64(val, &["allocationPct"])
            .or_else(|| plan.and_then(|p| get_f64(p, &["allocationPct"]))),
        notional_usd: get_f64(val, &["recommendedNotionalUsd", "notionalUsd"])
            .or_else(|| plan.and_then(|p| get_f64(p, &["notionalUsd"]))),
        rationale: {
            let top = extract_string_array(val, &["rationale"]);
            if !top.is_empty() {
                top
            } else {
                dec.map(|d| extract_string_array(d, &["rationale"]))
                    .unwrap_or_default()
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_watchlist_strip_nested_key() {
        let raw = json!({
            "bybitConnected": true,
            "okxConnected": true,
            "count": 1,
            "items": [{
                "key": { "venue": "OkxSwap", "symbol": "NOT-USDT" },
                "price": 0.0002838,
                "change24hPct": 4.6,
                "regimeLabel": "Флэт",
                "decisionAction": "NoTrade",
                "evNetBps": -15.5
            }]
        });
        let st = parse_watchlist_strip(&raw);
        assert!(st.bybit_connected && st.okx_connected);
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].venue, "OkxSwap");
        assert_eq!(st.items[0].symbol, "NOT-USDT");
        assert!((st.items[0].ev_net_bps.unwrap() - (-15.5)).abs() < 1e-9);
    }

    #[test]
    fn test_parse_paper_state_bps_conversion() {
        let raw = json!({
            "initialEquityUsd": 10000.0,
            "equityUsd": 10120.0,
            "realizedPnlUsd": 100.0,
            "unrealizedPnlUsd": 20.0,
            "winRatePct": 60.0,
            "profitFactor": 1.8,
            "maxDrawdownPct": 1.2,
            "openPositions": [{
                "id": 7,
                "venue": "BybitLinear",
                "symbol": "SUI-USDT",
                "side": "Long",
                "entryPrice": 0.58,
                "markPrice": 0.59,
                "stopLossPrice": 0.56,
                "takeProfitPrice": 0.62,
                "notionalUsd": 1000.0,
                "unrealizedPnlUsd": 20.0,
                "unrealizedPnlBps": 200.0
            }],
            "closedTrades": [{
                "id": 6,
                "symbol": "BTCUSDT",
                "side": "Long",
                "netPnlUsd": 100.0,
                "netPnlBps": 150.0,
                "exitReason": "TP"
            }]
        });
        let ps = parse_paper_state(&raw);
        assert!((ps.total_pnl_pct - 1.2).abs() < 1e-6);
        assert!((ps.open_positions[0].unrealized_pnl_pct - 2.0).abs() < 1e-6);
        assert!((ps.closed_trades[0].realized_pnl_pct - 1.5).abs() < 1e-6);
    }
}
