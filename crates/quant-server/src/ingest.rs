use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{SinkExt, StreamExt};
use quant_core::{
    simulator::SymbolEngine, BookLevel, Candle, DecisionConfig, DerivativesTick, FeedMode,
    MarketSimulator, MarketStatePayload, SymbolId, SyncStatus, TradeTick,
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::{connect_async, tungstenite};
use tracing::{info, warn};

use crate::auth::AuthManager;

pub const MAX_WS_CLIENTS: usize = 64;
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const WS_PING_INTERVAL: Duration = Duration::from_secs(15);
const WS_IDLE_DEADLINE: Duration = Duration::from_secs(30);
const BINANCE_WS_READ_TIMEOUT: Duration = Duration::from_secs(15);
const BINANCE_WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_24H_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct SnapshotBundle {
    pub payload: Arc<MarketStatePayload>,
    pub json: Arc<String>,
    pub live_payload: Arc<MarketStatePayload>,
}

impl SnapshotBundle {
    pub fn from_payloads(
        payload: Arc<MarketStatePayload>,
        live_payload: Arc<MarketStatePayload>,
    ) -> Self {
        let json = Arc::new(serde_json::to_string(payload.as_ref()).unwrap_or_default());
        Self {
            payload,
            json,
            live_payload,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub hub: Arc<RwLock<EngineHub>>,
    pub paper: Arc<RwLock<crate::paper::PaperLedger>>,
    pub registry: Arc<crate::registry::EngineRegistry>,
    pub snap_tx: watch::Sender<SnapshotBundle>,
    pub snap_rx: watch::Receiver<SnapshotBundle>,
    pub auth: AuthManager,
    pub ws_semaphore: Arc<Semaphore>,
    pub ws_clients: Arc<AtomicUsize>,
    pub server_port: u16,
}

pub fn compute_live_feed_status(
    ws_connected: bool,
    last_live_tick_ms: u64,
    now: u64,
) -> &'static str {
    if last_live_tick_ms == 0 {
        return "stale";
    }
    let age_ms = now.saturating_sub(last_live_tick_ms);
    if ws_connected && age_ms <= 5_000 {
        "live"
    } else if age_ms <= 30_000 {
        "degraded"
    } else {
        "stale"
    }
}

pub struct EngineHub {
    pub mode: FeedMode,
    /// Dedicated live Binance engines — NEVER contaminated by simulator modes
    pub live_engines: [SymbolEngine; 4],
    /// Isolated stress-test simulator engines — cloned from live prices on mode switch
    pub sim_engines: [SymbolEngine; 4],
    pub sim: MarketSimulator,
    pub last_snapshot: Arc<MarketStatePayload>,
    pub last_live_snapshot: Arc<MarketStatePayload>,
    pub last_live_tick_ms: u64,
    pub binance_ws_connected: Arc<AtomicBool>,
}

impl EngineHub {
    pub fn new_bootstrapped() -> Self {
        let mut live_engines = [
            SymbolEngine::new(SymbolId::BTCUSDT, 47250.0, 1.5),
            SymbolEngine::new(SymbolId::ETHUSDT, 2650.0, 12.0),
            SymbolEngine::new(SymbolId::SOLUSDT, 145.0, 60.0),
            SymbolEngine::new(SymbolId::BNBUSDT, 580.0, 18.0),
        ];
        let mut sim = MarketSimulator::new(20261220);
        let now = now_ms();
        sim.warmup(&mut live_engines, now);
        let sim_engines = live_engines.clone();
        // Honest initial feed_status: "stale" until real Binance live data arrives
        let initial_snap = Arc::new(MarketSimulator::build_payload_with_status(
            &live_engines,
            FeedMode::Live,
            now,
            "stale",
            0,
        ));
        Self {
            mode: FeedMode::Live,
            live_engines,
            sim_engines,
            sim,
            last_snapshot: Arc::clone(&initial_snap),
            last_live_snapshot: initial_snap,
            last_live_tick_ms: 0,
            binance_ws_connected: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn live_feed_status(&self, now: u64) -> &'static str {
        compute_live_feed_status(
            self.binance_ws_connected.load(Ordering::Relaxed),
            self.last_live_tick_ms,
            now,
        )
    }

    pub fn set_decision_config(&mut self, cfg: DecisionConfig) {
        for eng in &mut self.live_engines {
            eng.decision_config = cfg;
        }
        for eng in &mut self.sim_engines {
            eng.decision_config = cfg;
        }
        self.refresh_snapshot_at(now_ms());
    }

    pub fn set_mode(&mut self, mode: FeedMode) {
        if mode != FeedMode::Live && mode != self.mode {
            // Seed simulator cleanly from current real live market state with fresh churn window
            self.sim_engines = self.live_engines.clone();
            for eng in &mut self.sim_engines {
                eng.book.reset_churn();
            }
        }
        self.mode = mode;
        self.refresh_snapshot_at(now_ms());
    }

    pub fn refresh_snapshot(&mut self) {
        self.refresh_snapshot_at(now_ms());
    }

    pub fn refresh_snapshot_at(&mut self, now: u64) {
        for eng in &mut self.live_engines {
            eng.sync_structure_closed_candles(now);
            eng.maybe_update_online_model(now);
        }
        if self.mode != FeedMode::Live {
            for eng in &mut self.sim_engines {
                eng.sync_structure_closed_candles(now);
            }
        }
        let live_status = self.live_feed_status(now);
        if self.mode == FeedMode::Live {
            let live_snap = Arc::new(MarketSimulator::build_payload_with_status(
                &self.live_engines,
                FeedMode::Live,
                now,
                live_status,
                self.last_live_tick_ms,
            ));
            self.last_live_snapshot = Arc::clone(&live_snap);
            self.last_snapshot = live_snap;
        } else {
            let live_stale = now.saturating_sub(self.last_live_snapshot.updated_at_ms) >= 1_000
                || self.last_live_snapshot.last_live_tick_ms != self.last_live_tick_ms
                || self.last_live_snapshot.feed_status != live_status;
            if live_stale {
                self.last_live_snapshot = Arc::new(MarketSimulator::build_payload_with_status(
                    &self.live_engines,
                    FeedMode::Live,
                    now,
                    live_status,
                    self.last_live_tick_ms,
                ));
            }
            self.last_snapshot = Arc::new(MarketSimulator::build_payload_with_status(
                &self.sim_engines,
                self.mode,
                now,
                "sim",
                self.last_live_tick_ms,
            ));
        }
    }

    pub fn current_payloads(&self) -> (Arc<MarketStatePayload>, Arc<MarketStatePayload>) {
        (
            Arc::clone(&self.last_snapshot),
            Arc::clone(&self.last_live_snapshot),
        )
    }
}

pub fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(6))
        .pool_max_idle_per_host(8)
        .build()
        .expect("Failed to construct shared reqwest::Client")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1_797_774_800_000)
}

#[derive(Deserialize)]
pub struct ModeRequest {
    pub mode: FeedMode,
}

#[derive(Serialize)]
pub struct ModeResponse {
    pub mode: FeedMode,
}

pub async fn get_snapshot(State(state): State<AppState>) -> Response {
    let json = state.snap_rx.borrow().json.clone();
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        (*json).clone(),
    )
        .into_response()
}

pub async fn post_mode(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ModeRequest>,
) -> Response {
    if state.auth.require_auth() && !state.auth.is_authenticated(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Authentication required" })),
        )
            .into_response();
    }

    let (payload, live_payload) = {
        let mut hub = state.hub.write().await;
        hub.set_mode(req.mode);
        hub.current_payloads()
    };
    // Serialize JSON strictly outside hub.write()
    let bundle = SnapshotBundle::from_payloads(payload, live_payload);
    state.snap_tx.send_replace(bundle);
    Json(ModeResponse { mode: req.mode }).into_response()
}

pub async fn ws_handler(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    // Origin validation is already enforced by security_middleware on /ws.
    let Ok(permit) = state.ws_semaphore.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Too many WebSocket clients").into_response();
    };
    ws.on_upgrade(move |socket| handle_ws(socket, state, permit))
}

struct WsClientGuard {
    counter: Arc<AtomicUsize>,
    _permit: OwnedSemaphorePermit,
}

impl WsClientGuard {
    fn new(counter: Arc<AtomicUsize>, permit: OwnedSemaphorePermit) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self {
            counter,
            _permit: permit,
        }
    }
}

impl Drop for WsClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn send_with_timeout(socket: &mut WebSocket, msg: Message) -> bool {
    tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(msg))
        .await
        .map_or(false, |res| res.is_ok())
}

async fn handle_ws(mut socket: WebSocket, state: AppState, permit: OwnedSemaphorePermit) {
    let _guard = WsClientGuard::new(state.ws_clients.clone(), permit);
    let mut rx = state.snap_rx.clone();

    let initial_json = rx.borrow_and_update().json.clone();
    if !send_with_timeout(&mut socket, Message::Text((*initial_json).clone().into())).await {
        return;
    }

    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ping_interval.tick().await; // consume immediate initial tick
    let mut last_activity = Instant::now();

    loop {
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let payload_json = rx.borrow_and_update().json.clone();
                if !send_with_timeout(&mut socket, Message::Text((*payload_json).clone().into())).await {
                    break;
                }
            }
            _ = ping_interval.tick() => {
                if last_activity.elapsed() >= WS_IDLE_DEADLINE {
                    break;
                }
                if !send_with_timeout(&mut socket, Message::Ping(Vec::new().into())).await {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Ping(p))) => {
                        last_activity = Instant::now();
                        if !send_with_timeout(&mut socket, Message::Pong(p)).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {
                        last_activity = Instant::now();
                    }
                }
            }
        }
    }
}

fn retry_after_secs(resp: &reqwest::Response) -> Option<u64> {
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 418 {
        let secs = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(5, 120);
        Some(secs)
    } else {
        None
    }
}

async fn fetch_open_24h_map(client: &reqwest::Client) -> Result<[f64; 4], Option<u64>> {
    let mut open_24h_map = [0.0_f64; 4];
    let ticker_url = "https://api.binance.com/api/v3/ticker/24hr?symbols=%5B%22BTCUSDT%22,%22ETHUSDT%22,%22SOLUSDT%22,%22BNBUSDT%22%5D";
    let resp = client.get(ticker_url).send().await.map_err(|_| None)?;
    if let Some(wait) = retry_after_secs(&resp) {
        return Err(Some(wait));
    }
    if !resp.status().is_success() {
        return Err(None);
    }
    let items = resp
        .json::<Vec<serde_json::Value>>()
        .await
        .map_err(|_| None)?;
    for it in items {
        if let Some(sym) = it["symbol"].as_str().and_then(SymbolId::from_str_strict) {
            if let Some(op) = it["openPrice"].as_str().and_then(|x| x.parse::<f64>().ok()) {
                if op.is_finite() && op > 0.0 {
                    open_24h_map[sym.index()] = op;
                }
            }
        }
    }
    Ok(open_24h_map)
}

pub async fn bootstrap_binance_rest(
    hub: Arc<RwLock<EngineHub>>,
    snap_tx: watch::Sender<SnapshotBundle>,
    client: reqwest::Client,
) {
    let open_24h_map = fetch_open_24h_map(&client).await.unwrap_or([0.0_f64; 4]);
    let mut got_live_data = false;

    for sym in SymbolId::ALL {
        let s = sym.as_str();
        let idx = sym.index();

        let kline_url =
            format!("https://api.binance.com/api/v3/klines?symbol={s}&interval=1m&limit=200");
        if let Ok(resp) = client.get(&kline_url).send().await {
            if resp.status().is_success() {
                if let Ok(rows) = resp.json::<Vec<Vec<serde_json::Value>>>().await {
                    let mut candles = Vec::with_capacity(rows.len());
                    let mut vol_sum = 0.0;
                    for r in &rows {
                        if r.len() >= 6 {
                            let ot = r[0].as_u64().unwrap_or(0);
                            let o = r[1].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                            let h = r[2].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                            let l = r[3].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                            let c = r[4].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                            let v = r[5].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                            if c > 0.0 {
                                vol_sum += v;
                                candles.push(Candle {
                                    open_time: ot,
                                    open: o,
                                    high: h,
                                    low: l,
                                    close: c,
                                    volume: v,
                                });
                            }
                        }
                    }
                    if !candles.is_empty() {
                        got_live_data = true;
                        let mut guard = hub.write().await;
                        let eng = &mut guard.live_engines[idx];
                        // Clear synthetic warmup candles so there is ZERO artificial price jump seam!
                        eng.regime.reset();
                        eng.flow.reset();
                        eng.deriv.reset();
                        eng.reset_online_model();
                        eng.reset_structure();
                        eng.open_24h = if open_24h_map[idx] > 0.0 {
                            open_24h_map[idx]
                        } else {
                            candles.first().map(|c| c.open).unwrap_or(eng.open_24h)
                        };
                        eng.last_price = candles.last().map(|c| c.close).unwrap_or(eng.last_price);
                        eng.flow.calibrate_bucket_size(vol_sum / candles.len() as f64);
                        for c in candles {
                            eng.regime.push_candle(c);
                        }
                        eng.sync_structure_closed_candles(now_ms());
                    }
                }
            }
        }

        let depth_url = format!("https://api.binance.com/api/v3/depth?symbol={s}&limit=100");
        if let Ok(resp) = client.get(&depth_url).send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    let last_id = val["lastUpdateId"].as_u64().unwrap_or(0);
                    let bids = parse_levels(&val["bids"]);
                    let asks = parse_levels(&val["asks"]);
                    if last_id > 0 && !bids.is_empty() && !asks.is_empty() {
                        got_live_data = true;
                        let mut guard = hub.write().await;
                        guard.live_engines[idx]
                            .book
                            .apply_snapshot(last_id, &bids, &asks);
                    }
                }
            }
        }
    }

    let (payload, live_payload) = {
        let mut guard = hub.write().await;
        if got_live_data {
            guard.last_live_tick_ms = guard.last_live_tick_ms.max(now_ms());
        }
        guard.refresh_snapshot();
        guard.current_payloads()
    };
    snap_tx.send_replace(SnapshotBundle::from_payloads(payload, live_payload));
    info!("Binance REST bootstrap completed (clean live candles + 24h open + L2 depth)");
}

fn parse_levels(arr: &serde_json::Value) -> Vec<BookLevel> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|it| {
            let p = it[0].as_str()?.parse::<f64>().ok()?;
            let q = it[1].as_str()?.parse::<f64>().ok()?;
            Some(BookLevel { price: p, qty: q })
        })
        .collect()
}

type DepthDiffEvent = (u64, u64, Vec<BookLevel>, Vec<BookLevel>, u64);

enum DepthSyncState {
    Synced,
    Resyncing { buffer: VecDeque<DepthDiffEvent> },
}

struct DepthResyncResult {
    generation: u64,
    idx: usize,
    snapshot: Option<(u64, Vec<BookLevel>, Vec<BookLevel>)>,
    backoff_secs: Option<u64>,
}

pub fn spawn_background_loops(
    hub: Arc<RwLock<EngineHub>>,
    paper: Arc<RwLock<crate::paper::PaperLedger>>,
    snap_tx: watch::Sender<SnapshotBundle>,
    ws_clients: Arc<AtomicUsize>,
    client: reqwest::Client,
) {
    // 1. 4 Hz watch-channel snapshot & simulator tick loop (serializes JSON strictly outside hub.write)
    let hub_tick = hub.clone();
    let paper_tick = paper.clone();
    let tx_tick = snap_tx.clone();
    let ws_clients_tick = ws_clients.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut idle_tick_counter: u64 = 0;
        loop {
            interval.tick().await;
            let active_ws = ws_clients_tick.load(Ordering::Relaxed);
            idle_tick_counter = idle_tick_counter.wrapping_add(1);
            let should_serialize = active_ws > 0 || idle_tick_counter % 4 == 0;

            let now = now_ms();
            let (payload, live_payload) = {
                let mut guard = hub_tick.write().await;
                let h = &mut *guard;
                if h.mode != FeedMode::Live {
                    h.sim.step(&mut h.sim_engines, h.mode, now);
                }
                if !should_serialize && h.mode == FeedMode::Live {
                    continue;
                }
                h.refresh_snapshot_at(now);
                h.current_payloads()
            };

            // Mark-to-market open Paper Trading positions & trigger SL/TP/Timeout/Auto-entry outside hub.write()
            paper_tick.write().await.on_market_tick(&payload, now);

            if should_serialize {
                let bundle = SnapshotBundle::from_payloads(payload, live_payload);
                tx_tick.send_replace(bundle);
            } else {
                // No WS subscribers: keep watch payloads fresh without paying JSON serialization cost
                let existing_json = tx_tick.borrow().json.clone();
                tx_tick.send_replace(SnapshotBundle {
                    payload,
                    json: existing_json,
                    live_payload,
                });
            }
        }
    });

    // 2. Live Binance Futures OI & Funding poller (every 5s) + periodic 24h open refresh (every 5 min)
    let hub_fut = hub.clone();
    let client_fut = client.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_24h_refresh = Instant::now();

        loop {
            interval.tick().await;

            // Periodic 24h open refresh every 5 minutes
            if last_24h_refresh.elapsed() >= OPEN_24H_REFRESH_INTERVAL {
                match fetch_open_24h_map(&client_fut).await {
                    Ok(open_map) => {
                        last_24h_refresh = Instant::now();
                        let mut guard = hub_fut.write().await;
                        for (idx, &op) in open_map.iter().enumerate() {
                            if op > 0.0 {
                                guard.live_engines[idx].open_24h = op;
                            }
                        }
                    }
                    Err(Some(wait)) => {
                        warn!("Binance 24h ticker rate-limited; backing off {wait}s");
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                        continue;
                    }
                    Err(None) => {
                        // Retry on next cycle after a short delay rather than every 5s
                        last_24h_refresh =
                            Instant::now() - OPEN_24H_REFRESH_INTERVAL + Duration::from_secs(30);
                    }
                }
            }

            let mut rate_limit_wait: Option<u64> = None;
            for sym in SymbolId::ALL {
                let s = sym.as_str();
                let idx = sym.index();
                let prem_url = format!("https://fapi.binance.com/fapi/v1/premiumIndex?symbol={s}");
                let oi_url = format!("https://fapi.binance.com/fapi/v1/openInterest?symbol={s}");
                let (prem_res, oi_res) = tokio::join!(
                    client_fut.get(&prem_url).send(),
                    client_fut.get(&oi_url).send()
                );

                let (mut mark, mut index_p, mut funding) = (0.0_f64, 0.0_f64, 0.0_f64);
                let mut oi_parsed: Option<f64> = None;

                if let Ok(r) = prem_res {
                    if let Some(wait) = retry_after_secs(&r) {
                        rate_limit_wait = Some(rate_limit_wait.map_or(wait, |w| w.max(wait)));
                    } else if r.status().is_success() {
                        if let Ok(v) = r.json::<serde_json::Value>().await {
                            mark = v["markPrice"]
                                .as_str()
                                .and_then(|x| x.parse().ok())
                                .unwrap_or(0.0);
                            index_p = v["indexPrice"]
                                .as_str()
                                .and_then(|x| x.parse().ok())
                                .unwrap_or(0.0);
                            funding = v["lastFundingRate"]
                                .as_str()
                                .and_then(|x| x.parse().ok())
                                .unwrap_or(0.0);
                        }
                    }
                }

                if let Ok(r) = oi_res {
                    if let Some(wait) = retry_after_secs(&r) {
                        rate_limit_wait = Some(rate_limit_wait.map_or(wait, |w| w.max(wait)));
                    } else if r.status().is_success() {
                        if let Ok(v) = r.json::<serde_json::Value>().await {
                            if let Some(parsed) =
                                v["openInterest"].as_str().and_then(|x| x.parse::<f64>().ok())
                            {
                                if parsed.is_finite() && parsed > 0.0 {
                                    oi_parsed = Some(parsed);
                                }
                            }
                        }
                    }
                }

                if mark.is_finite()
                    && mark > 0.0
                    && index_p.is_finite()
                    && index_p >= 0.0
                    && funding.is_finite()
                {
                    let now = now_ms();
                    let mut guard = hub_fut.write().await;
                    // Preserve last valid OI on partial failure — NEVER overwrite with 0.0!
                    let oi = oi_parsed
                        .unwrap_or_else(|| guard.live_engines[idx].deriv.latest_open_interest());
                    guard.live_engines[idx].deriv.on_tick(DerivativesTick {
                        mark_price: mark,
                        index_price: index_p,
                        funding_rate: funding,
                        open_interest: oi,
                        timestamp_ms: now,
                    });
                    guard.last_live_tick_ms = guard.last_live_tick_ms.max(now);
                }

                if let Some(wait) = rate_limit_wait {
                    warn!("Binance Futures REST rate-limited (429/418); backing off {wait}s");
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    break;
                }
            }
        }
    });

    // 3. Live Binance Spot WebSocket multiplexed stream with Pong, 15s read timeout,
    //    jittered exponential backoff (1s..30s), and per-symbol L2 resync state machine
    let client_ws = client;
    tokio::spawn(async move {
        let ws_url = "wss://stream.binance.com:9443/stream?streams=btcusdt@depth@100ms/btcusdt@aggTrade/ethusdt@depth@100ms/ethusdt@aggTrade/solusdt@depth@100ms/solusdt@aggTrade/bnbusdt@depth@100ms/bnbusdt@aggTrade";
        let ws_connected = hub.read().await.binance_ws_connected.clone();
        let (resync_tx, mut resync_rx) = mpsc::channel::<DepthResyncResult>(32);

        let mut backoff_ms: u64 = 1_000;
        let mut generation: u64 = 0;

        loop {
            generation = generation.wrapping_add(1);
            let mut sync_states = [
                DepthSyncState::Synced,
                DepthSyncState::Synced,
                DepthSyncState::Synced,
                DepthSyncState::Synced,
            ];
            let mut resync_cooldown_until = [0u64; 4];

            let connect_res =
                tokio::time::timeout(BINANCE_WS_CONNECT_TIMEOUT, connect_async(ws_url)).await;

            match connect_res {
                Ok(Ok((ws_stream, _))) => {
                    info!("Connected to Binance Spot multiplexed WebSocket");
                    ws_connected.store(true, Ordering::Relaxed);
                    let connected_at = Instant::now();
                    let (mut ws_write, mut ws_read) = ws_stream.split();
                    let mut read_deadline = Instant::now() + BINANCE_WS_READ_TIMEOUT;

                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep_until(read_deadline) => {
                                warn!("Binance Spot WS read timeout (15s silence); reconnecting");
                                break;
                            }
                            Some(resync) = resync_rx.recv() => {
                                if resync.generation != generation {
                                    continue;
                                }
                                let idx = resync.idx;
                                let prev_state = std::mem::replace(&mut sync_states[idx], DepthSyncState::Synced);
                                if let Some(wait) = resync.backoff_secs {
                                    resync_cooldown_until[idx] = now_ms().saturating_add(wait * 1_000);
                                } else if resync.snapshot.is_none() {
                                    resync_cooldown_until[idx] = now_ms().saturating_add(2_000);
                                }
                                if let (DepthSyncState::Resyncing { buffer }, Some((last_id, sbids, sasks))) =
                                    (prev_state, resync.snapshot)
                                {
                                    let now = now_ms();
                                    let mut guard = hub.write().await;
                                    guard.live_engines[idx]
                                        .book
                                        .apply_snapshot(last_id, &sbids, &sasks);
                                    for (fu, lu, b, a, bts) in buffer {
                                        if lu >= last_id + 1 {
                                            if matches!(
                                                guard.live_engines[idx]
                                                    .book
                                                    .apply_diff(fu, lu, &b, &a, bts),
                                                SyncStatus::GapDetected { .. }
                                            ) {
                                                // Snapshot predates buffered stream; next diff will retry cleanly
                                                resync_cooldown_until[idx] = now.saturating_add(1_500);
                                                break;
                                            }
                                        }
                                    }
                                    guard.last_live_tick_ms = guard.last_live_tick_ms.max(now);
                                }
                            }
                            frame = ws_read.next() => {
                                match frame {
                                    Some(Ok(tungstenite::Message::Ping(payload))) => {
                                        read_deadline = Instant::now() + BINANCE_WS_READ_TIMEOUT;
                                        if ws_write.send(tungstenite::Message::Pong(payload)).await.is_err() {
                                            warn!("Failed to reply Pong to Binance Spot WS; reconnecting");
                                            break;
                                        }
                                    }
                                    Some(Ok(tungstenite::Message::Pong(_))) => {
                                        read_deadline = Instant::now() + BINANCE_WS_READ_TIMEOUT;
                                    }
                                    Some(Ok(tungstenite::Message::Close(c))) => {
                                        warn!("Binance Spot WS closed ({c:?}); reconnecting");
                                        break;
                                    }
                                    Some(Err(e)) => {
                                        warn!("Binance Spot WS error ({e}); reconnecting");
                                        break;
                                    }
                                    None => {
                                        warn!("Binance Spot WS stream ended; reconnecting");
                                        break;
                                    }
                                    Some(Ok(tungstenite::Message::Text(txt))) => {
                                        read_deadline = Instant::now() + BINANCE_WS_READ_TIMEOUT;
                                        if connected_at.elapsed() >= Duration::from_secs(10) {
                                            backoff_ms = 1_000;
                                        }

                                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
                                            continue;
                                        };
                                        let stream = val["stream"].as_str().unwrap_or("");
                                        let data = &val["data"];
                                        let sym_str = stream.split('@').next().unwrap_or("");
                                        let Some(sym) = SymbolId::from_str_strict(sym_str) else {
                                            continue;
                                        };
                                        let idx = sym.index();

                                        if stream.ends_with("@aggTrade") {
                                            let price = data["p"].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                                            let qty = data["q"].as_str().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                                            let is_buyer_maker = data["m"].as_bool().unwrap_or(false);
                                            let now = now_ms();
                                            let ts = data["T"].as_u64().unwrap_or(now);
                                            if price > 0.0 && qty > 0.0 {
                                                let mut guard = hub.write().await;
                                                let eng = &mut guard.live_engines[idx];
                                                eng.last_price = price;
                                                eng.flow.on_trade(TradeTick {
                                                    price,
                                                    qty,
                                                    is_buyer_maker,
                                                    timestamp_ms: ts,
                                                });
                                                eng.book.record_executed_trade(ts, qty);
                                                eng.regime.update_live_tick(price, qty, ts);
                                                guard.last_live_tick_ms = guard.last_live_tick_ms.max(now);
                                            }
                                        } else if stream.contains("@depth") {
                                            let first_u = data["U"].as_u64().unwrap_or(0);
                                            let final_u = data["u"].as_u64().unwrap_or(0);
                                            let bids = parse_levels(&data["b"]);
                                            let asks = parse_levels(&data["a"]);
                                            let ts = now_ms();

                                            match &mut sync_states[idx] {
                                                DepthSyncState::Resyncing { buffer } => {
                                                    // Buffer ALL live WS diffs while REST depth snapshot is inflight
                                                    buffer.push_back((first_u, final_u, bids, asks, ts));
                                                    while buffer.len() > 256 {
                                                        buffer.pop_front();
                                                    }
                                                }
                                                DepthSyncState::Synced => {
                                                    let status = {
                                                        let mut guard = hub.write().await;
                                                        let st = guard.live_engines[idx]
                                                            .book
                                                            .apply_diff(first_u, final_u, &bids, &asks, ts);
                                                        if st == SyncStatus::Applied {
                                                            guard.last_live_tick_ms = guard.last_live_tick_ms.max(ts);
                                                        }
                                                        st
                                                    };
                                                    if matches!(status, SyncStatus::GapDetected { .. })
                                                        && ts >= resync_cooldown_until[idx]
                                                    {
                                                        let mut buffer = VecDeque::with_capacity(64);
                                                        buffer.push_back((first_u, final_u, bids, asks, ts));
                                                        sync_states[idx] = DepthSyncState::Resyncing { buffer };

                                                        let client_resync = client_ws.clone();
                                                        let tx_resync = resync_tx.clone();
                                                        let gen = generation;
                                                        tokio::spawn(async move {
                                                            let url = format!(
                                                                "https://api.binance.com/api/v3/depth?symbol={}&limit=100",
                                                                sym.as_str()
                                                            );
                                                            let mut snapshot = None;
                                                            let mut backoff_secs = None;
                                                            if let Ok(resp) = client_resync.get(&url).send().await {
                                                                if let Some(wait) = retry_after_secs(&resp) {
                                                                    backoff_secs = Some(wait);
                                                                } else if resp.status().is_success() {
                                                                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                                                                        let last_id = val["lastUpdateId"].as_u64().unwrap_or(0);
                                                                        let sbids = parse_levels(&val["bids"]);
                                                                        let sasks = parse_levels(&val["asks"]);
                                                                        if last_id > 0 && !sbids.is_empty() && !sasks.is_empty() {
                                                                            snapshot = Some((last_id, sbids, sasks));
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            let _ = tx_resync
                                                                .send(DepthResyncResult {
                                                                    generation: gen,
                                                                    idx,
                                                                    snapshot,
                                                                    backoff_secs,
                                                                })
                                                                .await;
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }

                    ws_connected.store(false, Ordering::Relaxed);
                }
                Ok(Err(e)) => {
                    warn!("Binance WS connect failed ({e}); retrying with backoff");
                }
                Err(_) => {
                    warn!("Binance WS connect timed out; retrying with backoff");
                }
            }

            let jitter_ms: u64 = rand::thread_rng().gen_range(0..=500);
            let sleep_ms = backoff_ms.saturating_add(jitter_ms);
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
            backoff_ms = (backoff_ms * 2).min(30_000);
        }
    });
}
