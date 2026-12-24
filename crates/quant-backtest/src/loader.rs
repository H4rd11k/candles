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

// ============================================================================
// Additive 90d Funding Rate + Open Interest Loader (Bybit v5 Linear REST)
// ============================================================================

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DerivHistoryPoint {
    pub timestamp_ms: u64,
    pub funding_rate: f64,
    pub open_interest: f64,
}

#[allow(dead_code)]
pub fn deriv_cache_path(data_dir: &Path, venue: VenueId, raw_symbol: &str, days: u64) -> PathBuf {
    data_dir
        .join("history")
        .join(format!("{}_{}_{}d_deriv.csv", venue.as_str(), raw_symbol, days))
}

#[allow(dead_code)]
fn map_to_bybit_linear_symbol(venue: VenueId, raw_symbol: &str) -> String {
    let cleaned = raw_symbol.trim().to_ascii_uppercase();
    match venue {
        VenueId::BybitLinear => cleaned.replace('-', ""),
        VenueId::OkxSwap => cleaned
            .strip_suffix("-SWAP")
            .unwrap_or(&cleaned)
            .replace('-', ""),
        VenueId::BinanceSpot | VenueId::BinancePerp | VenueId::BybitSpot | VenueId::TonDex => {
            cleaned.replace('-', "")
        }
    }
}

/// Strictly causal lookup: returns the latest `(funding_rate, open_interest)` with
/// `point.timestamp_ms <= ts_ms`, or `None` if no observation exists at or before `ts_ms`.
/// Requires `series` to be sorted ascending by `timestamp_ms`. ZERO lookahead.
#[allow(dead_code)]
pub fn align_deriv_at(series: &[DerivHistoryPoint], ts_ms: u64) -> Option<(f64, f64)> {
    let idx = series.partition_point(|p| p.timestamp_ms <= ts_ms);
    if idx == 0 {
        None
    } else {
        let p = series[idx - 1];
        Some((p.funding_rate, p.open_interest))
    }
}

/// Loads cached Funding + Open Interest history CSV if present; otherwise downloads `days`
/// of 5m Open Interest and Funding Rate history from Bybit v5 Linear and caches to disk.
#[allow(dead_code)]
pub async fn load_or_fetch_deriv_history(
    client: &reqwest::Client,
    data_dir: &Path,
    venue: VenueId,
    raw_symbol: &str,
    days: u64,
) -> Result<Vec<DerivHistoryPoint>, String> {
    let path = deriv_cache_path(data_dir, venue, raw_symbol, days);
    let expected_min = (days * 12).max(1);

    if path.exists() {
        if let Ok(cached) = read_deriv_csv(&path) {
            if cached.len() as u64 >= expected_min {
                eprintln!(
                    "[loader] Loaded {} cached deriv points for {}:{} from {}",
                    cached.len(),
                    venue.as_str(),
                    raw_symbol,
                    path.display()
                );
                return Ok(cached);
            }
        }
    }

    let bybit_sym = map_to_bybit_linear_symbol(venue, raw_symbol);
    let end_ms = now_ms();
    let start_ms = end_ms.saturating_sub(days.saturating_mul(86_400_000));

    eprintln!(
        "[loader] Downloading {} days of Funding+OI history for {}:{} (via Bybit Linear {})...",
        days,
        venue.as_str(),
        raw_symbol,
        bybit_sym
    );

    let funding = fetch_bybit_funding_history(client, &bybit_sym, start_ms, end_ms).await?;
    let oi = fetch_bybit_oi_history(client, &bybit_sym, start_ms, end_ms, days).await?;
    let merged = merge_deriv_series(&funding, &oi);

    if merged.is_empty() {
        return Err(format!(
            "No derivatives history downloaded for {}:{} (Bybit {})",
            venue.as_str(),
            raw_symbol,
            bybit_sym
        ));
    }

    write_deriv_csv(&path, &merged)?;
    eprintln!(
        "[loader] Saved {} deriv points ({} funding, {} OI) to {}",
        merged.len(),
        funding.len(),
        oi.len(),
        path.display()
    );
    Ok(merged)
}

#[allow(dead_code)]
fn parse_bybit_funding_list(val: &Value) -> Vec<(u64, f64)> {
    let Some(list) = val["result"]["list"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let ts = item["fundingRateTimestamp"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| item["fundingRateTimestamp"].as_u64())?;
            let rate = item["fundingRate"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| item["fundingRate"].as_f64())
                .filter(|x| x.is_finite())?;
            if ts > 0 {
                Some((ts, rate))
            } else {
                None
            }
        })
        .collect()
}

#[allow(dead_code)]
fn parse_bybit_oi_list(val: &Value) -> Vec<(u64, f64)> {
    let Some(list) = val["result"]["list"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let ts = item["timestamp"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| item["timestamp"].as_u64())?;
            let oi = item["openInterest"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| item["openInterest"].as_f64())
                .filter(|x| x.is_finite() && *x >= 0.0)?;
            if ts > 0 {
                Some((ts, oi))
            } else {
                None
            }
        })
        .collect()
}

#[allow(dead_code)]
async fn fetch_bybit_funding_history(
    client: &reqwest::Client,
    bybit_symbol: &str,
    start_ms: u64,
    end_ms: u64,
) -> Result<Vec<(u64, f64)>, String> {
    let mut out = Vec::new();
    let mut chunk_end = end_ms;

    for _page in 0..32 {
        if chunk_end <= start_ms {
            break;
        }
        let url = format!(
            "https://api.bybit.com/v5/market/funding/history?category=linear&symbol={bybit_symbol}&startTime={start_ms}&endTime={chunk_end}&limit=200"
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Bybit funding history request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Bybit funding history HTTP {}", resp.status()));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("Bybit funding history JSON parse failed: {e}"))?;
        let batch = parse_bybit_funding_list(&val);
        if batch.is_empty() {
            break;
        }
        let earliest = batch.iter().map(|(ts, _)| *ts).min().unwrap_or(chunk_end);
        let batch_len = batch.len();
        out.extend(batch);
        if batch_len < 200 || earliest >= chunk_end || earliest <= start_ms {
            break;
        }
        chunk_end = earliest.saturating_sub(1);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    out.sort_by_key(|(ts, _)| *ts);
    out.dedup_by_key(|(ts, _)| *ts);
    Ok(out)
}

#[allow(dead_code)]
async fn fetch_bybit_oi_history(
    client: &reqwest::Client,
    bybit_symbol: &str,
    start_ms: u64,
    end_ms: u64,
    days: u64,
) -> Result<Vec<(u64, f64)>, String> {
    let mut out = Vec::with_capacity((days as usize).saturating_mul(288));
    let mut cursor = String::new();
    let max_pages = ((days * 288) / 180).max(10) + 25;

    for _page in 0..max_pages {
        let url = if cursor.is_empty() {
            format!(
                "https://api.bybit.com/v5/market/open-interest?category=linear&symbol={bybit_symbol}&intervalTime=5min&startTime={start_ms}&endTime={end_ms}&limit=200"
            )
        } else {
            format!(
                "https://api.bybit.com/v5/market/open-interest?category=linear&symbol={bybit_symbol}&intervalTime=5min&startTime={start_ms}&endTime={end_ms}&limit=200&cursor={cursor}"
            )
        };
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Bybit OI history request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Bybit OI history HTTP {}", resp.status()));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("Bybit OI history JSON parse failed: {e}"))?;
        let batch = parse_bybit_oi_list(&val);
        if batch.is_empty() {
            break;
        }
        let earliest = batch.iter().map(|(ts, _)| *ts).min().unwrap_or(end_ms);
        out.extend(batch);

        let next = val["result"]["nextPageCursor"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if next.is_empty() || next == cursor || earliest <= start_ms {
            break;
        }
        cursor = next;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    out.sort_by_key(|(ts, _)| *ts);
    out.dedup_by_key(|(ts, _)| *ts);
    Ok(out)
}

/// Strictly causal merge of ascending `(ts, funding_rate)` and `(ts, open_interest)` series.
/// At every observed timestamp `t`, carries forward only the latest known value with `ts <= t`.
#[allow(dead_code)]
pub fn merge_deriv_series(funding: &[(u64, f64)], oi: &[(u64, f64)]) -> Vec<DerivHistoryPoint> {
    let mut out = Vec::with_capacity(funding.len() + oi.len());
    let (mut fi, mut oi_i) = (0usize, 0usize);
    let mut cur_funding = 0.0_f64;
    let mut cur_oi = 0.0_f64;

    while fi < funding.len() || oi_i < oi.len() {
        let next_ts = match (funding.get(fi), oi.get(oi_i)) {
            (Some(&(ft, _)), Some(&(ot, _))) => ft.min(ot),
            (Some(&(ft, _)), None) => ft,
            (None, Some(&(ot, _))) => ot,
            (None, None) => break,
        };
        while fi < funding.len() && funding[fi].0 == next_ts {
            cur_funding = funding[fi].1;
            fi += 1;
        }
        while oi_i < oi.len() && oi[oi_i].0 == next_ts {
            cur_oi = oi[oi_i].1;
            oi_i += 1;
        }
        out.push(DerivHistoryPoint {
            timestamp_ms: next_ts,
            funding_rate: cur_funding,
            open_interest: cur_oi,
        });
    }
    out
}

#[allow(dead_code)]
pub fn write_deriv_csv(path: &Path, points: &[DerivHistoryPoint]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let file = File::create(path).map_err(|e| format!("create deriv csv failed: {e}"))?;
    let mut w = BufWriter::new(file);
    writeln!(w, "timestamp_ms,funding_rate,open_interest")
        .map_err(|e| format!("write deriv header failed: {e}"))?;
    for p in points {
        writeln!(w, "{},{},{}", p.timestamp_ms, p.funding_rate, p.open_interest)
            .map_err(|e| format!("write deriv row failed: {e}"))?;
    }
    w.flush().map_err(|e| format!("flush deriv csv failed: {e}"))?;
    Ok(())
}

#[allow(dead_code)]
pub fn read_deriv_csv(path: &Path) -> Result<Vec<DerivHistoryPoint>, String> {
    let file = File::open(path).map_err(|e| format!("open deriv csv failed: {e}"))?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("read deriv line failed: {e}"))?;
        if idx == 0 || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 {
            continue;
        }
        let Ok(timestamp_ms) = cols[0].parse::<u64>() else {
            continue;
        };
        let Ok(funding_rate) = cols[1].parse::<f64>() else {
            continue;
        };
        let Ok(open_interest) = cols[2].parse::<f64>() else {
            continue;
        };
        if timestamp_ms > 0 && funding_rate.is_finite() && open_interest.is_finite() {
            out.push(DerivHistoryPoint {
                timestamp_ms,
                funding_rate,
                open_interest,
            });
        }
    }
    out.sort_by_key(|p| p.timestamp_ms);
    out.dedup_by_key(|p| p.timestamp_ms);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_align_deriv_at_is_strictly_causal() {
        let series = vec![
            DerivHistoryPoint {
                timestamp_ms: 1_000,
                funding_rate: 0.0001,
                open_interest: 100.0,
            },
            DerivHistoryPoint {
                timestamp_ms: 2_000,
                funding_rate: 0.0002,
                open_interest: 150.0,
            },
            DerivHistoryPoint {
                timestamp_ms: 5_000,
                funding_rate: -0.0003,
                open_interest: 200.0,
            },
        ];

        // Before first observation -> None (no lookahead!)
        assert_eq!(align_deriv_at(&series, 999), None);
        // Exact boundary -> returns that observation
        assert_eq!(align_deriv_at(&series, 1_000), Some((0.0001, 100.0)));
        // Strictly between 1000 and 2000 -> must NOT see 2000
        assert_eq!(align_deriv_at(&series, 1_999), Some((0.0001, 100.0)));
        assert_eq!(align_deriv_at(&series, 2_000), Some((0.0002, 150.0)));
        assert_eq!(align_deriv_at(&series, 4_999), Some((0.0002, 150.0)));
        // After last observation -> carries forward last known
        assert_eq!(align_deriv_at(&series, 9_999), Some((-0.0003, 200.0)));
    }

    #[test]
    fn test_bybit_deriv_parsing_merge_and_csv_roundtrip() {
        let funding_json = json!({
            "retCode": 0,
            "result": {
                "list": [
                    { "symbol": "BTCUSDT", "fundingRate": "0.00015", "fundingRateTimestamp": "2000" },
                    { "symbol": "BTCUSDT", "fundingRate": "0.00010", "fundingRateTimestamp": "1000" }
                ]
            }
        });
        let oi_json = json!({
            "retCode": 0,
            "result": {
                "list": [
                    { "openInterest": "520.5", "timestamp": "2500" },
                    { "openInterest": "500.0", "timestamp": "1500" }
                ],
                "nextPageCursor": ""
            }
        });

        let mut f = parse_bybit_funding_list(&funding_json);
        f.sort_by_key(|(ts, _)| *ts);
        let mut o = parse_bybit_oi_list(&oi_json);
        o.sort_by_key(|(ts, _)| *ts);

        let merged = merge_deriv_series(&f, &o);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].timestamp_ms, 1000);
        assert!((merged[0].funding_rate - 0.00010).abs() < 1e-12);
        assert!((merged[0].open_interest - 0.0).abs() < 1e-12);
        assert_eq!(merged[1].timestamp_ms, 1500);
        assert!((merged[1].funding_rate - 0.00010).abs() < 1e-12);
        assert!((merged[1].open_interest - 500.0).abs() < 1e-9);
        assert_eq!(merged[2].timestamp_ms, 2000);
        assert!((merged[2].funding_rate - 0.00015).abs() < 1e-12);
        assert!((merged[2].open_interest - 500.0).abs() < 1e-9);
        assert_eq!(merged[3].timestamp_ms, 2500);
        assert!((merged[3].funding_rate - 0.00015).abs() < 1e-12);
        assert!((merged[3].open_interest - 520.5).abs() < 1e-9);

        let tmp_dir = std::env::temp_dir().join(format!("qp-deriv-test-{}", now_ms()));
        let path = deriv_cache_path(&tmp_dir, VenueId::BinanceSpot, "BTCUSDT", 90);
        write_deriv_csv(&path, &merged).expect("write deriv csv");
        let loaded = read_deriv_csv(&path).expect("read deriv csv");
        assert_eq!(loaded.len(), merged.len());
        assert_eq!(loaded[3].timestamp_ms, 2500);
        assert!((loaded[3].open_interest - 520.5).abs() < 1e-9);
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
