export type SymbolCode = 'BTCUSDT' | 'ETHUSDT' | 'SOLUSDT' | 'BNBUSDT';

export type TabId = 'overview' | 'microstructure' | 'regime' | 'statarb' | 'widgets';

export type FeedMode =
  | 'Live'
  | 'SimEquilibrium'
  | 'SimShortSqueeze'
  | 'SimFlashCrash'
  | 'SimAbsorptionSpoof';

export type FeedStatus = 'live' | 'degraded' | 'stale' | 'sim';

export interface Candle {
  openTime: number;
  open: number;
  high: number;
  low: number;
  close: number;
  volume: number;
}

export interface DepthCurvePoint {
  price: number;
  cumQty: number;
}

export interface OrderBookMetrics {
  bestBid: number;
  bestAsk: number;
  midPrice: number;
  spreadBps: number;
  microprice: number;
  micropriceSkewBps: number;
  obiL5: number;
  obiL20: number;
  obiL50: number;
  bidSlope: number;
  askSlope: number;
  spoofingChurnScore: number;
  bidsCurve: DepthCurvePoint[];
  asksCurve: DepthCurvePoint[];
}

export interface WhaleTrade {
  price: number;
  qty: number;
  notionalUsd: number;
  isBuy: boolean;
  timestampMs: number;
}

export interface OrderFlowMetrics {
  cvdTotal: number;
  cvd1m: number;
  cvd5m: number;
  cvdDivergenceScore: number;
  vpin: number;
  vpinCdfPct: number;
  kyleLambdaBpsPerM: number;
  rollSpreadBps: number;
  absorptionScore: number;
  hawkesBuy: number;
  hawkesSell: number;
  hawkesImbalance: number;
  cascadeBurstRatio: number;
  cvdHistory: number[];
  whaleTrades: WhaleTrade[];
}

export interface GarchConePoint {
  step: number;
  upper1s: number;
  lower1s: number;
  upper2s: number;
  lower2s: number;
  sigmaPct: number;
}

export interface FftBin {
  periodBars: number;
  power: number;
}

export interface RegimeMetrics {
  yangZhangVolPct: number;
  garmanKlassVolPct: number;
  garchSigmaPct: number;
  garchAlpha: number;
  garchBeta: number;
  garchCone: GarchConePoint[];
  hurstRs: number;
  varianceRatio5: number;
  hmmState: 'LowVolRange' | 'DirectionalTrend' | 'HighVolPanic';
  hmmProbs: [number, number, number];
  spectralEntropy: number;
  dominantCycleBars: number;
  permutationEntropy: number;
  fftBins: FftBin[];
  vwap: number;
  vwapUpper1s: number;
  vwapLower1s: number;
  vwapZScore: number;
  vwapSeries: number[];
}

export interface LiqCluster {
  price: number;
  side: 'long' | 'short';
  intensity: number;
  leverage: number;
}

export interface DerivativesMetrics {
  markPrice: number;
  indexPrice: number;
  basisBps: number;
  annualizedFundingPct: number;
  annualizedBasisPct: number;
  fundingRatePct: number;
  fundingZScore: number;
  openInterest: number;
  oiChangePct: number;
  quadrant: 'LongBuildUp' | 'ShortBuildUp' | 'ShortSqueeze' | 'LongLiquidation' | 'NeutralRotation';
  liqClusters: LiqCluster[];
}

export interface PairCointegration {
  pairName: string;
  hedgeRatioBeta: number;
  spreadZScore: number;
  adfTStat: number;
  isCointegrated: boolean;
  ouHalfLifeBars: number;
  zHistory: number[];
}

export interface TailRiskMetrics {
  skewness: number;
  excessKurtosis: number;
  var95Pct: number;
  var99Pct: number;
  cvar99Pct: number;
  maxSafeExposurePct: number;
}

export interface CrossAssetMetrics {
  pairs: PairCointegration[];
  correlationSymbols: string[];
  correlationMatrix: number[][];
}

export interface FactorContribution {
  name: string;
  weight: number;
  zScore: number;
  contribution: number;
}

export interface AnomalyAlert {
  id: string;
  severity: 'info' | 'warn' | 'critical';
  title: string;
  detail: string;
  timestampMs: number;
}

export type TradeAction = 'Long' | 'Short' | 'NoTrade';

export type ExecutionProfile =
  | 'BybitPerp'
  | 'BybitPerpMaker'
  | 'OkxSwap'
  | 'OkxSwapMaker'
  | 'BinanceSpot'
  | 'TelegramWalletSpot';

export interface ExecutionCostBreakdown {
  feeBps: number;
  spreadBps: number;
  impactBps: number;
  totalCostBps: number;
}

export interface TradeDecision {
  profile: ExecutionProfile;
  longOnly: boolean;
  action: TradeAction;
  candidateSide: TradeAction;
  horizonMins: number;
  entryPrice: number;
  stopLossPrice: number;
  takeProfitPrice: number;
  rewardRiskRatio: number;
  pWin: number;
  horizonSigmaBps: number;
  expectedGrossBps: number;
  cost: ExecutionCostBreakdown;
  evNetBps: number;
  modelName: string;
  onlineSamples: number;
  onlineBrier: number;
  onlineWeights: [number, number, number, number];
  vetoReasons: string[];
  rationale: string[];
}

export interface PaperPosition {
  id: number;
  symbol: string;
  venue?: VenueId;
  side: TradeAction;
  notionalUsd: number;
  qty: number;
  entryPrice: number;
  markPrice: number;
  stopLossPrice: number;
  takeProfitPrice: number;
  entryFeeUsd: number;
  feeBpsPerSide: number;
  unrealizedPnlUsd: number;
  unrealizedPnlBps: number;
  openedAtMs: number;
  expiresAtMs: number;
}

export interface ClosedPaperTrade {
  id: number;
  symbol: string;
  venue?: VenueId;
  side: TradeAction;
  notionalUsd: number;
  entryPrice: number;
  exitPrice: number;
  grossPnlUsd: number;
  feesUsd: number;
  netPnlUsd: number;
  netPnlBps: number;
  exitReason: string;
  openedAtMs: number;
  closedAtMs: number;
}

export interface PaperLedgerSnapshot {
  autoTrade: boolean;
  orderNotionalUsd: number;
  initialEquityUsd: number;
  cashUsd: number;
  equityUsd: number;
  realizedPnlUsd: number;
  unrealizedPnlUsd: number;
  totalFeesUsd: number;
  winCount: number;
  lossCount: number;
  winRatePct: number;
  profitFactor: number;
  maxDrawdownPct: number;
  openPositions: PaperPosition[];
  closedTrades: ClosedPaperTrade[];
}

export interface PositionPlan {
  signedWeight: number;
  allocationPct: number;
  notionalUsd: number;
  riskToStopUsd: number;
  kellyRawPct: number;
  cvarCapPct: number;
  bindingConstraint: string;
}

export interface VolumeProfileLevels {
  poc: number;
  vah: number;
  val: number;
}

export interface LiquiditySweepEvent {
  direction: 'None' | 'BullishSweep' | 'BearishSweep';
  sweptLevel: number;
  penetrationBps: number;
  confirmedByFlow: boolean;
}

export interface StructureFeatures {
  squeezeIntensity: number;
  sweepSignalRaw: number;
  distToPocSigmaSigned: number;
  vaPosition: number;
}

export interface StructureMetrics {
  isReady: boolean;
  isSqueeze: boolean;
  squeezeIntensity: number;
  garchPctRank: number;
  bbWidth: number;
  kcWidth: number;
  atr20: number;
  tunnelUpper: number;
  tunnelLower: number;
  swingHigh?: number;
  swingLow?: number;
  sweep: LiquiditySweepEvent;
  volumeProfile: VolumeProfileLevels;
  features: StructureFeatures;
}

export type VenueId =
  | 'BinanceSpot'
  | 'BinancePerp'
  | 'BybitLinear'
  | 'BybitSpot'
  | 'OkxSwap'
  | 'TonDex';

export interface InstrumentKey {
  venue: VenueId;
  symbol: string;
}

export interface SymbolCapabilities {
  hasL2Book: boolean;
  hasDerivatives: boolean;
  fundingIntervalHours: number;
  pricePrecision: number;
}

export interface InstrumentMeta {
  key: InstrumentKey;
  rawExchangeSymbol: string;
  priceScaleFactor: number;
  tickSize: number;
  capabilities: SymbolCapabilities;
}

export interface InstrumentAnalytics {
  meta: InstrumentMeta;
  price: number;
  change24hPct: number;
  lastTickMs: number;
  candles: Candle[];
  orderbook: OrderBookMetrics;
  orderflow: OrderFlowMetrics;
  regime: RegimeMetrics;
  derivatives: DerivativesMetrics;
  tailRisk: TailRiskMetrics;
  directionalPressure: number;
  stressIndex: number;
  regimeLabel: string;
  confidenceQuality: number;
  attributions: FactorContribution[];
  alerts: AnomalyAlert[];
  decision: TradeDecision;
  positionPlan: PositionPlan;
  structure: StructureMetrics;
}

export interface SymbolAnalytics {
  symbol: string;
  venue?: VenueId;
  venueLabel?: string;
  pricePrecision?: number;
  price: number;
  change24hPct: number;
  candles: Candle[];
  orderbook: OrderBookMetrics;
  orderflow: OrderFlowMetrics;
  regime: RegimeMetrics;
  derivatives: DerivativesMetrics;
  tailRisk: TailRiskMetrics;
  directionalPressure: number;
  stressIndex: number;
  regimeLabel: string;
  confidenceQuality: number;
  attributions: FactorContribution[];
  alerts: AnomalyAlert[];
  decision: TradeDecision;
  positionPlan?: PositionPlan;
  structure?: StructureMetrics;
}

export interface MarketStatePayload {
  mode: FeedMode;
  updatedAtMs: number;
  feedStatus?: FeedStatus;
  lastLiveTickMs?: number;
  symbols: SymbolAnalytics[];
  crossAsset: CrossAssetMetrics;
}

export interface NetworkInfo {
  lanIps: string[];
  port: number;
  localhostUrl: string;
  lanUrl: string | null;
  adbReverseCmd: string;
  rpId: string;
}

export type WidgetKind = 'price' | 'vpin' | 'regime' | 'statarb' | 'risk';
export type WidgetSize = 'small' | 'medium' | 'large';

export interface HomeWidgetConfig {
  id: string;
  kind: WidgetKind;
  symbol: SymbolCode;
  size: WidgetSize;
}

export interface VaultData {
  widgets: HomeWidgetConfig[];
  vpinAlertThreshold: number;
  zScoreAlertThreshold: number;
  notificationsEnabled?: boolean;
  privateNotes: string;
}
