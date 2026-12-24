//! Bybit v5 Linear Perpetuals public adapter (`MODULE C`).
//!
//! One multiplexed public WebSocket (`wss://stream.bybit.com/v5/public/linear`) delivers:
//! - L2 orderbook (`orderbook.50.{SYM}`, snapshot + delta)
//! - Trades (`publicTrade.{SYM}`)
//! - Derivatives (`tickers.{SYM}`: markPrice, indexPrice, fundingRate, openInterest, prevPrice24h)
//! Zero REST polling for funding/OI => zero IP ban risk even at 50–100+ altcoins.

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

const BYBIT_WS_URL: &str = "wss://stream.bybit.com/v5/public/linear";
const BYBIT_PING_INTERVAL: Duration = Duration::from_secs(20);
const BYBIT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const BYBIT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum BybitStreamCmd {
    Subscribe(InstrumentMeta),
    Unsubscribe(String), // raw_exchange_symbol e.g. "TONUSDT"
}

pub fn default_bybit_catalog() -> Vec<InstrumentMeta> {
    let presets: &[(&str, &str, f64, u8, f64)] = &[
        ("TON-USDT", "TONUSDT", 0.0001, 4, 1.0),
        ("BTC-USDT", "BTCUSDT", 0.1, 1, 1.0),
        ("ETH-USDT", "ETHUSDT", 0.01, 2, 1.0),
        ("SOL-USDT", "SOLUSDT", 0.01, 2, 1.0),
        ("BNB-USDT", "BNBUSDT", 0.01, 2, 1.0),
        ("SUI-USDT", "SUIUSDT", 0.0001, 4, 1.0),
        ("DOGE-USDT", "DOGEUSDT", 0.00001, 5, 1.0),
        ("NOT-USDT", "NOTUSDT", 0.000001, 6, 1.0),
        ("ARB-USDT", "ARBUSDT", 0.0001, 4, 1.0),
        ("1000PEPE-USDT", "1000PEPEUSDT", 0.000001, 6, 1000.0),
        ("XRP-USDT", "XRPUSDT", 0.0001, 4, 1.0),
        ("ADA-USDT", "ADAUSDT", 0.0001, 4, 1.0),
    ];
    presets
        .iter()
        .filter_map(|&(canon, raw, tick, prec, scale)| {
            let sym = Symbol::new(canon).ok()?;
            Some(InstrumentMeta {
                key: InstrumentKey::new(VenueId::BybitLinear, sym),
                raw_exchange_symbol: raw.to_string(),
                price_scale_factor: scale,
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

pub async fn fetch_bybit_linear_instruments(client: &reqwest::Client) -> Vec<InstrumentMeta> {
    let mut out = Vec::with_capacity(600);
    let mut seen = std::collections::HashSet::with_capacity(600);
    let mut cursor = String::new();

    for _page in 0..5 {
        let url = if cursor.is_empty() {
            "https://api.bybit.com/v5/market/instruments-info?category=linear&limit=1000".to_string()
        } else {
            format!(
                "https://api.bybit.com/v5/market/instruments-info?category=linear&limit=1000&cursor={cursor}"
            )
        };
        let Ok(resp) = client.get(&url).send().await else {
            break;
        };
        if !resp.status().is_success() {
            break;
        }
        let Ok(val) = resp.json::<Value>().await else {
            break;
        };
        let Some(list) = val["result"]["list"].as_array() else {
            break;
        };

        for item in list {
            if item["status"].as_str() != Some("Trading") {
                continue;
            }
            if item["contractType"].as_str() != Some("LinearPerpetual") {
                continue;
            }
            if item["quoteCoin"].as_str() != Some("USDT") {
                continue;
            }
            let Some(raw) = item["symbol"].as_str() else {
                continue;
            };
            if !seen.insert(raw.to_string()) {
                continue;
            }
            let Ok(canon) = Symbol::from_exchange_pair(raw) else {
                continue;
            };
            let tick_size = item["priceFilter"]["tickSize"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|t| t.is_finite() && *t > 0.0)
                .unwrap_or(0.0001);
            let price_precision = item["priceScale"]
                .as_str()
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(4)
                .min(8);
            let funding_mins = item["fundingInterval"].as_u64().unwrap_or(480);
            let funding_hours = ((funding_mins / 60).clamp(1, 24)) as u8;
            let price_scale_factor = if raw.starts_with("1000000") {
                1_000_000.0
            } else if raw.starts_with("10000") {
                10_000.0
            } else if raw.starts_with("1000") {
                1_000.0
            } else {
                1.0
            };

            out.push(InstrumentMeta {
                key: InstrumentKey::new(VenueId::BybitLinear, canon),
                raw_exchange_symbol: raw.to_string(),
                price_scale_factor,
                tick_size,
                capabilities: SymbolCapabilities {
                    has_l2_book: true,
                    has_derivatives: true,
                    funding_interval_hours: funding_hours,
                    price_precision,
                },
            });
        }

        let next = val["result"]["nextPageCursor"].as_str().unwrap_or("").trim();
        if next.is_empty() {
            break;
        }
        cursor = next.to_string();
    }

    if out.is_empty() {
        default_bybit_catalog()
    } else {
        out
    }
}

pub struct BybitBackfill {
    pub candles: Vec<Candle>,
    pub open_24h: f64,
    pub deriv_tick: Option<DerivativesTick>,
}

pub async fn backfill_bybit_linear(
    meta: &InstrumentMeta,
    client: &reqwest::Client,
) -> Option<BybitBackfill> {
    let raw = &meta.raw_exchange_symbol;
    let kline_url =
        format!("https://api.bybit.com/v5/market/kline?category=linear&symbol={raw}&interval=1&limit=200");
    let ticker_url =
        format!("https://api.bybit.com/v5/market/tickers?category=linear&symbol={raw}");

    let (k_res, t_res) = tokio::join!(client.get(&kline_url).send(), client.get(&ticker_url).send());

    let mut candles = Vec::new();
    if let Ok(r) = k_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(list) = v["result"]["list"].as_array() {
                    candles.reserve(list.len());
                    for row in list {
                        if let Some(arr) = row.as_array() {
                            if arr.len() >= 6 {
                                let ot = arr[0].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                let o = arr[1].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                let h = arr[2].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                let l = arr[3].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                let c = arr[4].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                let vol = arr[5].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                if ot > 0 && c > 0.0 {
                                    candles.push(Candle {
                                        open_time: ot,
                                        open: o,
                                        high: h,
                                        low: l,
                                        close: c,
                                        volume: vol,
                                    });
                                }
                            }
                        }
                    }
                    // Bybit v5 returns newest-first -> reverse to strict chronological order!
                    candles.reverse();
                }
            }
        }
    }

    let mut open_24h = 0.0_f64;
    let mut deriv_tick = None;
    if let Ok(r) = t_res {
        if r.status().is_success() {
            if let Ok(v) = r.json::<Value>().await {
                if let Some(it) = v["result"]["list"].as_array().and_then(|a| a.first()) {
                    open_24h = it["prevPrice24h"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let mark = it["markPrice"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let index = it["indexPrice"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(mark);
                    let funding = it["fundingRate"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let oi = it["openInterest"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    if mark > 0.0 {
                        deriv_tick = Some(DerivativesTick {
                            mark_price: mark,
                            index_price: index,
                            funding_rate: funding,
                            open_interest: oi,
                            timestamp_ms: now_ms(),
                        });
                    }
                }
            }
        }
    }

    if candles.is_empty() && deriv_tick.is_none() {
        None
    } else {
        Some(BybitBackfill {
            candles,
            open_24h,
            deriv_tick,
        })
    }
}

fn parse_bybit_levels(val: &Value) -> Vec<BookLevel> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|it| {
            let p = it[0].as_str()?.parse::<f64>().ok()?;
            let q = it[1].as_str()?.parse::<f64>().ok()?;
            Some(BookLevel { price: p, qty: q })
        })
        .collect()
}

fn topic_args(raw: &str) -> Vec<String> {
    vec![
        format!("orderbook.50.{raw}"),
        format!("publicTrade.{raw}"),
        format!("tickers.{raw}"),
    ]
}

pub fn spawn_bybit_linear_stream(
    registry: Arc<EngineRegistry>,
    mut cmd_rx: mpsc::Receiver<BybitStreamCmd>,
) {
    tokio::spawn(async move {
        let mut active_raw: HashMap<String, InstrumentKey> = HashMap::new();
        let mut backoff_ms: u64 = 1_000;

        loop {
            // Drain any queued subscribe/unsubscribe commands before connecting
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    BybitStreamCmd::Subscribe(meta) => {
                        active_raw.insert(meta.raw_exchange_symbol, meta.key);
                    }
                    BybitStreamCmd::Unsubscribe(raw) => {
                        active_raw.remove(&raw);
                    }
                }
            }

            let connect_res =
                tokio::time::timeout(BYBIT_CONNECT_TIMEOUT, connect_async(BYBIT_WS_URL)).await;

            match connect_res {
                Ok(Ok((ws_stream, _))) => {
                    info!("Connected to Bybit v5 Linear public WebSocket");
                    registry.bybit_connected.store(true, Ordering::Relaxed);
                    backoff_ms = 1_000;
                    let (mut ws_write, mut ws_read) = ws_stream.split();

                    // Re-subscribe all currently tracked symbols on (re)connect
                    if !active_raw.is_empty() {
                        let all_args: Vec<String> =
                            active_raw.keys().flat_map(|r| topic_args(r)).collect();
                        for chunk in all_args.chunks(10) {
                            let msg = serde_json::json!({ "op": "subscribe", "args": chunk });
                            if ws_write
                                .send(tungstenite::Message::Text(msg.to_string().into()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }

                    let mut ping_iv = tokio::time::interval(BYBIT_PING_INTERVAL);
                    ping_iv.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    ping_iv.tick().await;
                    let mut read_deadline = Instant::now() + BYBIT_READ_TIMEOUT;

                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep_until(read_deadline) => {
                                warn!("Bybit v5 WS read timeout; reconnecting");
                                break;
                            }
                            _ = ping_iv.tick() => {
                                if ws_write.send(tungstenite::Message::Text(r#"{"op":"ping"}"#.into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(cmd) = cmd_rx.recv() => {
                                match cmd {
                                    BybitStreamCmd::Subscribe(meta) => {
                                        let raw = meta.raw_exchange_symbol.clone();
                                        active_raw.insert(raw.clone(), meta.key);
                                        let msg = serde_json::json!({ "op": "subscribe", "args": topic_args(&raw) });
                                        if ws_write.send(tungstenite::Message::Text(msg.to_string().into())).await.is_err() {
                                            break;
                                        }
                                    }
                                    BybitStreamCmd::Unsubscribe(raw) => {
                                        active_raw.remove(&raw);
                                        let msg = serde_json::json!({ "op": "unsubscribe", "args": topic_args(&raw) });
                                        if ws_write.send(tungstenite::Message::Text(msg.to_string().into())).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            frame = ws_read.next() => {
                                match frame {
                                    Some(Ok(tungstenite::Message::Text(txt))) => {
                                        read_deadline = Instant::now() + BYBIT_READ_TIMEOUT;
                                        let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue; };
                                        let Some(topic) = val["topic"].as_str() else { continue; };
                                        let Some(raw_sym) = topic.rsplit('.').next() else { continue; };
                                        let Some(key) = active_raw.get(raw_sym).cloned() else { continue; };
                                        let Some(entry) = registry.engines.get(&key) else { continue; };
                                        let rt_arc = Arc::clone(entry.value());
                                        drop(entry);

                                        let ts = val["ts"].as_u64().unwrap_or_else(now_ms);
                                        let data = &val["data"];

                                        if topic.starts_with("orderbook.") {
                                            let bids = parse_bybit_levels(&data["b"]);
                                            let asks = parse_bybit_levels(&data["a"]);
                                            let seq = data["seq"].as_u64().or_else(|| data["u"].as_u64()).unwrap_or(0);
                                            let msg_type = val["type"].as_str().unwrap_or("delta");
                                            let mut rt = rt_arc.write().await;
                                            if msg_type == "snapshot" {
                                                rt.engine.book.apply_snapshot(seq, &bids, &asks);
                                            } else {
                                                rt.engine.book.apply_direct_delta(seq, &bids, &asks, ts);
                                            }
                                            rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(ts);
                                        } else if topic.starts_with("publicTrade.") {
                                            if let Some(trades) = data.as_array() {
                                                let mut rt = rt_arc.write().await;
                                                for tr in trades {
                                                    let price = tr["p"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                                    let qty = tr["v"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                                                    let side = tr["S"].as_str().unwrap_or("Buy");
                                                    let t_ms = tr["T"].as_u64().unwrap_or(ts);
                                                    if price > 0.0 && qty > 0.0 {
                                                        rt.engine.last_price = price;
                                                        rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(t_ms);
                                                        rt.engine.flow.on_trade(TradeTick {
                                                            price,
                                                            qty,
                                                            is_buyer_maker: side == "Sell",
                                                            timestamp_ms: t_ms,
                                                        });
                                                        rt.engine.book.record_executed_trade(t_ms, qty);
                                                        rt.engine.regime.update_live_tick(price, qty, t_ms);
                                                    }
                                                }
                                            }
                                        } else if topic.starts_with("tickers.") {
                                            let mut rt = rt_arc.write().await;
                                            if let Some(op) = data["prevPrice24h"].as_str().and_then(|s| s.parse::<f64>().ok()) {
                                                if op > 0.0 {
                                                    rt.engine.open_24h = op;
                                                }
                                            }
                                            if let Some(lp) = data["lastPrice"].as_str().and_then(|s| s.parse::<f64>().ok()) {
                                                if lp > 0.0 {
                                                    rt.engine.last_price = lp;
                                                }
                                            }
                                            let prev_m = rt.engine.deriv.metrics(0.0);
                                            let mark = data["markPrice"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(prev_m.mark_price);
                                            let index = data["indexPrice"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(prev_m.index_price);
                                            let funding = data["fundingRate"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(prev_m.funding_rate_pct / 100.0);
                                            let oi = data["openInterest"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(prev_m.open_interest);
                                            if mark > 0.0 {
                                                rt.engine.deriv.on_tick(DerivativesTick {
                                                    mark_price: mark,
                                                    index_price: index.max(0.0),
                                                    funding_rate: funding,
                                                    open_interest: oi.max(0.0),
                                                    timestamp_ms: ts,
                                                });
                                            }
                                            rt.engine.last_tick_ms = rt.engine.last_tick_ms.max(ts);
                                        }
                                    }
                                    Some(Ok(tungstenite::Message::Ping(p))) => {
                                        read_deadline = Instant::now() + BYBIT_READ_TIMEOUT;
                                        if ws_write.send(tungstenite::Message::Pong(p)).await.is_err() {
                                            break;
                                        }
                                    }
                                    Some(Ok(tungstenite::Message::Pong(_))) => {
                                        read_deadline = Instant::now() + BYBIT_READ_TIMEOUT;
                                    }
                                    Some(Ok(tungstenite::Message::Close(_))) | Some(Err(_)) | None => {
                                        warn!("Bybit v5 WS disconnected; reconnecting");
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    registry.bybit_connected.store(false, Ordering::Relaxed);
                }
                Ok(Err(e)) => {
                    warn!("Bybit v5 WS connect failed ({e}); retrying in {backoff_ms}ms");
                }
                Err(_) => {
                    warn!("Bybit v5 WS connect timeout; retrying in {backoff_ms}ms");
                }
            }

            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(30_000);
        }
    });
}
