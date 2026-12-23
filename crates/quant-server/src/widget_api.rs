use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use quant_core::{FeedMode, MarketStatePayload, SymbolAnalytics, SymbolId};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, UdpSocket};

use crate::ingest::{now_ms, AppState};
use crate::security::sanitize_host;

#[derive(Deserialize, Default)]
pub struct WidgetQuery {
    #[serde(rename = "includeSim", default)]
    pub include_sim: Option<String>,
}

fn wants_sim(q: &WidgetQuery) -> bool {
    matches!(
        q.include_sim.as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactWidgetPayload {
    pub symbol: String,
    pub short_name: String,
    pub price: f64,
    pub price_formatted: String,
    pub change_24h_pct: f64,
    pub regime: String,
    pub directional_pressure: f64,
    pub pressure_label: String,
    pub stress_index: f64,
    pub vpin: f64,
    pub vpin_pct: String,
    pub hurst: f64,
    pub hmm_probs: [f64; 3],
    pub garch_sigma_pct: f64,
    pub cvar_99_pct: f64,
    pub basis_bps: f64,
    pub vwap: f64,
    pub mode: FeedMode,
    pub feed_status: String,
    pub live_age_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSummaryPayload {
    pub mode: FeedMode,
    pub feed_status: String,
    pub live_age_ms: u64,
    pub updated_at_ms: u64,
    pub symbols: Vec<CompactWidgetPayload>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInfoPayload {
    pub lan_ips: Vec<String>,
    pub port: u16,
    pub localhost_url: String,
    pub lan_url: Option<String>,
    pub adb_reverse_cmd: String,
    pub rp_id: String,
}

fn detect_lan_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                let ip = local.ip().to_string();
                if ip != "127.0.0.1" && !ip.starts_with("0.") {
                    ips.push(ip);
                }
            }
        }
    }
    ips
}

pub async fn get_network_info(State(state): State<AppState>) -> Response {
    let lan_ips = detect_lan_ips();
    let port = state.server_port;
    let lan_url = lan_ips.first().map(|ip| format!("http://{ip}:{port}"));
    Json(NetworkInfoPayload {
        lan_ips,
        port,
        localhost_url: format!("http://localhost:{port}"),
        lan_url,
        adb_reverse_cmd: format!("adb reverse tcp:{port} tcp:{port}"),
        rp_id: state.auth.rp_id().to_string(),
    })
    .into_response()
}

fn build_compact_widget(
    s: &SymbolAnalytics,
    payload: &MarketStatePayload,
    live_age_ms: u64,
) -> CompactWidgetPayload {
    let pressure_label = if s.directional_pressure > 15.0 {
        format!("+{:.0} Бычий", s.directional_pressure)
    } else if s.directional_pressure < -15.0 {
        format!("{:.0} Медвежий", s.directional_pressure)
    } else {
        format!("{:+.0} Баланс", s.directional_pressure)
    };

    CompactWidgetPayload {
        symbol: s.symbol.as_str().to_string(),
        short_name: s.symbol.short_name().to_string(),
        price: s.price,
        price_formatted: format!("${:.2}", s.price),
        change_24h_pct: s.change_24h_pct,
        regime: s.regime_label.clone(),
        directional_pressure: s.directional_pressure,
        pressure_label,
        stress_index: s.stress_index,
        vpin: s.orderflow.vpin,
        vpin_pct: format!("{:.0}%", s.orderflow.vpin * 100.0),
        hurst: s.regime.hurst_rs,
        hmm_probs: s.regime.hmm_probs,
        garch_sigma_pct: s.regime.garch_sigma_pct,
        cvar_99_pct: s.tail_risk.cvar_99_pct,
        basis_bps: s.derivatives.basis_bps,
        vwap: s.regime.vwap,
        mode: payload.mode,
        feed_status: payload.feed_status.clone(),
        live_age_ms,
        updated_at_ms: payload.updated_at_ms,
    }
}

pub async fn get_widget_json(
    State(state): State<AppState>,
    Path(symbol_raw): Path<String>,
    Query(query): Query<WidgetQuery>,
) -> Response {
    let Some(sym) = SymbolId::from_str_strict(&symbol_raw) else {
        return (StatusCode::BAD_REQUEST, "Unsupported symbol").into_response();
    };
    // Zero-clone Arc read directly from watch::Receiver; live engines by default unless ?includeSim=1
    let payload = {
        let bundle = state.snap_rx.borrow();
        if wants_sim(&query) {
            bundle.payload.clone()
        } else {
            bundle.live_payload.clone()
        }
    };
    let Some(s) = payload.symbols.iter().find(|x| x.symbol == sym) else {
        return (StatusCode::NOT_FOUND, "Symbol not ready").into_response();
    };
    let live_age_ms = if payload.last_live_tick_ms > 0 {
        now_ms().saturating_sub(payload.last_live_tick_ms)
    } else {
        0
    };

    let out = build_compact_widget(s, &payload, live_age_ms);
    ([(header::CACHE_CONTROL, "public, max-age=2")], Json(out)).into_response()
}

pub async fn get_widget_summary(
    State(state): State<AppState>,
    Query(query): Query<WidgetQuery>,
) -> Response {
    let payload = {
        let bundle = state.snap_rx.borrow();
        if wants_sim(&query) {
            bundle.payload.clone()
        } else {
            bundle.live_payload.clone()
        }
    };
    let live_age_ms = if payload.last_live_tick_ms > 0 {
        now_ms().saturating_sub(payload.last_live_tick_ms)
    } else {
        0
    };
    let symbols = payload
        .symbols
        .iter()
        .map(|s| build_compact_widget(s, &payload, live_age_ms))
        .collect();

    let summary = WidgetSummaryPayload {
        mode: payload.mode,
        feed_status: payload.feed_status.clone(),
        live_age_ms,
        updated_at_ms: payload.updated_at_ms,
        symbols,
    };
    ([(header::CACHE_CONTROL, "public, max-age=2")], Json(summary)).into_response()
}

pub(crate) fn is_local_or_rfc1918(host: &str) -> bool {
    let hostname = if host.starts_with('[') {
        host.split(']')
            .next()
            .map(|s| s.trim_start_matches('['))
            .unwrap_or(host)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    if hostname.eq_ignore_ascii_case("localhost") || hostname == "::1" {
        return true;
    }
    if let Ok(ip) = hostname.parse::<Ipv4Addr>() {
        let o = ip.octets();
        return ip.is_loopback()
            || o[0] == 10
            || (o[0] == 192 && o[1] == 168)
            || (o[0] == 172 && (16..=31).contains(&o[1]));
    }
    false
}

pub(crate) fn resolve_base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_host)
        .unwrap_or_else(|| "localhost:8787".to_string());
    let forwarded_proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|p| p == "http" || p == "https");
    let scheme = match forwarded_proto.as_deref() {
        Some("https") => "https",
        Some("http") => "http",
        _ => {
            if is_local_or_rfc1918(&host) {
                "http"
            } else {
                "https"
            }
        }
    };
    format!("{scheme}://{host}")
}

pub async fn get_kwgt_guide(
    headers: HeaderMap,
    Path(symbol_raw): Path<String>,
) -> Response {
    let Some(sym) = SymbolId::from_str_strict(&symbol_raw) else {
        return (StatusCode::BAD_REQUEST, "Unsupported symbol").into_response();
    };
    let base = resolve_base_url(&headers);
    let api_url = format!("{base}/api/v1/widget/{}", sym.as_str());

    let txt = format!(
        r#"# QuantPulse Native Android Home Screen Widget (KWGT / Kustom Widget)
# 1. Установите KWGT из Google Play и добавьте виджет 4x2 на рабочий стол Android
# 2. Нажмите на виджет -> Создайте текстовые элементы и вставьте формулы ниже:

[Цена]
$wg("{api_url}", json, .priceFormatted)$

[Режим рынка (HMM)]
$wg("{api_url}", json, .regime)$

[Давление потока]
$wg("{api_url}", json, .pressureLabel)$

[Токсичность VPIN + Hurst + CVaR]
VPIN $wg("{api_url}", json, .vpinPct)$ · H=$tc(cut, wg("{api_url}", json, .hurst), 4)$ · CVaR $tc(cut, wg("{api_url}", json, .cvar99Pct), 4)$%

# Совет: для работы на телефоне через USB выполните на ПК:
#   adb reverse tcp:8787 tcp:8787
# или укажите Wi-Fi IP ПК вместо localhost.
"#
    );

    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        txt,
    )
        .into_response()
}

pub async fn get_scriptable_js(
    headers: HeaderMap,
    Path(symbol_raw): Path<String>,
) -> Response {
    let Some(sym) = SymbolId::from_str_strict(&symbol_raw) else {
        return (StatusCode::BAD_REQUEST, "Unsupported symbol").into_response();
    };
    let base = resolve_base_url(&headers);
    let api_url = format!("{base}/api/v1/widget/{}", sym.as_str());

    let script = format!(
        r##"// QuantPulse Native iOS Home Screen Widget (Scriptable)
// 1. Install "Scriptable" from the iOS App Store
// 2. Create a new script, paste this code, and add a Scriptable widget to your iPhone Home Screen
const API_URL = "{api_url}";

async function createWidget() {{
  const w = new ListWidget();
  const grad = new LinearGradient();
  grad.locations = [0, 1];
  grad.colors = [new Color("#0B101B"), new Color("#121A2B")];
  w.backgroundGradient = grad;
  w.setPadding(14, 16, 14, 16);

  try {{
    const req = new Request(API_URL);
    req.timeoutInterval = 5;
    const d = await req.loadJSON();

    const header = w.addStack();
    header.centerAlignContent();
    const title = header.addText("QUANTPULSE · " + d.shortName);
    title.font = Font.semiboldSystemFont(11);
    title.textColor = new Color("#8E9BAE");
    header.addSpacer();
    const chg = header.addText((d.change24hPct >= 0 ? "+" : "") + d.change24hPct.toFixed(2) + "%");
    chg.font = Font.boldMonospacedSystemFont(11);
    chg.textColor = d.change24hPct >= 0 ? new Color("#30D158") : new Color("#FF453A");

    w.addSpacer(6);
    const price = w.addText("$" + d.price.toLocaleString("en-US", {{ maximumFractionDigits: 2 }}));
    price.font = Font.boldRoundedSystemFont(24);
    price.textColor = Color.white();

    w.addSpacer(4);
    const regime = w.addText(d.regime);
    regime.font = Font.mediumSystemFont(11);
    regime.textColor = new Color("#64D2FF");

    w.addSpacer(8);
    const row = w.addStack();
    const vpin = row.addText("VPIN " + d.vpinPct);
    vpin.font = Font.semiboldMonospacedSystemFont(10);
    vpin.textColor = d.vpin > 0.65 ? new Color("#FF453A") : new Color("#30D158");
    row.addSpacer();
    const hurst = row.addText("H=" + d.hurst.toFixed(2));
    hurst.font = Font.semiboldMonospacedSystemFont(10);
    hurst.textColor = new Color("#FFD60A");
    row.addSpacer();
    const cvar = row.addText("CVaR " + d.cvar99Pct.toFixed(1) + "%");
    cvar.font = Font.semiboldMonospacedSystemFont(10);
    cvar.textColor = new Color("#BF5AF2");
  }} catch (e) {{
    const err = w.addText("QuantPulse Offline");
    err.font = Font.semiboldSystemFont(13);
    err.textColor = new Color("#FF453A");
  }}

  return w;
}}

const widget = await createWidget();
if (config.runsInWidget) {{
  Script.setWidget(widget);
}} else {{
  await widget.presentMedium();
}}
Script.complete();
"##
    );

    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        script,
    )
        .into_response()
}
