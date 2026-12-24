use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

// ============================================================================
// Phase 0: Canonical Multi-Venue Instrument & Execution Profile Contracts
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VenueId {
    BinanceSpot,
    BinancePerp,
    BybitLinear,
    BybitSpot,
    OkxSwap,
    TonDex, // STON.fi / DeDust
}

impl VenueId {
    pub fn as_str(&self) -> &'static str {
        match self {
            VenueId::BinanceSpot => "BinanceSpot",
            VenueId::BinancePerp => "BinancePerp",
            VenueId::BybitLinear => "BybitLinear",
            VenueId::BybitSpot => "BybitSpot",
            VenueId::OkxSwap => "OkxSwap",
            VenueId::TonDex => "TonDex",
        }
    }
}

/// Canonical normalized instrument symbol in `BASE-QUOTE` format (e.g. `"TON-USDT"`, `"BTC-USDT"`).
/// Validated against `^[A-Z0-9-]{3,24}$`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Symbol(String);

impl Symbol {
    /// Parses and validates a canonical symbol string (`^[A-Z0-9-]{3,24}$`).
    pub fn new(raw: impl AsRef<str>) -> Result<Self, QuantError> {
        let normalized = raw.as_ref().trim().to_ascii_uppercase();
        if !Self::is_valid_canonical(&normalized) {
            return Err(QuantError::InvalidSymbol(normalized));
        }
        Ok(Self(normalized))
    }

    /// Best-effort conversion from legacy concatenated tickers like `"BTCUSDT"` or `"TONUSDT"`
    /// into canonical `"BTC-USDT"` / `"TON-USDT"`.
    pub fn from_exchange_pair(raw: &str) -> Result<Self, QuantError> {
        let cleaned = raw.trim().to_ascii_uppercase();
        if cleaned.contains('-') {
            return Self::new(cleaned);
        }
        for quote in ["USDT", "USDC", "USD", "BTC", "ETH", "TON"] {
            if let Some(base) = cleaned.strip_suffix(quote) {
                if !base.is_empty() {
                    return Self::new(format!("{base}-{quote}"));
                }
            }
        }
        Self::new(cleaned)
    }

    #[inline]
    pub fn is_valid_canonical(s: &str) -> bool {
        let len = s.len();
        if !(3..=24).contains(&len) {
            return false;
        }
        s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the base ticker before `'-'` (e.g. `"TON"` for `"TON-USDT"`).
    pub fn base(&self) -> &str {
        self.0.split('-').next().unwrap_or(&self.0)
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Symbol {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Symbol {
    type Error = QuantError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Symbol> for String {
    fn from(value: Symbol) -> Self {
        value.0
    }
}

/// Globally unique identifier for a tradable instrument on a specific venue.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentKey {
    pub venue: VenueId,
    pub symbol: Symbol,
}

impl InstrumentKey {
    pub fn new(venue: VenueId, symbol: Symbol) -> Self {
        Self { venue, symbol }
    }
}

/// Companion execution venue profile coupling fee structure, shortability, and trading horizon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionProfile {
    BybitPerp,          // taker 5.5 bps/side (11 bps RT), long_only=false, horizon=15m
    BybitPerpMaker,     // maker limit 2.0 bps/side (4 bps RT), long_only=false, horizon=120m
    OkxSwap,            // taker 5.0 bps/side (10 bps RT), long_only=false, horizon=15m
    OkxSwapMaker,       // maker limit 2.0 bps/side (4 bps RT), long_only=false, horizon=120m
    BinanceSpot,        // taker 10.0 bps/side (20 bps RT), long_only=true, horizon=60m
    TelegramWalletSpot, // taker 80.0 bps/side (160 bps RT), long_only=true, horizon=240m (4h swing)
}

impl Default for ExecutionProfile {
    fn default() -> Self {
        Self::BybitPerp
    }
}

impl ExecutionProfile {
    pub const ALL: [ExecutionProfile; 6] = [
        ExecutionProfile::BybitPerp,
        ExecutionProfile::BybitPerpMaker,
        ExecutionProfile::OkxSwap,
        ExecutionProfile::OkxSwapMaker,
        ExecutionProfile::BinanceSpot,
        ExecutionProfile::TelegramWalletSpot,
    ];

    pub fn is_maker(&self) -> bool {
        matches!(
            self,
            ExecutionProfile::BybitPerpMaker | ExecutionProfile::OkxSwapMaker
        )
    }

    pub fn taker_fee_bps(&self) -> f64 {
        match self {
            ExecutionProfile::BybitPerp => 5.5,
            ExecutionProfile::BybitPerpMaker => 2.0,
            ExecutionProfile::OkxSwap => 5.0,
            ExecutionProfile::OkxSwapMaker => 2.0,
            ExecutionProfile::BinanceSpot => 10.0,
            ExecutionProfile::TelegramWalletSpot => 80.0,
        }
    }

    pub fn is_long_only(&self) -> bool {
        matches!(
            self,
            ExecutionProfile::BinanceSpot | ExecutionProfile::TelegramWalletSpot
        )
    }

    /// Recommended trading horizon in minutes aligned with venue cost structure.
    pub fn horizon_mins(&self) -> usize {
        match self {
            ExecutionProfile::BybitPerp | ExecutionProfile::OkxSwap => 15,
            ExecutionProfile::BybitPerpMaker | ExecutionProfile::OkxSwapMaker => 120,
            ExecutionProfile::BinanceSpot => 60,
            ExecutionProfile::TelegramWalletSpot => 240,
        }
    }

    pub fn max_gross_leverage(&self) -> f64 {
        if self.is_long_only() {
            1.0
        } else {
            2.0
        }
    }

    pub fn decision_config(&self, order_notional_usd: f64) -> DecisionConfig {
        DecisionConfig {
            profile: *self,
            horizon_mins: self.horizon_mins(),
            taker_fee_bps: self.taker_fee_bps(),
            order_notional_usd: sanitize_finite(order_notional_usd, 1_000.0).max(10.0),
            min_ev_bps: match self {
                ExecutionProfile::TelegramWalletSpot => 15.0,
                ExecutionProfile::BinanceSpot => 8.0,
                ExecutionProfile::BybitPerp | ExecutionProfile::OkxSwap => 5.0,
                ExecutionProfile::BybitPerpMaker | ExecutionProfile::OkxSwapMaker => 3.0,
            },
            long_only: self.is_long_only(),
        }
    }

    pub fn to_decision_config(self) -> DecisionConfig {
        self.decision_config(1_000.0)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolCapabilities {
    pub has_l2_book: bool,
    pub has_derivatives: bool,
    pub funding_interval_hours: u8, // 8, 4, or 1
    pub price_precision: u8,
}

impl Default for SymbolCapabilities {
    fn default() -> Self {
        Self {
            has_l2_book: true,
            has_derivatives: true,
            funding_interval_hours: 8,
            price_precision: 2,
        }
    }
}

/// Venue-level metadata used for symbol mapping, tick rounding, and scaled contracts (e.g., 1000PEPE).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstrumentMeta {
    pub key: InstrumentKey,
    pub raw_exchange_symbol: String,
    pub price_scale_factor: f64, // 1000.0 for 1000PEPE, 1.0 for standard contracts
    pub tick_size: f64,          // Exchange price increment for exact SL/TP rounding
    pub capabilities: SymbolCapabilities,
}

impl InstrumentMeta {
    /// Rounds a price strictly to the nearest valid exchange `tick_size`.
    pub fn round_to_tick(&self, price: f64) -> f64 {
        let p = sanitize_finite(price, 0.0).max(0.0);
        let tick = sanitize_finite(self.tick_size, 0.0);
        if tick <= 0.0 || p <= 0.0 {
            return p;
        }
        sanitize_finite((p / tick).round() * tick, p).max(0.0)
    }

    /// Converts an exchange-quoted price (e.g. `1000PEPE`) to unit-asset price.
    pub fn to_unit_price(&self, raw_price: f64) -> f64 {
        let scale = sanitize_finite(self.price_scale_factor, 1.0).max(1e-9);
        sanitize_finite(raw_price / scale, 0.0)
    }
}

/// Stationary structure features produced by `structure::StructureEngine` (Module B)
/// and consumed by both `DecisionEngine` and `quant-backtest` (Module A).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureFeatures {
    pub squeeze_intensity: f64,        // [0.0, 1.0]
    pub sweep_signal_raw: f64,         // -1.0 (BearishSweep), 0.0 (None), +1.0 (BullishSweep)
    pub dist_to_poc_sigma_signed: f64, // (close - poc) / (horizon_sigma_frac * close)
    pub va_position: f64,              // [-2.0, 2.0], inside [VAL, VAH] maps to [-1.0, +1.0]
}

// ============================================================================
// Legacy 4-Symbol Enum (Preserved during Phase 0 until Module C Server Refactor)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolId {
    BTCUSDT,
    ETHUSDT,
    SOLUSDT,
    BNBUSDT,
}

impl SymbolId {
    pub const ALL: [SymbolId; 4] = [
        SymbolId::BTCUSDT,
        SymbolId::ETHUSDT,
        SymbolId::SOLUSDT,
        SymbolId::BNBUSDT,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            SymbolId::BTCUSDT => "BTCUSDT",
            SymbolId::ETHUSDT => "ETHUSDT",
            SymbolId::SOLUSDT => "SOLUSDT",
            SymbolId::BNBUSDT => "BNBUSDT",
        }
    }

    pub fn canonical_symbol(&self) -> Symbol {
        let s = match self {
            SymbolId::BTCUSDT => "BTC-USDT",
            SymbolId::ETHUSDT => "ETH-USDT",
            SymbolId::SOLUSDT => "SOL-USDT",
            SymbolId::BNBUSDT => "BNB-USDT",
        };
        Symbol(s.to_string())
    }

    pub fn to_instrument_key(&self, venue: VenueId) -> InstrumentKey {
        InstrumentKey::new(venue, self.canonical_symbol())
    }

    pub fn short_name(&self) -> &'static str {
        match self {
            SymbolId::BTCUSDT => "BTC",
            SymbolId::ETHUSDT => "ETH",
            SymbolId::SOLUSDT => "SOL",
            SymbolId::BNBUSDT => "BNB",
        }
    }

    pub fn from_str_strict(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "BTCUSDT" | "BTC-USDT" => Some(SymbolId::BTCUSDT),
            "ETHUSDT" | "ETH-USDT" => Some(SymbolId::ETHUSDT),
            "SOLUSDT" | "SOL-USDT" => Some(SymbolId::SOLUSDT),
            "BNBUSDT" | "BNB-USDT" => Some(SymbolId::BNBUSDT),
            _ => None,
        }
    }

    pub fn index(&self) -> usize {
        match self {
            SymbolId::BTCUSDT => 0,
            SymbolId::ETHUSDT => 1,
            SymbolId::SOLUSDT => 2,
            SymbolId::BNBUSDT => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedMode {
    Live,
    SimEquilibrium,
    SimShortSqueeze,
    SimFlashCrash,
    SimAbsorptionSpoof,
}

#[derive(Debug, Error)]
pub enum QuantError {
    #[error("Invalid symbol: {0}")]
    InvalidSymbol(String),
    #[error("Sequence gap in order book: expected {expected}, got {got}")]
    BookSequenceGap { expected: u64, got: u64 },
    #[error("Model schema mismatch: expected {expected}, got {got}")]
    ModelSchemaMismatch { expected: String, got: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candle {
    pub open_time: u64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeTick {
    pub price: f64,
    pub qty: f64,
    pub is_buyer_maker: bool, // true = aggressive sell, false = aggressive buy
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookLevel {
    pub price: f64,
    pub qty: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivativesTick {
    pub mark_price: f64,
    pub index_price: f64,
    pub funding_rate: f64,
    pub open_interest: f64,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepthCurvePoint {
    pub price: f64,
    pub cum_qty: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderBookMetrics {
    pub best_bid: f64,
    pub best_ask: f64,
    pub mid_price: f64,
    pub spread_bps: f64,
    pub microprice: f64,
    pub microprice_skew_bps: f64,
    pub obi_l5: f64,
    pub obi_l20: f64,
    pub obi_l50: f64,
    pub bid_slope: f64,
    pub ask_slope: f64,
    pub spoofing_churn_score: f64,
    pub bids_curve: Vec<DepthCurvePoint>,
    pub asks_curve: Vec<DepthCurvePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhaleTrade {
    pub price: f64,
    pub qty: f64,
    pub notional_usd: f64,
    pub is_buy: bool,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderFlowMetrics {
    pub cvd_total: f64,
    pub cvd_1m: f64,
    pub cvd_5m: f64,
    pub cvd_divergence_score: f64,
    pub vpin: f64,
    pub vpin_cdf_pct: f64,
    pub kyle_lambda_bps_per_m: f64,
    pub roll_spread_bps: f64,
    pub absorption_score: f64,
    pub hawkes_buy: f64,
    pub hawkes_sell: f64,
    pub hawkes_imbalance: f64,
    pub cascade_burst_ratio: f64,
    pub cvd_history: Vec<f64>,
    pub whale_trades: Vec<WhaleTrade>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GarchConePoint {
    pub step: usize,
    pub upper_1s: f64,
    pub lower_1s: f64,
    pub upper_2s: f64,
    pub lower_2s: f64,
    pub sigma_pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HmmState {
    LowVolRange,
    DirectionalTrend,
    HighVolPanic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FftBin {
    pub period_bars: f64,
    pub power: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegimeMetrics {
    pub yang_zhang_vol_pct: f64,
    pub garman_klass_vol_pct: f64,
    pub garch_sigma_pct: f64,
    pub garch_alpha: f64,
    pub garch_beta: f64,
    pub garch_cone: Vec<GarchConePoint>,
    pub hurst_rs: f64,
    pub variance_ratio_5: f64,
    pub hmm_state: HmmState,
    pub hmm_probs: [f64; 3], // [LowVolRange, DirectionalTrend, HighVolPanic]
    pub spectral_entropy: f64,
    pub dominant_cycle_bars: f64,
    pub permutation_entropy: f64,
    pub fft_bins: Vec<FftBin>,
    pub vwap: f64,
    pub vwap_upper_1s: f64,
    pub vwap_lower_1s: f64,
    pub vwap_z_score: f64,
    pub vwap_series: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PositioningQuadrant {
    LongBuildUp,
    ShortBuildUp,
    ShortSqueeze,
    LongLiquidation,
    NeutralRotation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiqCluster {
    pub price: f64,
    pub side: String, // "long" | "short"
    pub intensity: f64,
    pub leverage: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivativesMetrics {
    pub mark_price: f64,
    pub index_price: f64,
    pub basis_bps: f64,
    pub annualized_funding_pct: f64,
    pub annualized_basis_pct: f64,
    pub funding_rate_pct: f64,
    pub funding_z_score: f64,
    pub open_interest: f64,
    pub oi_change_pct: f64,
    pub quadrant: PositioningQuadrant,
    pub liq_clusters: Vec<LiqCluster>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCointegration {
    pub pair_name: String,
    pub hedge_ratio_beta: f64,
    pub spread_z_score: f64,
    pub adf_t_stat: f64,
    pub is_cointegrated: bool,
    pub ou_half_life_bars: f64,
    pub z_history: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailRiskMetrics {
    pub skewness: f64,
    pub excess_kurtosis: f64,
    pub var_95_pct: f64,
    pub var_99_pct: f64,
    pub cvar_99_pct: f64,
    pub max_safe_exposure_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossAssetMetrics {
    pub pairs: Vec<PairCointegration>,
    pub correlation_symbols: Vec<String>,
    pub correlation_matrix: Vec<Vec<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactorContribution {
    pub name: String,
    pub weight: f64,
    pub z_score: f64,
    pub contribution: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyAlert {
    pub id: String,
    pub severity: String, // "info" | "warn" | "critical"
    pub title: String,
    pub detail: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TradeAction {
    Long,
    Short,
    NoTrade,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionConfig {
    pub profile: ExecutionProfile,
    pub horizon_mins: usize,
    pub taker_fee_bps: f64,
    pub order_notional_usd: f64,
    pub min_ev_bps: f64,
    pub long_only: bool,
}

impl Default for DecisionConfig {
    fn default() -> Self {
        ExecutionProfile::BybitPerp.to_decision_config()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCostBreakdown {
    pub fee_bps: f64,
    pub spread_bps: f64,
    pub impact_bps: f64,
    pub total_cost_bps: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TradeDecision {
    pub profile: ExecutionProfile,
    pub long_only: bool,
    pub action: TradeAction,
    pub candidate_side: TradeAction,
    pub horizon_mins: usize,
    pub entry_price: f64,
    pub stop_loss_price: f64,
    pub take_profit_price: f64,
    pub reward_risk_ratio: f64,
    pub p_win: f64,
    pub horizon_sigma_bps: f64,
    pub expected_gross_bps: f64,
    pub cost: ExecutionCostBreakdown,
    pub ev_net_bps: f64,
    pub model_name: String,
    pub online_samples: u64,
    pub online_brier: f64,
    pub online_weights: [f64; 4],
    pub veto_reasons: Vec<String>,
    pub rationale: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolAnalytics {
    pub symbol: SymbolId,
    pub price: f64,
    pub change_24h_pct: f64,
    pub candles: Vec<Candle>,
    pub orderbook: OrderBookMetrics,
    pub orderflow: OrderFlowMetrics,
    pub regime: RegimeMetrics,
    pub derivatives: DerivativesMetrics,
    pub tail_risk: TailRiskMetrics,
    pub directional_pressure: f64,
    pub stress_index: f64,
    pub regime_label: String,
    pub confidence_quality: f64,
    pub attributions: Vec<FactorContribution>,
    pub alerts: Vec<AnomalyAlert>,
    pub decision: TradeDecision,
    pub position_plan: crate::sizer::PositionPlan,
    pub structure: crate::structure::StructureMetrics,
}

fn default_feed_status() -> String {
    "live".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketStatePayload {
    pub mode: FeedMode,
    pub updated_at_ms: u64,
    #[serde(default = "default_feed_status")]
    pub feed_status: String,
    #[serde(default)]
    pub last_live_tick_ms: u64,
    pub symbols: Vec<SymbolAnalytics>,
    pub cross_asset: CrossAssetMetrics,
}

#[inline]
pub fn sanitize_finite(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_symbol_validation_and_normalization() {
        let sym = Symbol::from_exchange_pair("tonusdt").expect("valid TON pair");
        assert_eq!(sym.as_str(), "TON-USDT");
        assert_eq!(sym.base(), "TON");

        assert!(Symbol::new("BTC-USDT").is_ok());
        assert!(Symbol::new("1000PEPE-USDT").is_ok());
        assert!(Symbol::new("ab").is_err());
        assert!(Symbol::new("BTC/USDT").is_err());
    }

    #[test]
    fn test_execution_profile_horizons_and_long_only() {
        assert!(!ExecutionProfile::BybitPerp.is_long_only());
        assert_eq!(ExecutionProfile::BybitPerp.horizon_mins(), 15);
        assert!(ExecutionProfile::BybitPerpMaker.is_maker());
        assert!(ExecutionProfile::OkxSwapMaker.is_maker());
        assert_eq!(ExecutionProfile::BybitPerpMaker.horizon_mins(), 120);
        assert!((ExecutionProfile::BybitPerpMaker.taker_fee_bps() - 2.0).abs() < 1e-9);
        assert!(ExecutionProfile::TelegramWalletSpot.is_long_only());
        assert_eq!(ExecutionProfile::TelegramWalletSpot.horizon_mins(), 240);
        assert!((ExecutionProfile::TelegramWalletSpot.taker_fee_bps() - 80.0).abs() < 1e-9);
    }

    #[test]
    fn test_instrument_meta_tick_rounding() {
        let meta = InstrumentMeta {
            key: InstrumentKey::new(VenueId::BybitLinear, Symbol::new("TON-USDT").unwrap()),
            raw_exchange_symbol: "TONUSDT".to_string(),
            price_scale_factor: 1.0,
            tick_size: 0.0005,
            capabilities: SymbolCapabilities {
                has_l2_book: true,
                has_derivatives: true,
                funding_interval_hours: 8,
                price_precision: 4,
            },
        };
        assert!((meta.round_to_tick(5.4323) - 5.4325).abs() < 1e-9);
        assert!((meta.round_to_tick(5.4321) - 5.4320).abs() < 1e-9);
    }
}