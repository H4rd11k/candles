//! OKX v5 USDT-Margined Perpetual Swaps public adapter (`VenueId::OkxSwap`).
//!
//! One multiplexed public WebSocket (`wss://ws.okx.com:8443/ws/v5/public`) delivers:
//! - L2 orderbook top-5 snapshots (`books5`, quantities converted to base asset via `ctVal`)
//! - Live trades (`trades`, sizes converted to base asset via `ctVal`)
//! - 24h ticker (`tickers`)
//! - Derivatives (`mark-price`, `funding-rate`, `open-interest` using `oiCcy` / `oi * ctVal`)
//! Plus REST backfill for 1m candles (`volCcy` / `vol * ctVal`) + initial derivatives state.

use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use quant_core::{
    BookLevel, Candle, DerivativesTick, InstrumentKey, InstrumentMeta, Symbol, SymbolCapabilities,
    TradeTick, VenueId,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::{connect_async, tungstenite};
use tracing::{info, warn};

use crate::ingest::now_ms;
use crate::registry::EngineRegistry;

const OKX_WS_URL: &str = "wss://ws.okx.com:8443/ws/v5/public";
const OKX_PING_INTERVAL: Duration = Duration::from_secs(20);
const OKX_READ_TIMEOUT: Duration = Duration::from_secs(30);
const OKX_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum OkxStreamCmd {
    Subscribe(InstrumentMeta),
    Unsubscribe(String), // raw_exchange_symbol e.g. "NOT-USDT-SWAP"
}

/// Default OKX USDT-margined SWAP instruments with their real contract multipliers (`ctVal`).
const DEFAULT_OKX_PRESETS: &[(&str, &str, f64, u8, f64)] = &[
    ("NOT-USDT", "NOT-USDT-SWAP", 0.000001, 6, 100.0),
    ("HMSTR-USDT", "HMSTR-USDT-SWAP", 0.000001, 6, 100.0),
    ("BTC-USDT", "BTC-USDT-SWAP", 0.1, 1, 0.01),
    ("ETH-USDT", "ETH-USDT-SWAP", 0.01, 2, 0.1),
    ("SOL-USDT", "SOL-USDT-SWAP", 0.01, 2, 1.0),
    ("SUI-USDT", "SUI-USDT-SWAP", 0.0001, 4, 1.0),
    ("DOGE-USDT", "DOGE-USDT-SWAP", 0.00001, 5, 1000.0),
];

pub fn populate_default_okx_ct_vals(ct_val_map: &DashMap<String, f64>) {
    for &(_, raw, _, _, ct_val) in DEFAULT_OKX_PRESETS {
        ct_val_map.entry(raw.to_string()).or_insert(ct_val);
    }
}

pub fn default_okx_catalog() -> Vec<InstrumentMeta> {
    DEFAULT_OKX_PRESETS
        .iter()
        .filter_map(|&(canon, raw, tick, prec, _ct_val)| {
            let sym = Symbol::new(canon).ok()?;
            Some(InstrumentMeta {
                key: InstrumentKey::new(VenueId::OkxSwap, sym),
                raw_exchange_symbol: raw.to_string(),
                price_scale_factor: 1.0,
                tick_size: tick,
                capabilities: SymbolCapabilities {
                    has_l2_book: true,
                    has_derivatives: true,
                    funding_interval_hours: 8,
                    price_precision: prec,
                },
            })
        })
        .collect()
}

fn precision_from_tick(tick_str: &str) -> u8 {
    if let Some((_, frac)) = tick_str.split_once('.') {
        let trimmed = frac.trim_end_matches('0');
        (trimmed.len() as u8).clamp(1, 8)
    } else {
        0
    }
}

fn parse_pos_f64(v: &Value) -> Option<f64> {
    v.as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v.as_f64())
        .filter(|x| x.is_finite() && *x > 0.0)
}

fn parse_nonneg_f64(v: &Value) -> Option<f64> {
    v.as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v.as_f64())
        .filter(|x| x.is_finite() && *x >= 0.0)
}

fn parse_u64_flex(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
}

/// Parses an OKX candle row `[ts, o, h, l, c, vol, volCcy, ...]`.
/// Prefers `volCcy` (`arr[6]`, already in base coin); falls back to `vol * ct_val`.
pub fn parse_okx_candle_row(arr: &[Value], ct_val: f64) -> Option<Candle> {
    if arr.len() < 6 {
        return None;
    }
    let ot = parse_u64_flex(&arr[0])?;
    let o = parse_pos_f64(&arr[1])?;
    let h = parse_pos_f64(&arr[2])?;
    let l = parse_pos_f64(&arr[3])?;
    let c = parse_pos_f64(&arr[4])?;
    let vol_base = arr
        .get(6)
        .and_then(parse_nonneg_f64)
        .unwrap_or_else(|| parse_nonneg_f64(&arr[5]).unwrap_or(0.0) * ct_val);
    if ot == 0 {
        return None;
    }
    Some(Candle {
        open_time: ot,
        open: o,
        high: h,
        low: l,
        close: c,
        volume: vol_base,
    })
}

/// Parses OKX open interest in base coin: prefers `oiCcy`, falls back to `oi * ct_val`.
pub fn parse_okx_oi_ccy(item: &Value, ct_val: f64) -> Option<f64> {
    parse_nonneg_f64(&item["oiCcy"])
        .or_else(|| parse_nonneg_f64(&item["oi"]).map(|contracts| contracts * ct_val))
}

/// Parses OKX orderbook levels `[[px, sz, ...], ...]` converting contract `sz` to base units via `ct_val`.
pub fn parse_okx_levels(val: &Value, ct_val: f64) -> Vec<BookLevel> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|it| {
            let p = parse_pos_f64(&it[0])?;
            let q_contracts = parse_nonneg_f64(&it[1])?;
            Some(BookLevel {
                price: p,
                qty: q_contracts * ct_val,
            })
        })
        .collect()
}

/// Per-instrument derivatives buffer so funding/OI arriving before the first `mark-price`
/// are preserved, and duplicate identical tuples are not spammed into `funding_history`.
#[derive(Debug, Default, Clone)]
struct OkxDerivCache {
    mark_price: f64,
    funding_rate: f64,
    open_interest: f64,
    last_emitted: Option<(f64, f64, f64)>,
}

impl OkxDerivCache {
    fn seed_from_engine(&mut self, mark: f64, funding: f64, oi: f64) {
        if self.mark_price <= 0.0 && mark > 0.0 {
            self.mark_price = mark;
        }
        if self.funding_rate == 0.0 && funding != 0.0 {
            self.funding_rate = funding;
        }
        if self.open_interest <= 0.0 && oi > 0.0 {
            self.open_interest = oi;
        }
    }

    fn update_and_emit(
        &mut self,
        mark: Option<f64>,
        funding: Option<f64>,
        oi: Option<f64>,
        ts: u64,
    ) -> Option<DerivativesTick> {
        if let Some(m) = mark {
            if m.is_finite() && m > 0.0 {
                self.mark_price = m;
            }
        }
        if let Some(f) = funding {
            if f.is_finite() {
                self.funding_rate = f;
            }
        }
        if let Some(o) = oi {
            if o.is_finite() && o >= 0.0 {
                self.open_interest = o;
            }
        }

        if self.mark_price <= 0.0 {
            return None;
        }

        let current = (self.mark_price, self.funding_rate, self.open_interest);
        if let Some((pm, pf, po)) = self.last_emitted {
            if (pm - current.0).abs() <= 1e-12
                && (pf - current.1).abs() <= 1e-12
                && (po - current.2).abs() <= 1e-12
            {
                return None;
            }
        }

        self.last_emitted = Some(current);
        Some(DerivativesTick {
            mark_price: self.mark_price,
            index_price: self.mark_price,
            funding_rate: self.funding_rate,
            open_interest: self.open_interest.max(0.0),
            timestamp_ms: ts,
        })
    }
}

pub async fn fetch_okx_swap_instruments(
    client: &reqwest::Client,
    ct_val_map: &DashMap<String, f64>,
) -> Vec<InstrumentMeta> {
    populate_default_okx_ct_vals(ct_val_map);

    let url = "https://www.okx.com/api/v5/public/instruments?instType=SWAP";
    let Ok(resp) = client.get(url).send().await else {
        return default_okx_catalog();
    };
    if !resp.status().is_success() {
        return default_okx_catalog();
    }
    let Ok(val) = resp.json::<Value>().await else {
        return default_okx_catalog();
    };
    let Some(list) = val["data"].as_array() else {
        return default_okx_catalog();
    };

    let mut out = Vec::with_capacity(256);
    let mut seen = std::collections::HashSet::with_capacity(256);

    for item in list {
        if item["state"].as_str() != Some("live") {
            continue;
        }
        if item["settleCcy"].as_str() != Some("USDT") {
            continue;
        }
        let Some(raw) = item["instId"].as_str() else {
            continue;
        };
        let Some(base_quote) = raw.strip_suffix("-SWAP") else {
            continue;
        };
        if !seen.insert(raw.to_string()) {
            continue;
        }
        let Ok(canon) = Symbol::new(base_quote) else {
            continue;
        };
        let tick_str = item["tickSz"].as_str().unwrap_or("0.0001");
        let tick_size = tick_str
            .parse::<f64>()
            .ok()
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(0.0001);
        let price_precision = precision_from_tick(tick_str);
        let ct_val = parse_pos_f64(&item["ctVal"]).unwrap_or(1.0);
        ct_val_map.insert(raw.to_string(), ct_val);

        out.push(InstrumentMeta {
            key: InstrumentKey::new(VenueId::OkxSwap, canon),
            raw_exchange_symbol: raw.to_string(),
            price_scale_factor: 1.0,
            tick_size,
            capabilities: SymbolCapabilities {
                has_l2_book: true,
                has_derivatives: true,
                funding_interval_hours: 8,
                price_precision,
            },
        });
    }

    if out.is_empty() {
        default_okx_catalog()
    } else {
        out
    }
}

pub struct OkxBackfill {
    pub candles: Vec<Candle>,
    pub open_24h: f64,
    pub deriv_tick: Option<DerivativesTick>,
}

pub async fn backfill_okx_swap(
    meta: &InstrumentMeta,
    ct_val: f64,
    client: &reqwest::Client,
) -> Option<OkxBackfill> {
    let raw = &meta.raw_exchange_symbol;
    let kline_url =
        format!("https://www.okx.com/api/v5/market/candles?instId={raw}&bar=1m&limit=200");
    let ticker_url = format!("https://www.okx.com/api/v5/market/ticker?instId={raw}");
    let mark_url =
        format!("https://www.okx.com/api/v5/public/mark-price?instType=SWAP&instId={raw}");
    let funding_url = format!("https://www.okx.com/api/v5/public/funding-rate?instId={raw}");
    let oi_url =
        format!("https://www.okx.com/api/v5/public/open-interest?instType=SWAP&instId={raw}");

    let (k_res, t_res, m_res, f_res, oi_res) = tokio::join!(
        client.get(&kline_url).send(),
        client.get(&ticker_url).send(),
        client.get(&mark_url).send(),
        client.get(&funding_url).send(),
        client.get(&oi_url).send(),
    );

    let mut candles = Vec::new();
    if let Ok(r) = k_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(list) = v["data"].as_array() {
                    candles.reserve(list.len());
                    for row in list {
                        if let Some(arr) = row.as_array() {
                            if let Some(c) = parse_okx_candle_row(arr, ct_val) {
                                candles.push(c);
                            }
                        }
                    }
                    // OKX v5 returns newest-first -> reverse to strict chronological order
                    candles.reverse();
                }
            }
        }
    }

    let mut open_24h = 0.0_f64;
    let mut last_px = 0.0_f64;
    if let Ok(r) = t_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(it) = v["data"].as_array().and_then(|a| a.first()) {
                    open_24h = parse_pos_f64(&it["open24h"]).unwrap_or(0.0);
                    last_px = parse_pos_f64(&it["last"]).unwrap_or(0.0);
                }
            }
        }
    }

    let mut mark_px = last_px;
    if let Ok(r) = m_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(it) = v["data"].as_array().and_then(|a| a.first()) {
                    if let Some(m) = parse_pos_f64(&it["markPx"]) {
                        mark_px = m;
                    }
                }
            }
        }
    }

    let mut funding = 0.0_f64;
    if let Ok(r) = f_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(it) = v["data"].as_array().and_then(|a| a.first()) {
                    funding = it["fundingRate"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|x| x.is_finite())
                        .unwrap_or(0.0);
                }
            }
        }
    }

    let mut oi = 0.0_f64;
    if let Ok(r) = oi_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(it) = v["data"].as_array().and_then(|a| a.first()) {
                    oi = parse_okx_oi_ccy(it, ct_val).unwrap_or(0.0);
                }
            }
        }
    }

    let deriv_tick = if mark_px > 0.0 {
        Some(DerivativesTick {
            mark_price: mark_px,
            index_price: mark_px,
            funding_rate: funding,
            open_interest: oi.max(0.0),
            timestamp_ms: now_ms(),
        })
    } else {
        None
    };

    if candles.is_empty() && deriv_tick.is_none() {
        None
    } else {
        Some(OkxBackfill {
            candles,
            open_24h,
            deriv_tick,
        })
    }
}

fn okx_sub_args(raw: &str) -> Vec<Value> {
    vec![
        serde_json::json!({ "channel": "books5", "instId": raw }),
        serde_json::json!({ "channel": "trades", "instId": raw }),
        serde_json::json!({ "channel": "tickers", "instId": raw }),
        serde_json::json!({ "channel": "mark-price", "instId": raw }),
        serde_json::json!({ "channel": "funding-rate", "instId": raw }),
        serde_json::json!({ "channel": "open-interest", "instId": raw }),
    ]
}

pub fn spawn_okx_swap_stream(
    registry: Arc<EngineRegistry>,
    mut cmd_rx: mpsc::Receiver<OkxStreamCmd>,
) {
    tokio::spawn(async move {
        let mut active_raw: HashMap<String, InstrumentKey> = HashMap::new();
        let mut deriv_cache: HashMap<String, OkxDerivCache> = HashMap::new();
        let mut backoff_ms: u64 = 1_000;

        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    OkxStreamCmd::Subscribe(meta) => {
                        active_raw.insert(meta.raw_exchange_symbol, meta.key);
                    }
                    OkxStreamCmd::Unsubscribe(raw) => {
                        active_raw.remove(&raw);
                        deriv_cache.remove(&raw);
                    }
                }
            }

            let connect_res =
                tokio::time::timeout(OKX_CONNECT_TIMEOUT, connect_async(OKX_WS_URL)).await;

            match connect_res {
                Ok(Ok((ws_stream, _))) => {
                    info!("Connected to OKX v5 Swap public WebSocket");
                    registry.okx_connected.store(true, Ordering::Relaxed);
                    backoff_ms = 1_000;
                    let (mut ws_write, mut ws_read) = ws_stream.split();

                    let mut init_sub_failed = false;
                    if !active_raw.is_empty() {
                        let all_args: Vec<Value> =
                            active_raw.keys().flat_map(|r| okx_sub_args(r)).collect();
                        for chunk in all_args.chunks(18) {
                            let msg = serde_json::json!({ "op": "subscribe", "args": chunk });
                            if ws_write
                                .send(tungstenite::Message::Text(msg.to_string().into()))
                                .await
                                .is_err()
                            {
                                warn!("OKX v5 WS initial subscribe send failed; reconnecting");
                                init_sub_failed = true;
                                break;
                            }
                        }
                    }

                    if !init_sub_failed {
                        let mut ping_iv = tokio::time::interval(OKX_PING_INTERVAL);
                        ping_iv.set_missed_tick_behavior(MissedTickBehavior::Skip);
                        ping_iv.tick().await;
                        let mut read_deadline = Instant::now() + OKX_READ_TIMEOUT;

                        loop {
                            tokio::select! {
                                _ = tokio::time::sleep_until(read_deadline) => {
                                    warn!("OKX v5 WS read timeout; reconnecting");
                                    break;
                                }
                                _ = ping_iv.tick() => {
                                    if ws_write.send(tungstenite::Message::Text("ping".into())).await.is_err() {
                                        break;
                                    }
                                }
                                Some(cmd) = cmd_rx.recv() => {
                                    match cmd {
                                        OkxStreamCmd::Subscribe(meta) => {
                                            let raw = meta.raw_exchange_symbol.clone();
                                            active_raw.insert(raw.clone(), meta.key);
                                            let msg = serde_json::json!({ "op": "subscribe", "args": okx_sub_args(&raw) });
                                            if ws_write.send(tungstenite::Message::Text(msg.to_string().into())).await.is_err() {
                                                break;
                                            }
                                        }
                                        OkxStreamCmd::Unsubscribe(raw) => {
                                            active_raw.remove(&raw);
                                            deriv_cache.remove(&raw);
                                            let msg = serde_json::json!({ "op": "unsubscribe", "args": okx_sub_args(&raw) });
                                            if ws_write.send(tungstenite::Message::Text(msg.to_string().into())).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                                frame = ws_read.next() => {
                                    match frame {
                                        Some(Ok(tungstenite::Message::Text(txt))) => {
                                            read_deadline = Instant::now() + OKX_READ_TIMEOUT;
                                            if txt.as_str() == "pong" {
                                                continue;
                                            }
                                            let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue; };
                                            if val["event"].as_str() == Some("error") {
                                                let code = val["code"].as_str().unwrap_or("");
                                                let msg = val["msg"].as_str().unwrap_or("unknown");
                                                warn!("OKX v5 WS error event (code={code}): {msg}");
                                                continue;
                                            }
                                            let Some(channel) = val["arg"]["channel"].as_str() else { continue; };
                                            let Some(raw_sym) = val["arg"]["instId"].as_str() else { continue; };
                                            let Some(key) = active_raw.get(raw_sym).cloned() else { continue; };
                                            let Some(entry) = registry.engines.get(&key) else { continue; };
                                            let rt_arc = Arc::clone(entry.value());
                                            drop(entry);

                                            let Some(data_arr) = val["data"].as_array() else { continue; };
                                            let ct_val = registry.okx_ct_val(raw_sym);

                                            match channel {
                                                "books5" => {
                                                    if let Some(d) = data_arr.first() {
                                                        let bids = parse_okx_levels(&d["bids"], ct_val);
                                                        let asks = parse_okx_levels(&d["asks"], ct_val);
                                                        let seq = parse_u64_flex(&d["seqId"]).unwrap_or(0);
                                                        let ts = parse_u64_flex(&d["ts"]).unwrap_or_else(now_ms);
                                                        let mut rt = rt_arc.write().await;
                                                        rt.engine.book.apply_snapshot(seq, &bids, &asks);
                                                        rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(ts);
                                                    }
                                                }
                                                "trades" => {
                                                    let mut rt = rt_arc.write().await;
                                                    for tr in data_arr {
                                                        let price = parse_pos_f64(&tr["px"]).unwrap_or(0.0);
                                                        let qty_contracts = parse_pos_f64(&tr["sz"]).unwrap_or(0.0);
                                                        let qty = qty_contracts * ct_val;
                                                        let side = tr["side"].as_str().unwrap_or("buy");
                                                        let t_ms = parse_u64_flex(&tr["ts"]).unwrap_or_else(now_ms);
                                                        if price > 0.0 && qty > 0.0 {
                                                            rt.engine.last_price = price;
                                                            rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(t_ms);
                                                            rt.engine.flow.on_trade(TradeTick {
                                                                price,
                                                                qty,
                                                                is_buyer_maker: side == "sell",
                                                                timestamp_ms: t_ms,
                                                            });
                                                            rt.engine.book.record_executed_trade(t_ms, qty);
                                                            rt.engine.regime.update_live_tick(price, qty, t_ms);
                                                        }
                                                    }
                                                }
                                                "tickers" => {
                                                    if let Some(d) = data_arr.first() {
                                                        let ts = parse_u64_flex(&d["ts"]).unwrap_or_else(now_ms);
                                                        let mut rt = rt_arc.write().await;
                                                        if let Some(op) = parse_pos_f64(&d["open24h"]) {
                                                            rt.engine.open_24h = op;
                                                        }
                                                        if let Some(lp) = parse_pos_f64(&d["last"]) {
                                                            rt.engine.last_price = lp;
                                                        }
                                                        rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(ts);
                                                    }
                                                }
                                                "mark-price" | "funding-rate" | "open-interest" => {
                                                    if let Some(d) = data_arr.first() {
                                                        let ts = parse_u64_flex(&d["ts"]).unwrap_or_else(now_ms);
                                                        let mark = parse_pos_f64(&d["markPx"]);
                                                        let funding = d["fundingRate"]
                                                            .as_str()
                                                            .and_then(|s| s.parse::<f64>().ok())
                                                            .filter(|x| x.is_finite());
                                                        let oi = parse_okx_oi_ccy(d, ct_val);

                                                        let cache = deriv_cache.entry(raw_sym.to_string()).or_default();
                                                        let mut rt = rt_arc.write().await;
                                                        let prev_m = rt.engine.deriv.metrics(0.0);
                                                        cache.seed_from_engine(
                                                            prev_m.mark_price,
                                                            prev_m.funding_rate_pct / 100.0,
                                                            prev_m.open_interest,
                                                        );
                                                        if let Some(tick) = cache.update_and_emit(mark, funding, oi, ts) {
                                                            rt.engine.deriv.on_tick(tick);
                                                        }
                                                        rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(ts);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                        Some(Ok(tungstenite::Message::Ping(p))) => {
                                            read_deadline = Instant::now() + OKX_READ_TIMEOUT;
                                            if ws_write.send(tungstenite::Message::Pong(p)).await.is_err() {
                                                break;
                                            }
                                        }
                                        Some(Ok(tungstenite::Message::Pong(_))) => {
                                            read_deadline = Instant::now() + OKX_READ_TIMEOUT;
                                        }
                                        Some(Ok(tungstenite::Message::Close(_))) | Some(Err(_)) | None => {
                                            warn!("OKX v5 WS disconnected; reconnecting");
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    registry.okx_connected.store(false, Ordering::Relaxed);
                }
                Ok(Err(e)) => {
                    warn!("OKX v5 WS connect failed ({e}); retrying in {backoff_ms}ms");
                }
                Err(_) => {
                    warn!("OKX v5 WS connect timeout; retrying in {backoff_ms}ms");
                }
            }

            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(30_000);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_okx_ct_val_oi_ccy_and_candle_vol_conversion() {
        // 1. Orderbook levels multiply contract sz by ctVal (BTC-USDT-SWAP ctVal = 0.01)
        let raw_levels = json!([["65000.5", "250", "0", "3"], ["65000.0", "100", "0", "1"]]);
        let levels = parse_okx_levels(&raw_levels, 0.01);
        assert_eq!(levels.len(), 2);
        assert!((levels[0].qty - 2.5).abs() < 1e-9);
        assert!((levels[1].qty - 1.0).abs() < 1e-9);

        // 2. Open interest prefers oiCcy; falls back to oi * ctVal
        let oi_with_ccy = json!({ "oi": "5000", "oiCcy": "50.25" });
        assert!((parse_okx_oi_ccy(&oi_with_ccy, 0.01).unwrap() - 50.25).abs() < 1e-9);

        let oi_contracts_only = json!({ "oi": "5000" });
        assert!((parse_okx_oi_ccy(&oi_contracts_only, 0.01).unwrap() - 50.0).abs() < 1e-9);

        // 3. Candle row prefers volCcy (arr[6]); falls back to arr[5] * ctVal
        let row_with_ccy = vec![
            json!("1700000000000"),
            json!("65000"),
            json!("65100"),
            json!("64900"),
            json!("65050"),
            json!("1000"),
            json!("10.5"),
        ];
        let c1 = parse_okx_candle_row(&row_with_ccy, 0.01).unwrap();
        assert!((c1.volume - 10.5).abs() < 1e-9);

        let row_fallback = vec![
            json!("1700000000000"),
            json!("65000"),
            json!("65100"),
            json!("64900"),
            json!("65050"),
            json!("1000"),
        ];
        let c2 = parse_okx_candle_row(&row_fallback, 0.01).unwrap();
        assert!((c2.volume - 10.0).abs() < 1e-9);

        // 4. Derivatives cache buffers funding/OI before first mark-price and suppresses duplicates
        let mut cache = OkxDerivCache::default();
        assert!(cache.update_and_emit(None, Some(0.0001), None, 1000).is_none());
        assert!(cache.update_and_emit(None, None, Some(1234.5), 1001).is_none());
        let emitted = cache.update_and_emit(Some(65000.0), None, None, 1002).unwrap();
        assert!((emitted.mark_price - 65000.0).abs() < 1e-9);
        assert!((emitted.funding_rate - 0.0001).abs() < 1e-12);
        assert!((emitted.open_interest - 1234.5).abs() < 1e-9);
        // Duplicate identical tick is suppressed
        assert!(cache.update_and_emit(Some(65000.0), None, None, 1003).is_none());
        // Changed funding emits
        let emitted2 = cache.update_and_emit(None, Some(0.0002), None, 1004).unwrap();
        assert!((emitted2.funding_rate - 0.0002).abs() < 1e-12);
    }
}
