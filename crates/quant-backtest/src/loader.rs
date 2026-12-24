//! Historical 1-minute OHLCV + taker-buy kline downloader with local CSV caching (`data/history/`).

use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quant_core::{Candle, VenueId};
use serde_json::Value;

const ONE_MIN_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy)]
pub struct HistoryBar {
    pub candle: Candle,
    pub buy_volume: f64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn cache_path(data_dir: &Path, venue: VenueId, raw_symbol: &str, days: u64) -> PathBuf {
    data_dir
        .join("history")
        .join(format!("{}_{}_{}d_1m.csv", venue.as_str(), raw_symbol, days))
}

/// Loads 1m bars from CSV cache if present and sufficiently populated; otherwise downloads
/// `days` of 1m closed candles from Binance Spot or Bybit v5 Linear and caches to disk.
pub async fn load_or_fetch_bars(
    client: &reqwest::Client,
    data_dir: &Path,
    venue: VenueId,
    raw_symbol: &str,
    days: u64,
) -> Result<Vec<HistoryBar>, String> {
    let path = cache_path(data_dir, venue, raw_symbol, days);
    let expected_min = (days * 1440 * 80) / 100;

    if path.exists() {
        if let Ok(cached) = read_bars_csv(&path) {
            if cached.len() as u64 >= expected_min {
                eprintln!(
                    "[loader] Loaded {} cached 1m bars for {}:{} from {}",
                    cached.len(),
                    venue.as_str(),
                    raw_symbol,
                    path.display()
                );
                return Ok(cached);
            }
        }
    }

    eprintln!(
        "[loader] Downloading {} days of 1m history for {}:{}...",
        days,
        venue.as_str(),
        raw_symbol
    );
    let bars = match venue {
        VenueId::BinanceSpot => fetch_binance_1m(client, raw_symbol, days).await?,
        VenueId::BybitLinear => fetch_bybit_linear_1m(client, raw_symbol, days).await?,
        other => return Err(format!("Unsupported history venue: {}", other.as_str())),
    };

    if bars.len() < 300 {
        return Err(format!(
            "Too few bars downloaded for {}:{} ({})",
            venue.as_str(),
            raw_symbol,
            bars.len()
        ));
    }

    write_bars_csv(&path, &bars)?;
    eprintln!("[loader] Saved {} bars to {}", bars.len(), path.display());
    Ok(bars)
}

async fn fetch_binance_1m(
    client: &reqwest::Client,
    raw_symbol: &str,
    days: u64,
) -> Result<Vec<HistoryBar>, String> {
    let end_ms = now_ms().saturating_sub(ONE_MIN_MS);
    let mut cursor = end_ms.saturating_sub(days * 86_400_000);
    let mut out = Vec::with_capacity((days * 1440) as usize);

    while cursor < end_ms {
        let url = format!(
            "https://api.binance.com/api/v3/klines?symbol={raw_symbol}&interval=1m&startTime={cursor}&limit=1000"
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Binance klines request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Binance klines HTTP {}", resp.status()));
        }
        let rows: Vec<Vec<Value>> = resp
            .json()
            .await
            .map_err(|e| format!("Binance klines JSON parse failed: {e}"))?;
        if rows.is_empty() {
            break;
        }

        let mut last_ts = cursor;
        for row in &rows {
            if row.len() < 10 {
                continue;
            }
            let open_time = row[0].as_u64().unwrap_or(0);
            let open = parse_val_f64(&row[1]);
            let high = parse_val_f64(&row[2]);
            let low = parse_val_f64(&row[3]);
            let close = parse_val_f64(&row[4]);
            let volume = parse_val_f64(&row[5]);
            let taker_buy_vol = parse_val_f64(&row[9]);
            if close <= 0.0 || open_time == 0 {
                continue;
            }
            out.push(HistoryBar {
                candle: Candle {
                    open_time,
                    open,
                    high,
                    low,
                    close,
                    volume,
                },
                buy_volume: taker_buy_vol.clamp(0.0, volume),
            });
            last_ts = open_time;
        }
        if last_ts <= cursor || rows.len() < 1000 {
            break;
        }
        cursor = last_ts + ONE_MIN_MS;
        tokio::time::sleep(Duration::from_millis(45)).await;
    }

    dedup_and_sort(&mut out);
    Ok(out)
}

async fn fetch_bybit_linear_1m(
    client: &reqwest::Client,
    raw_symbol: &str,
    days: u64,
) -> Result<Vec<HistoryBar>, String> {
    let end_ms = now_ms().saturating_sub(ONE_MIN_MS);
    let start_ms = end_ms.saturating_sub(days * 86_400_000);
    let mut chunk_end = end_ms;
    let mut out = Vec::with_capacity((days * 1440) as usize);

    while chunk_end > start_ms {
        let chunk_start = chunk_end.saturating_sub(999 * ONE_MIN_MS).max(start_ms);
        let url = format!(
            "https://api.bybit.com/v5/market/kline?category=linear&symbol={raw_symbol}&interval=1&start={chunk_start}&end={chunk_end}&limit=1000"
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Bybit kline request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Bybit kline HTTP {}", resp.status()));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("Bybit kline JSON parse failed: {e}"))?;
        let Some(list) = val["result"]["list"].as_array() else {
            break;
        };
        if list.is_empty() {
            break;
        }

        let mut earliest = chunk_end;
        for row in list {
            let Some(arr) = row.as_array() else {
                continue;
            };
            if arr.len() < 6 {
                continue;
            }
            let open_time = arr[0]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let open = parse_val_f64(&arr[1]);
            let high = parse_val_f64(&arr[2]);
            let low = parse_val_f64(&arr[3]);
            let close = parse_val_f64(&arr[4]);
            let volume = parse_val_f64(&arr[5]);
            if close <= 0.0 || open_time == 0 {
                continue;
            }
            let buy_share = if close >= open { 0.56 } else { 0.44 };
            out.push(HistoryBar {
                candle: Candle {
                    open_time,
                    open,
                    high,
                    low,
                    close,
                    volume,
                },
                buy_volume: volume * buy_share,
            });
            earliest = earliest.min(open_time);
        }

        if earliest >= chunk_end || earliest <= start_ms {
            break;
        }
        chunk_end = earliest.saturating_sub(ONE_MIN_MS);
        tokio::time::sleep(Duration::from_millis(55)).await;
    }

    dedup_and_sort(&mut out);
    Ok(out)
}

fn parse_val_f64(v: &Value) -> f64 {
    v.as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v.as_f64())
        .filter(|x| x.is_finite())
        .unwrap_or(0.0)
}

fn dedup_and_sort(bars: &mut Vec<HistoryBar>) {
    bars.sort_by_key(|b| b.candle.open_time);
    bars.dedup_by_key(|b| b.candle.open_time);
}

pub fn write_bars_csv(path: &Path, bars: &[HistoryBar]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let file = File::create(path).map_err(|e| format!("create csv failed: {e}"))?;
    let mut w = BufWriter::new(file);
    writeln!(w, "open_time,open,high,low,close,volume,buy_volume")
        .map_err(|e| format!("write header failed: {e}"))?;
    for b in bars {
        let c = b.candle;
        writeln!(
            w,
            "{},{},{},{},{},{},{}",
            c.open_time, c.open, c.high, c.low, c.close, c.volume, b.buy_volume
        )
        .map_err(|e| format!("write row failed: {e}"))?;
    }
    w.flush().map_err(|e| format!("flush csv failed: {e}"))?;
    Ok(())
}

pub fn read_bars_csv(path: &Path) -> Result<Vec<HistoryBar>, String> {
    let file = File::open(path).map_err(|e| format!("open csv failed: {e}"))?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("read line failed: {e}"))?;
        if idx == 0 || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 7 {
            continue;
        }
        let Ok(open_time) = cols[0].parse::<u64>() else {
            continue;
        };
        let Ok(open) = cols[1].parse::<f64>() else {
            continue;
        };
        let Ok(high) = cols[2].parse::<f64>() else {
            continue;
        };
        let Ok(low) = cols[3].parse::<f64>() else {
            continue;
        };
        let Ok(close) = cols[4].parse::<f64>() else {
            continue;
        };
        let Ok(volume) = cols[5].parse::<f64>() else {
            continue;
        };
        let Ok(buy_volume) = cols[6].parse::<f64>() else {
            continue;
        };
        if close > 0.0 {
            out.push(HistoryBar {
                candle: Candle {
                    open_time,
                    open,
                    high,
                    low,
                    close,
                    volume,
                },
                buy_volume,
            });
        }
    }
    dedup_and_sort(&mut out);
    Ok(out)
}
