//! QuantPulse Institutional — Autonomous Walk-Forward Backtester & Triple-Barrier ML CLI (`MODULE A`).
//!
//! Example:
//! `cargo run --release -p quant-backtest -- --days 21 --horizon 15 --step 3 --symbols BTCUSDT,ETHUSDT,SOLUSDT,SUIUSDT`

mod causal;
mod gbdt;
mod loader;
mod walkforward;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use quant_core::{feature_schema_fingerprint, VenueId};

use crate::causal::{export_dataset_csv, extract_causal_dataset};
use crate::gbdt::GbdtTrainConfig;
use crate::loader::{load_or_fetch_bars, load_or_fetch_deriv_history};
use crate::walkforward::{
    format_markdown_report, run_purged_walk_forward, WalkForwardConfig, WalkForwardReport,
};

struct CliArgs {
    days: u64,
    horizon_mins: usize,
    step_bars: usize,
    folds: usize,
    symbols: Vec<(VenueId, String)>,
    export_csv: bool,
    cost_bps: f64,
    wf_cfg: WalkForwardConfig,
}

fn parse_args() -> CliArgs {
    let mut days = 21u64;
    let mut horizon_mins = 15usize;
    let mut step_bars = 3usize;
    let mut folds = 4usize;
    let mut export_csv = false;
    let mut cost_bps = 11.0_f64;
    let mut symbols_raw = "BTCUSDT,ETHUSDT,SOLUSDT,BYBIT:SUIUSDT".to_string();
    let mut wf_cfg = WalkForwardConfig::default();

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--days" if i + 1 < args.len() => {
                days = args[i + 1].parse().unwrap_or(days);
                i += 2;
            }
            "--horizon" if i + 1 < args.len() => {
                horizon_mins = args[i + 1].parse().unwrap_or(horizon_mins);
                i += 2;
            }
            "--step" if i + 1 < args.len() => {
                step_bars = args[i + 1].parse().unwrap_or(step_bars);
                i += 2;
            }
            "--folds" if i + 1 < args.len() => {
                folds = args[i + 1].parse().unwrap_or(folds);
                i += 2;
            }
            "--symbols" if i + 1 < args.len() => {
                symbols_raw = args[i + 1].clone();
                i += 2;
            }
            "--max-depth" if i + 1 < args.len() => {
                wf_cfg.gbdt.max_depth = args[i + 1].parse().unwrap_or(wf_cfg.gbdt.max_depth);
                i += 2;
            }
            "--reg-lambda" if i + 1 < args.len() => {
                wf_cfg.gbdt.reg_lambda = args[i + 1].parse().unwrap_or(wf_cfg.gbdt.reg_lambda);
                i += 2;
            }
            "--min-gain" if i + 1 < args.len() => {
                wf_cfg.gbdt.min_split_gain =
                    args[i + 1].parse().unwrap_or(wf_cfg.gbdt.min_split_gain);
                i += 2;
            }
            "--min-child" if i + 1 < args.len() => {
                wf_cfg.gbdt.min_child_samples =
                    args[i + 1].parse().unwrap_or(wf_cfg.gbdt.min_child_samples);
                i += 2;
            }
            "--max-entropy" if i + 1 < args.len() => {
                wf_cfg.max_perm_entropy =
                    args[i + 1].parse().unwrap_or(wf_cfg.max_perm_entropy);
                i += 2;
            }
            "--min-ev" if i + 1 < args.len() => {
                wf_cfg.min_ev_bps = args[i + 1].parse().unwrap_or(wf_cfg.min_ev_bps);
                i += 2;
            }
            "--no-fs" => {
                wf_cfg.gbdt.enable_feature_selection = false;
                i += 1;
            }
            "--cost-bps" if i + 1 < args.len() => {
                cost_bps = args[i + 1].parse().unwrap_or(cost_bps);
                i += 2;
            }
            "--export-csv" => {
                export_csv = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let symbols = symbols_raw
        .split(',')
        .filter_map(|tok| {
            let t = tok.trim();
            if t.is_empty() {
                return None;
            }
            if let Some(sym) = t.strip_prefix("BYBIT:") {
                Some((VenueId::BybitLinear, sym.to_ascii_uppercase()))
            } else if let Some(sym) = t.strip_prefix("BINANCE:") {
                Some((VenueId::BinanceSpot, sym.to_ascii_uppercase()))
            } else {
                Some((VenueId::BinanceSpot, t.to_ascii_uppercase()))
            }
        })
        .collect();

    let _ = GbdtTrainConfig::default();

    CliArgs {
        days,
        horizon_mins,
        step_bars,
        folds,
        symbols,
        export_csv,
        cost_bps,
        wf_cfg,
    }
}

#[tokio::main]
async fn main() {
    let cli = parse_args();
    let data_dir = PathBuf::from("data");
    let models_dir = PathBuf::from("models");
    let _ = fs::create_dir_all(&data_dir);
    let _ = fs::create_dir_all(&models_dir);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("QuantPulse-Backtest/1.0")
        .build()
        .expect("reqwest client");

    println!(
        "# QuantPulse Institutional — Module A Backtest & ML Report\n\
         - Schema fingerprint: `0x{:016x}` (26 stationary features)\n\
         - History window: **{} days** | Horizon: **{}m** | Sampling step: **{}m** | Folds: **{}**\n",
        feature_schema_fingerprint(),
        cli.days,
        cli.horizon_mins,
        cli.step_bars,
        cli.folds
    );

    let mut all_reports: Vec<WalkForwardReport> = Vec::new();
    let mut best_artifact = None;
    let mut best_sharpe = f64::NEG_INFINITY;

    for (venue, sym) in &cli.symbols {
        let bars = match load_or_fetch_bars(&client, &data_dir, *venue, sym, cli.days).await {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[error] Skipping {}:{}: {}", venue.as_str(), sym, e);
                continue;
            }
        };

        let deriv_history = match load_or_fetch_deriv_history(&client, &data_dir, *venue, sym, cli.days).await {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "[warn] Deriv history unavailable for {}:{} ({e}); continuing with neutral derivatives",
                    venue.as_str(),
                    sym
                );
                Vec::new()
            }
        };

        eprintln!(
            "[causal] Extracting strictly causal 26-feature Triple-Barrier dataset for {}:{} ({} bars, {} deriv pts, label_cost={:.1} bps)...",
            venue.as_str(),
            sym,
            bars.len(),
            deriv_history.len(),
            cli.cost_bps
        );
        let samples = extract_causal_dataset(
            sym,
            &bars,
            &deriv_history,
            cli.horizon_mins,
            cli.step_bars,
            cli.cost_bps,
        );
        if samples.len() < 400 {
            eprintln!("[warn] Too few causal samples for {} ({})", sym, samples.len());
            continue;
        }

        if cli.export_csv {
            let csv_path = data_dir
                .join("datasets")
                .join(format!("{}_{}_{}m.csv", venue.as_str(), sym, cli.horizon_mins));
            if let Err(e) = export_dataset_csv(&csv_path, &samples) {
                eprintln!("[warn] Failed exporting CSV: {e}");
            } else {
                eprintln!("[causal] Exported dataset CSV to {}", csv_path.display());
            }
        }

        let (report, artifact) = run_purged_walk_forward(
            &format!("{}:{}", venue.as_str(), sym),
            &samples,
            cli.horizon_mins,
            cli.step_bars,
            cli.folds,
            &cli.wf_cfg,
        );
        println!("{}", format_markdown_report(&report));

        if report.oos_ml_gbdt_perp.sharpe > best_sharpe {
            best_sharpe = report.oos_ml_gbdt_perp.sharpe;
            best_artifact = Some(artifact);
        }
        all_reports.push(report);
    }

    // Save structured JSON report
    if let Ok(json) = serde_json::to_string_pretty(&all_reports) {
        let report_path = data_dir.join("backtest_report.json");
        let _ = fs::write(&report_path, json);
        eprintln!("[done] Saved JSON report to {}", report_path.display());
    }

    // Save best trained GBDT artifact (validated by schema fingerprint)
    if let Some(art) = best_artifact {
        if let Ok(json) = serde_json::to_string_pretty(&art) {
            let model_path = models_dir.join("quantpulse_gbdt_v2.json");
            let _ = fs::write(&model_path, json);
            eprintln!(
                "[done] Saved GBDT artifact ({} trees, val Brier {:.4}) to {}",
                art.trees.len(),
                art.validation_brier,
                model_path.display()
            );
        }
    }
}
