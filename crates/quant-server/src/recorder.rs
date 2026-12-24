//! Lightweight background L2 microstructure & signal JSONL recorder.
//!
//! Periodically (every 15s) captures deduplicated snapshots of the 4 core BinanceSpot pairs
//! (`snap_rx`) and active dynamic instruments (`EngineRegistry`) and appends compact JSONL rows
//! to `data/live_snapshots/YYYY-MM-DD.jsonl` via `spawn_blocking` + `BufWriter` (zero async
//! hot-path blocking, daily UTC rotation, and hard daily byte limit).

use quant_core::{
    sanitize_finite, ExecutionProfile, InstrumentAnalytics, SymbolAnalytics, TradeAction, VenueId,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, RwLock};
use tokio::time::MissedTickBehavior;
use tracing::warn;

use crate::ingest::{now_ms, EngineHub, SnapshotBundle};
use crate::paper::PaperLedger;
use crate::registry::EngineRegistry;

const RECORDER_INTERVAL: Duration = Duration::from_secs(15);
const MAX_DAILY_FILE_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB/day safety cap

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSnapshotRow {
    pub ts_ms: u64,
    pub venue: String,
    pub symbol: String,
    pub price: f64,
    pub best_bid: f64,
    pub best_ask: f64,
    pub spread_bps: f64,
    pub obi_l5: f64,
    pub obi_l20: f64,
    pub microprice_skew_bps: f64,
    pub spoofing: f64,
    pub cvd_1m: f64,
    pub vpin: f64,
    pub hawkes_imbalance: f64,
    pub kyle_lambda: f64,
    pub funding_rate_pct: f64,
    pub funding_z: f64,
    pub open_interest: f64,
    pub oi_change_pct: f64,
    pub garch_sigma_pct: f64,
    pub hurst_rs: f64,
    pub perm_entropy: f64,
    pub vwap_z: f64,
    pub cvar_99: f64,
    pub squeeze: f64,
    pub sweep: f64,
    pub poc_dist: f64,
    pub va_pos: f64,
    pub candidate_side: TradeAction,
    pub p_win: f64,
    pub ev_net_bps: f64,
    pub tp_bps: f64,
    pub sl_bps: f64,
}

fn compute_tp_sl_bps(entry: f64, tp: f64, sl: f64) -> (f64, f64) {
    if !entry.is_finite() || entry <= 0.0 {
        return (0.0, 0.0);
    }
    let tp_bps = if tp.is_finite() && tp > 0.0 {
        ((tp - entry).abs() / entry) * 10_000.0
    } else {
        0.0
    };
    let sl_bps = if sl.is_finite() && sl > 0.0 {
        ((sl - entry).abs() / entry) * 10_000.0
    } else {
        0.0
    };
    (sanitize_finite(tp_bps, 0.0), sanitize_finite(sl_bps, 0.0))
}

impl LiveSnapshotRow {
    pub fn from_binance_symbol(ts_ms: u64, sym: &SymbolAnalytics) -> Self {
        let (tp_bps, sl_bps) = compute_tp_sl_bps(
            sym.decision.entry_price,
            sym.decision.take_profit_price,
            sym.decision.stop_loss_price,
        );
        Self {
            ts_ms,
            venue: VenueId::BinanceSpot.as_str().to_string(),
            symbol: sym.symbol.canonical_symbol().as_str().to_string(),
            price: sanitize_finite(sym.price, 0.0),
            best_bid: sanitize_finite(sym.orderbook.best_bid, 0.0),
            best_ask: sanitize_finite(sym.orderbook.best_ask, 0.0),
            spread_bps: sanitize_finite(sym.orderbook.spread_bps, 0.0),
            obi_l5: sanitize_finite(sym.orderbook.obi_l5, 0.0),
            obi_l20: sanitize_finite(sym.orderbook.obi_l20, 0.0),
            microprice_skew_bps: sanitize_finite(sym.orderbook.microprice_skew_bps, 0.0),
            spoofing: sanitize_finite(sym.orderbook.spoofing_churn_score, 0.0),
            cvd_1m: sanitize_finite(sym.orderflow.cvd_1m, 0.0),
            vpin: sanitize_finite(sym.orderflow.vpin, 0.0),
            hawkes_imbalance: sanitize_finite(sym.orderflow.hawkes_imbalance, 0.0),
            kyle_lambda: sanitize_finite(sym.orderflow.kyle_lambda_bps_per_m, 0.0),
            funding_rate_pct: sanitize_finite(sym.derivatives.funding_rate_pct, 0.0),
            funding_z: sanitize_finite(sym.derivatives.funding_z_score, 0.0),
            open_interest: sanitize_finite(sym.derivatives.open_interest, 0.0),
            oi_change_pct: sanitize_finite(sym.derivatives.oi_change_pct, 0.0),
            garch_sigma_pct: sanitize_finite(sym.regime.garch_sigma_pct, 0.0),
            hurst_rs: sanitize_finite(sym.regime.hurst_rs, 0.5),
            perm_entropy: sanitize_finite(sym.regime.permutation_entropy, 1.0),
            vwap_z: sanitize_finite(sym.regime.vwap_z_score, 0.0),
            cvar_99: sanitize_finite(sym.tail_risk.cvar_99_pct, 0.0),
            squeeze: sanitize_finite(sym.structure.features.squeeze_intensity, 0.0),
            sweep: sanitize_finite(sym.structure.features.sweep_signal_raw, 0.0),
            poc_dist: sanitize_finite(sym.structure.features.dist_to_poc_sigma_signed, 0.0),
            va_pos: sanitize_finite(sym.structure.features.va_position, 0.0),
            candidate_side: sym.decision.candidate_side,
            p_win: sanitize_finite(sym.decision.p_win, 0.5),
            ev_net_bps: sanitize_finite(sym.decision.ev_net_bps, 0.0),
            tp_bps,
            sl_bps,
        }
    }

    pub fn from_dynamic_instrument(ts_ms: u64, inst: &InstrumentAnalytics) -> Self {
        let (tp_bps, sl_bps) = compute_tp_sl_bps(
            inst.decision.entry_price,
            inst.decision.take_profit_price,
            inst.decision.stop_loss_price,
        );
        Self {
            ts_ms,
            venue: inst.meta.key.venue.as_str().to_string(),
            symbol: inst.meta.key.symbol.as_str().to_string(),
            price: sanitize_finite(inst.price, 0.0),
            best_bid: sanitize_finite(inst.orderbook.best_bid, 0.0),
            best_ask: sanitize_finite(inst.orderbook.best_ask, 0.0),
            spread_bps: sanitize_finite(inst.orderbook.spread_bps, 0.0),
            obi_l5: sanitize_finite(inst.orderbook.obi_l5, 0.0),
            obi_l20: sanitize_finite(inst.orderbook.obi_l20, 0.0),
            microprice_skew_bps: sanitize_finite(inst.orderbook.microprice_skew_bps, 0.0),
            spoofing: sanitize_finite(inst.orderbook.spoofing_churn_score, 0.0),
            cvd_1m: sanitize_finite(inst.orderflow.cvd_1m, 0.0),
            vpin: sanitize_finite(inst.orderflow.vpin, 0.0),
            hawkes_imbalance: sanitize_finite(inst.orderflow.hawkes_imbalance, 0.0),
            kyle_lambda: sanitize_finite(inst.orderflow.kyle_lambda_bps_per_m, 0.0),
            funding_rate_pct: sanitize_finite(inst.derivatives.funding_rate_pct, 0.0),
            funding_z: sanitize_finite(inst.derivatives.funding_z_score, 0.0),
            open_interest: sanitize_finite(inst.derivatives.open_interest, 0.0),
            oi_change_pct: sanitize_finite(inst.derivatives.oi_change_pct, 0.0),
            garch_sigma_pct: sanitize_finite(inst.regime.garch_sigma_pct, 0.0),
            hurst_rs: sanitize_finite(inst.regime.hurst_rs, 0.5),
            perm_entropy: sanitize_finite(inst.regime.permutation_entropy, 1.0),
            vwap_z: sanitize_finite(inst.regime.vwap_z_score, 0.0),
            cvar_99: sanitize_finite(inst.tail_risk.cvar_99_pct, 0.0),
            squeeze: sanitize_finite(inst.structure.features.squeeze_intensity, 0.0),
            sweep: sanitize_finite(inst.structure.features.sweep_signal_raw, 0.0),
            poc_dist: sanitize_finite(inst.structure.features.dist_to_poc_sigma_signed, 0.0),
            va_pos: sanitize_finite(inst.structure.features.va_position, 0.0),
            candidate_side: inst.decision.candidate_side,
            p_win: sanitize_finite(inst.decision.p_win, 0.5),
            ev_net_bps: sanitize_finite(inst.decision.ev_net_bps, 0.0),
            tp_bps,
            sl_bps,
        }
    }
}

/// Converts Unix epoch milliseconds to UTC `YYYY-MM-DD` (Howard Hinnant civil-from-days algorithm).
pub fn utc_date_string(ts_ms: u64) -> String {
    let days_since_epoch = (ts_ms / 86_400_000) as i64;
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

pub fn daily_jsonl_path(base_dir: &Path, ts_ms: u64) -> PathBuf {
    base_dir.join(format!("{}.jsonl", utc_date_string(ts_ms)))
}

pub fn append_jsonl_batch(
    base_dir: &Path,
    ts_ms: u64,
    rows: &[LiveSnapshotRow],
    max_file_bytes: u64,
) -> Result<usize, String> {
    if rows.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(base_dir).map_err(|e| format!("create_dir_all failed: {e}"))?;
    let path = daily_jsonl_path(base_dir, ts_ms);

    let current_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if current_len >= max_file_bytes {
        return Ok(0);
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open jsonl failed: {e}"))?;
    let mut writer = BufWriter::new(file);
    let mut written = 0usize;
    let mut bytes_written = 0u64;

    for row in rows {
        let line =
            serde_json::to_string(row).map_err(|e| format!("serialize snapshot failed: {e}"))?;
        let next_len = current_len + bytes_written + (line.len() as u64) + 1;
        if next_len > max_file_bytes {
            break;
        }
        writeln!(writer, "{line}").map_err(|e| format!("write jsonl line failed: {e}"))?;
        bytes_written += (line.len() as u64) + 1;
        written += 1;
    }

    writer
        .flush()
        .map_err(|e| format!("flush jsonl failed: {e}"))?;
    Ok(written)
}

pub fn spawn_live_recorder(
    hub: Arc<RwLock<EngineHub>>,
    paper: Arc<RwLock<PaperLedger>>,
    registry: Arc<EngineRegistry>,
    snap_rx: watch::Receiver<SnapshotBundle>,
) {
    let base_dir = PathBuf::from("data/live_snapshots");
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(RECORDER_INTERVAL);
        iv.set_missed_tick_behavior(MissedTickBehavior::Skip);
        iv.tick().await; // skip immediate boot tick before feeds warm up

        let mut last_recorded_tick: HashMap<(String, String), u64> = HashMap::new();

        loop {
            iv.tick().await;
            let now = now_ms();
            let mut batch: Vec<LiveSnapshotRow> = Vec::new();

            // 1. Core 4 BinanceSpot pairs from live_payload (dedup by last_live_tick_ms)
            let live_payload = snap_rx.borrow().live_payload.clone();
            if live_payload.last_live_tick_ms > 0 {
                for sym in &live_payload.symbols {
                    if sym.price <= 0.0 {
                        continue;
                    }
                    let key = (
                        VenueId::BinanceSpot.as_str().to_string(),
                        sym.symbol.canonical_symbol().as_str().to_string(),
                    );
                    if last_recorded_tick.get(&key).copied() == Some(live_payload.last_live_tick_ms)
                    {
                        continue;
                    }
                    last_recorded_tick.insert(key, live_payload.last_live_tick_ms);
                    batch.push(LiveSnapshotRow::from_binance_symbol(now, sym));
                }
            }

            // 2. Active dynamic instruments (BybitLinear, OkxSwap) — strictly non-blocking try_write
            let profile = hub
                .try_read()
                .map(|h| h.live_engines[0].decision_config.profile)
                .unwrap_or(ExecutionProfile::BybitPerp);
            let equity = paper
                .try_read()
                .map(|p| p.snapshot().equity_usd)
                .unwrap_or(10_000.0);

            let dyn_arcs: Vec<_> = registry
                .engines
                .iter()
                .map(|e| Arc::clone(e.value()))
                .collect();

            for rt_arc in dyn_arcs {
                if let Ok(mut rt) = rt_arc.try_write() {
                    let tick_ms = rt.engine.last_tick_ms;
                    if tick_ms == 0 || rt.engine.last_price <= 0.0 {
                        continue;
                    }
                    let key = (
                        rt.engine.meta.key.venue.as_str().to_string(),
                        rt.engine.meta.key.symbol.as_str().to_string(),
                    );
                    if last_recorded_tick.get(&key).copied() == Some(tick_ms) {
                        continue;
                    }
                    let snap = rt.engine.snapshot(now, profile, equity);
                    last_recorded_tick.insert(key, tick_ms);
                    batch.push(LiveSnapshotRow::from_dynamic_instrument(now, &snap));
                }
            }

            if batch.is_empty() {
                continue;
            }

            let dir = base_dir.clone();
            let res = tokio::task::spawn_blocking(move || {
                append_jsonl_batch(&dir, now, &batch, MAX_DAILY_FILE_BYTES)
            })
            .await;

            if let Ok(Err(err)) = res {
                warn!("Live microstructure recorder write error: {err}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use quant_core::{InstrumentEngine, InstrumentKey, InstrumentMeta, Symbol, SymbolCapabilities};

    #[test]
    fn test_utc_date_string_and_jsonl_write_and_limit() {
        assert_eq!(utc_date_string(0), "1970-01-01");
        assert_eq!(utc_date_string(1_700_000_000_000), "2023-11-14");

        let meta = InstrumentMeta {
            key: InstrumentKey::new(VenueId::BybitLinear, Symbol::new("SUI-USDT").unwrap()),
            raw_exchange_symbol: "SUIUSDT".to_string(),
            price_scale_factor: 1.0,
            tick_size: 0.0001,
            capabilities: SymbolCapabilities::default(),
        };
        let mut engine = InstrumentEngine::new(meta);
        engine.last_price = 3.25;
        engine.last_tick_ms = 1_700_000_000_000;
        let analytics = engine.snapshot(1_700_000_000_000, ExecutionProfile::BybitPerp, 10_000.0);

        let row = LiveSnapshotRow::from_dynamic_instrument(1_700_000_000_000, &analytics);
        assert_eq!(row.venue, "BybitLinear");
        assert_eq!(row.symbol, "SUI-USDT");
        assert!((row.price - 3.25).abs() < 1e-9);

        let tmp_dir = std::env::temp_dir().join(format!("qp-recorder-test-{}", uuid::Uuid::new_v4()));
        let written = append_jsonl_batch(&tmp_dir, 1_700_000_000_000, &[row.clone()], 1024 * 1024)
            .expect("append jsonl");
        assert_eq!(written, 1);

        let file_path = daily_jsonl_path(&tmp_dir, 1_700_000_000_000);
        let content = fs::read_to_string(&file_path).expect("read jsonl");
        let parsed: serde_json::Value =
            serde_json::from_str(content.trim()).expect("valid jsonl line");

        // Verify required schema keys exist
        for key in [
            "ts_ms",
            "venue",
            "symbol",
            "price",
            "best_bid",
            "best_ask",
            "spread_bps",
            "obi_l5",
            "obi_l20",
            "microprice_skew_bps",
            "spoofing",
            "cvd_1m",
            "vpin",
            "hawkes_imbalance",
            "kyle_lambda",
            "funding_rate_pct",
            "funding_z",
            "open_interest",
            "oi_change_pct",
            "garch_sigma_pct",
            "hurst_rs",
            "perm_entropy",
            "vwap_z",
            "cvar_99",
            "squeeze",
            "sweep",
            "poc_dist",
            "va_pos",
            "candidate_side",
            "p_win",
            "ev_net_bps",
            "tp_bps",
            "sl_bps",
        ] {
            assert!(parsed.get(key).is_some(), "Missing JSONL key: {key}");
        }

        // Daily byte limit enforced
        let written_capped =
            append_jsonl_batch(&tmp_dir, 1_700_000_000_000, &[row], 10).expect("capped append");
        assert_eq!(written_capped, 0);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
