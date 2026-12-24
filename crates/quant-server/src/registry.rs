//! Sharded lock-free `DashMap` multi-venue `EngineRegistry` + lazy subscription & eviction (`MODULE C`).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use dashmap::DashMap;
use quant_core::{
    ExecutionProfile, InstrumentAnalytics, InstrumentEngine, InstrumentKey, InstrumentMeta, Symbol,
    VenueId, WatchlistStripItem,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, RwLock, Semaphore};
use tracing::info;

use crate::bybit::{
    backfill_bybit_linear, default_bybit_catalog, fetch_bybit_linear_instruments,
    spawn_bybit_linear_stream, BybitStreamCmd,
};
use crate::ingest::{now_ms, AppState};

const IDLE_EVICTION_MS: u64 = 10 * 60_000; // Evict unpinned dynamic altcoins after 10m idle
const MAX_DYNAMIC_ENGINES: usize = 64;

pub struct InstrumentRuntime {
    pub engine: InstrumentEngine,
    pub last_accessed_ms: u64,
    pub pinned: bool,
    pub backfilled: bool,
}

pub struct EngineRegistry {
    pub engines: DashMap<InstrumentKey, Arc<RwLock<InstrumentRuntime>>>,
    pub catalog: RwLock<Vec<InstrumentMeta>>,
    pub bybit_connected: Arc<AtomicBool>,
    bybit_cmd_tx: mpsc::Sender<BybitStreamCmd>,
    backfill_sem: Arc<Semaphore>,
    http_client: reqwest::Client,
}

impl EngineRegistry {
    pub fn new(http_client: reqwest::Client) -> (Arc<Self>, mpsc::Receiver<BybitStreamCmd>) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<BybitStreamCmd>(128);
        let reg = Arc::new(Self {
            engines: DashMap::new(),
            catalog: RwLock::new(default_bybit_catalog()),
            bybit_connected: Arc::new(AtomicBool::new(false)),
            bybit_cmd_tx: cmd_tx,
            backfill_sem: Arc::new(Semaphore::new(6)),
            http_client,
        });
        (reg, cmd_rx)
    }

    pub fn spawn_background(self: &Arc<Self>, cmd_rx: mpsc::Receiver<BybitStreamCmd>) {
        // 1. Live Bybit v5 Linear multiplexed WebSocket
        spawn_bybit_linear_stream(Arc::clone(self), cmd_rx);

        // 2. Refresh full Bybit Linear perpetual catalog + pin SUI-USDT on boot
        let reg_boot = Arc::clone(self);
        tokio::spawn(async move {
            let fresh = fetch_bybit_linear_instruments(&reg_boot.http_client).await;
            let count = fresh.len();
            *reg_boot.catalog.write().await = fresh;
            info!("Bybit v5 Linear catalog loaded ({count} active USDT perpetuals)");

            for sym_name in ["SUI-USDT", "TON-USDT", "XRP-USDT"] {
                if let Ok(sym) = Symbol::new(sym_name) {
                    if reg_boot
                        .ensure_subscribed(VenueId::BybitLinear, &sym, true)
                        .await
                        .is_ok()
                    {
                        break;
                    }
                }
            }
        });

        // 3. Periodic idle eviction task (every 60s)
        let reg_evict = Arc::clone(self);
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(60));
            iv.tick().await;
            loop {
                iv.tick().await;
                let now = now_ms();
                let mut to_evict = Vec::new();
                for entry in reg_evict.engines.iter() {
                    if let Ok(rt) = entry.value().try_read() {
                        if !rt.pinned && now.saturating_sub(rt.last_accessed_ms) > IDLE_EVICTION_MS
                        {
                            to_evict.push((
                                entry.key().clone(),
                                rt.engine.meta.raw_exchange_symbol.clone(),
                            ));
                        }
                    }
                }
                for (key, raw) in to_evict {
                    reg_evict.engines.remove(&key);
                    let _ = reg_evict
                        .bybit_cmd_tx
                        .try_send(BybitStreamCmd::Unsubscribe(raw));
                }
            }
        });
    }

    pub async fn find_meta(&self, venue: VenueId, symbol: &Symbol) -> Option<InstrumentMeta> {
        let cat = self.catalog.read().await;
        cat.iter()
            .find(|m| m.key.venue == venue && m.key.symbol == *symbol)
            .cloned()
    }

    pub async fn ensure_subscribed(
        &self,
        venue: VenueId,
        symbol: &Symbol,
        pinned: bool,
    ) -> Result<Arc<RwLock<InstrumentRuntime>>, String> {
        if venue != VenueId::BybitLinear {
            return Err(format!("Площадка {} пока не подключена для динамических подписок (используйте BybitLinear)", venue.as_str()));
        }
        let key = InstrumentKey::new(venue, symbol.clone());
        let now = now_ms();

        if let Some(existing) = self.engines.get(&key) {
            let arc = Arc::clone(existing.value());
            drop(existing);
            let mut rt = arc.write().await;
            rt.last_accessed_ms = now;
            if pinned {
                rt.pinned = true;
            }
            drop(rt);
            return Ok(arc);
        }

        if self.engines.len() >= MAX_DYNAMIC_ENGINES {
            return Err(format!(
                "Достигнут лимит активных динамических инструментов ({MAX_DYNAMIC_ENGINES})"
            ));
        }

        let meta = self
            .find_meta(venue, symbol)
            .await
            .ok_or_else(|| format!("Инструмент {symbol} не найден на {}", venue.as_str()))?;

        let runtime = Arc::new(RwLock::new(InstrumentRuntime {
            engine: InstrumentEngine::new(meta.clone()),
            last_accessed_ms: now,
            pinned,
            backfilled: false,
        }));
        self.engines.insert(key, Arc::clone(&runtime));

        // Subscribe on Bybit WS immediately
        let _ = self
            .bybit_cmd_tx
            .send(BybitStreamCmd::Subscribe(meta.clone()))
            .await;

        // Bound concurrent REST backfills to 6 via semaphore
        if let Ok(_permit) = self.backfill_sem.acquire().await {
            if let Some(bf) = backfill_bybit_linear(&meta, &self.http_client).await {
                let mut rt = runtime.write().await;
                if let Some(dt) = bf.deriv_tick {
                    rt.engine.deriv.on_tick(dt);
                }
                rt.engine.load_backfill(bf.candles, bf.open_24h, now_ms());
                rt.backfilled = true;
            }
        }

        Ok(runtime)
    }

    pub async fn snapshot_instrument(
        &self,
        venue: VenueId,
        symbol: &Symbol,
        profile: ExecutionProfile,
        equity_usd: f64,
    ) -> Result<InstrumentAnalytics, String> {
        let rt_arc = self.ensure_subscribed(venue, symbol, false).await?;
        let now = now_ms();
        let mut rt = rt_arc.write().await;
        rt.last_accessed_ms = now;
        Ok(rt.engine.snapshot(now, profile, equity_usd))
    }

    pub async fn watchlist_strip(&self, profile: ExecutionProfile) -> Vec<WatchlistStripItem> {
        let now = now_ms();
        let arcs: Vec<Arc<RwLock<InstrumentRuntime>>> = self
            .engines
            .iter()
            .map(|e| Arc::clone(e.value()))
            .collect();
        let mut out = Vec::with_capacity(arcs.len());
        for arc in arcs {
            let mut rt = arc.write().await;
            out.push(rt.engine.strip_item(now, profile));
        }
        out.sort_by(|a, b| a.key.symbol.as_str().cmp(b.key.symbol.as_str()));
        out
    }
}

// ============================================================================
// HTTP Handlers: Search Instruments, Dynamic Instrument Analytics, Strip
// ============================================================================

#[derive(Deserialize)]
pub struct SearchInstrumentsQuery {
    pub q: Option<String>,
    pub venue: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchlistStripResponse {
    pub bybit_connected: bool,
    pub count: usize,
    pub items: Vec<WatchlistStripItem>,
}

fn parse_venue(raw: &str) -> Option<VenueId> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bybitlinear" | "bybit" | "bybit-linear" => Some(VenueId::BybitLinear),
        "bybitspot" | "bybit-spot" => Some(VenueId::BybitSpot),
        "binancespot" | "binance" => Some(VenueId::BinanceSpot),
        "binanceperp" => Some(VenueId::BinancePerp),
        "okxswap" | "okx" => Some(VenueId::OkxSwap),
        "tondex" | "ton" => Some(VenueId::TonDex),
        _ => None,
    }
}

pub async fn get_instruments_search(
    State(state): State<AppState>,
    Query(query): Query<SearchInstrumentsQuery>,
) -> Response {
    let q = query
        .q
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let venue_filter = query.venue.as_deref().and_then(parse_venue);
    let limit = query.limit.unwrap_or(30).clamp(1, 100);

    let cat = state.registry.catalog.read().await;
    let items: Vec<InstrumentMeta> = cat
        .iter()
        .filter(|m| venue_filter.map_or(true, |vf| m.key.venue == vf))
        .filter(|m| {
            q.is_empty()
                || m.key.symbol.as_str().contains(&q)
                || m.raw_exchange_symbol.contains(&q)
        })
        .take(limit)
        .cloned()
        .collect();

    Json(items).into_response()
}

pub async fn get_dynamic_instrument(
    State(state): State<AppState>,
    Path((venue_raw, symbol_raw)): Path<(String, String)>,
) -> Response {
    let Some(venue) = parse_venue(&venue_raw) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Unsupported venue" })),
        )
            .into_response();
    };
    let Ok(symbol) = Symbol::from_exchange_pair(&symbol_raw) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid symbol format" })),
        )
            .into_response();
    };

    let profile = state.hub.read().await.live_engines[0].decision_config.profile;
    let equity = state.paper.read().await.snapshot().equity_usd;

    match state
        .registry
        .snapshot_instrument(venue, &symbol, profile, equity)
        .await
    {
        Ok(analytics) => Json(analytics).into_response(),
        Err(msg) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

pub async fn get_watchlist_strip(State(state): State<AppState>) -> Response {
    let profile = state.hub.read().await.live_engines[0].decision_config.profile;
    let items = state.registry.watchlist_strip(profile).await;
    Json(WatchlistStripResponse {
        bybit_connected: state.registry.bybit_connected.load(Ordering::Relaxed),
        count: items.len(),
        items,
    })
    .into_response()
}
