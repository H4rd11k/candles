use serde::{Deserialize, Serialize};
use thiserror::Error;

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
            "BTCUSDT" => Some(SymbolId::BTCUSDT),
            "ETHUSDT" => Some(SymbolId::ETHUSDT),
            "SOLUSDT" => Some(SymbolId::SOLUSDT),
            "BNBUSDT" => Some(SymbolId::BNBUSDT),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionProfile {
    BybitPerp,
    OkxSwap,
    BinanceSpot,
    TelegramWalletSpot,
}

impl ExecutionProfile {
    pub fn to_decision_config(self) -> DecisionConfig {
        match self {
            ExecutionProfile::BybitPerp => DecisionConfig {
                profile: self,
                horizon_mins: 15,
                taker_fee_bps: 5.5,
                order_notional_usd: 1_000.0,
                min_ev_bps: 5.0,
                long_only: false,
            },
            ExecutionProfile::OkxSwap => DecisionConfig {
                profile: self,
                horizon_mins: 15,
                taker_fee_bps: 5.0,
                order_notional_usd: 1_000.0,
                min_ev_bps: 5.0,
                long_only: false,
            },
            ExecutionProfile::BinanceSpot => DecisionConfig {
                profile: self,
                horizon_mins: 15,
                taker_fee_bps: 10.0,
                order_notional_usd: 1_000.0,
                min_ev_bps: 5.0,
                long_only: true,
            },
            ExecutionProfile::TelegramWalletSpot => DecisionConfig {
                profile: self,
                horizon_mins: 15,
                taker_fee_bps: 80.0,
                order_notional_usd: 1_000.0,
                min_ev_bps: 10.0,
                long_only: true,
            },
        }
    }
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
