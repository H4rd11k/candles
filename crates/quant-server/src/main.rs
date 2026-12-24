mod alerts;
mod auth;
mod bybit;
mod ingest;
mod okx;
mod paper;
mod recorder;
mod registry;
mod security;
mod widget_api;

use axum::{
    extract::{DefaultBodyLimit, State},
    middleware,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use quant_core::FeedMode;
use serde::Serialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{watch, RwLock, Semaphore};
use tower_http::services::{ServeDir, ServeFile};
use tracing::info;

use crate::auth::AuthManager;
use crate::ingest::{
    bootstrap_binance_rest, build_http_client, get_snapshot, post_mode, spawn_background_loops,
    ws_handler, AppState, EngineHub, SnapshotBundle, MAX_WS_CLIENTS,
};
use crate::security::{security_middleware, spawn_rate_limiter_cleanup, RateLimiter};
use crate::widget_api::{
    get_kwgt_guide, get_network_info, get_scriptable_js, get_widget_json, get_widget_summary,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthzPayload {
    status: &'static str,
    mode: FeedMode,
    feed_status: String,
    last_live_tick_ms: u64,
    ws_clients: usize,
}

async fn get_healthz(State(state): State<AppState>) -> impl IntoResponse {
    let bundle = state.snap_rx.borrow().clone();
    let p = &bundle.payload;
    Json(HealthzPayload {
        status: "ok",
        mode: p.mode,
        feed_status: p.feed_status.clone(),
        last_live_tick_ms: p.last_live_tick_ms,
        ws_clients: state.ws_clients.load(Ordering::Relaxed),
    })
}

fn resolve_bind_addr() -> (String, u16) {
    if let Ok(bind) = std::env::var("BIND_ADDR") {
        let trimmed = bind.trim().to_string();
        if !trimmed.is_empty() {
            let port = trimmed
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                .unwrap_or(8787);
            return (trimmed, port);
        }
    }
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(8787);
    (format!("0.0.0.0:{port}"), port)
}

fn resolve_web_dist_dir() -> PathBuf {
    std::env::var("WEB_DIST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("web/dist"))
}

pub fn build_app(
    state: AppState,
    limiter: RateLimiter,
    alerts_hub: Arc<alerts::SignalAlertHub>,
) -> Router {
    let dist_dir = resolve_web_dist_dir();
    let index_file = dist_dir.join("index.html");
    let serve_widget = ServeFile::new(&index_file);
    let serve_spa = ServeDir::new(&dist_dir).not_found_service(ServeFile::new(index_file));

    Router::new()
        .route("/healthz", get(get_healthz))
        .route_service("/widget", serve_widget)
        .route("/api/v1/snapshot", get(get_snapshot))
        .route("/api/v1/mode", post(post_mode))
        .route("/api/v1/instruments", get(registry::get_instruments_search))
        .route(
            "/api/v1/instrument/{venue}/{symbol}",
            get(registry::get_dynamic_instrument),
        )
        .route("/api/v1/watchlist/strip", get(registry::get_watchlist_strip))
        .route("/api/v1/decision/profile", post(paper::post_decision_profile))
        .route("/api/v1/paper", get(paper::get_paper_ledger))
        .route("/api/v1/paper/open", post(paper::post_paper_open))
        .route("/api/v1/paper/close", post(paper::post_paper_close))
        .route("/api/v1/paper/config", post(paper::post_paper_config))
        .route("/api/v1/paper/reset", post(paper::post_paper_reset))
        .route(
            "/api/v1/alerts/signals",
            get(alerts::get_signal_alerts).with_state(alerts_hub),
        )
        .route("/api/v1/network/info", get(get_network_info))
        .route("/api/v1/widget/summary", get(get_widget_summary))
        .route("/api/v1/widget/{symbol}", get(get_widget_json))
        .route("/api/v1/widget/{symbol}/kwgt.txt", get(get_kwgt_guide))
        .route(
            "/api/v1/widget/{symbol}/scriptable.js",
            get(get_scriptable_js),
        )
        .route("/api/v1/auth/status", get(auth::auth_status))
        .route(
            "/api/v1/auth/passkey/register/options",
            post(auth::register_options),
        )
        .route(
            "/api/v1/auth/passkey/register/verify",
            post(auth::register_verify),
        )
        .route(
            "/api/v1/auth/passkey/login/options",
            post(auth::login_options),
        )
        .route("/api/v1/auth/passkey/login/verify", post(auth::login_verify))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/ws", get(ws_handler))
        .fallback_service(serve_spa)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(limiter, security_middleware))
        .with_state(state)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!("Received SIGINT; initiating graceful shutdown");
        }
        _ = terminate => {
            info!("Received SIGTERM; initiating graceful shutdown");
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "quant_server=info".into()),
        )
        .init();

    let (bind_addr, server_port) = resolve_bind_addr();
    let initial_hub = EngineHub::new_bootstrapped();
    let (init_payload, init_live) = initial_hub.current_payloads();
    let initial_bundle = SnapshotBundle::from_payloads(init_payload, init_live);

    let hub = Arc::new(RwLock::new(initial_hub));
    let paper = Arc::new(RwLock::new(paper::PaperLedger::new()));
    let (snap_tx, snap_rx) = watch::channel(initial_bundle);
    let auth = AuthManager::new().expect("Failed to initialize WebAuthn AuthManager");
    auth.spawn_cleanup();
    let limiter = RateLimiter::new();
    spawn_rate_limiter_cleanup(limiter.clone());
    let ws_semaphore = Arc::new(Semaphore::new(MAX_WS_CLIENTS));
    let ws_clients = Arc::new(AtomicUsize::new(0));
    let http_client = build_http_client();
    let (registry, bybit_cmd_rx, okx_cmd_rx) = registry::EngineRegistry::new(http_client.clone());
    registry.spawn_background(bybit_cmd_rx, okx_cmd_rx);

    // Background 4 Hz mark-to-market loop for dynamic-venue Paper positions (BybitLinear, OkxSwap)
    {
        let paper_dyn = paper.clone();
        let reg_dyn = registry.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(250));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                iv.tick().await;
                let keys = paper_dyn.read().await.open_dynamic_keys();
                if keys.is_empty() {
                    continue;
                }
                let now = crate::ingest::now_ms();
                let mut quotes = Vec::with_capacity(keys.len());
                for key in keys {
                    if let Some(entry) = reg_dyn.engines.get(&key) {
                        let rt_arc = Arc::clone(entry.value());
                        drop(entry);
                        // Keep engine alive against idle eviction while a Paper position is open
                        if let Ok(mut rt) = rt_arc.try_write() {
                            rt.last_accessed_ms = now;
                            let ob = rt.engine.book.metrics();
                            quotes.push(paper::DynamicQuote {
                                key,
                                best_bid: ob.best_bid,
                                best_ask: ob.best_ask,
                                last_price: rt.engine.last_price,
                            });
                        } else if let Ok(rt) = rt_arc.try_read() {
                            let ob = rt.engine.book.metrics();
                            quotes.push(paper::DynamicQuote {
                                key,
                                best_bid: ob.best_bid,
                                best_ask: ob.best_ask,
                                last_price: rt.engine.last_price,
                            });
                        };
                    }
                }
                // Always invoke even when `quotes` is empty so horizon TIMEOUTs still settle
                paper_dyn.write().await.on_dynamic_quotes(&quotes, now);
            }
        });
    }

    let hub_boot = hub.clone();
    let tx_boot = snap_tx.clone();
    let client_boot = http_client.clone();
    tokio::spawn(async move {
        bootstrap_binance_rest(hub_boot, tx_boot, client_boot).await;
    });
    spawn_background_loops(
        hub.clone(),
        paper.clone(),
        snap_tx.clone(),
        ws_clients.clone(),
        http_client,
    );
    recorder::spawn_live_recorder(
        hub.clone(),
        paper.clone(),
        registry.clone(),
        snap_rx.clone(),
    );

    let state = AppState {
        hub,
        paper,
        registry,
        snap_tx,
        snap_rx,
        auth,
        ws_semaphore,
        ws_clients,
        server_port,
    };
    let alerts_hub = Arc::new(alerts::SignalAlertHub::new(alerts::telegram_configured()));
    alerts::spawn_signal_alerts(
        alerts_hub.clone(),
        state.snap_rx.clone(),
        state.registry.clone(),
    );
    let app = build_app(state, limiter, alerts_hub);

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .unwrap_or_else(|e| panic!("Failed to bind {bind_addr}: {e}"));
    info!(
        "QuantPulse Institutional Server listening on http://localhost:{server_port} (bind {bind_addr})"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .expect("Server error");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
    use http_body_util::BodyExt;
    use quant_core::FeedMode;
    use tower::ServiceExt;

    fn test_app_with_auth(require_auth: bool) -> (Router, Arc<RwLock<EngineHub>>, watch::Sender<SnapshotBundle>) {
        let initial_hub = EngineHub::new_bootstrapped();
        let (p, lp) = initial_hub.current_payloads();
        let initial_bundle = SnapshotBundle::from_payloads(p, lp);
        let hub = Arc::new(RwLock::new(initial_hub));
        let (snap_tx, snap_rx) = watch::channel(initial_bundle);
        // Use isolated temp data dir so tests never depend on local disk credentials
        let tmp_dir = std::env::temp_dir().join(format!("qp-test-{}", uuid::Uuid::new_v4()));
        let auth = AuthManager::with_options(tmp_dir, require_auth).expect("auth");
        let limiter = RateLimiter::new();
        let (registry, _bybit_rx, _okx_rx) = registry::EngineRegistry::new(build_http_client());
        let state = AppState {
            hub: hub.clone(),
            paper: Arc::new(RwLock::new(paper::PaperLedger::new())),
            registry,
            snap_tx: snap_tx.clone(),
            snap_rx,
            auth,
            ws_semaphore: Arc::new(Semaphore::new(MAX_WS_CLIENTS)),
            ws_clients: Arc::new(AtomicUsize::new(0)),
            server_port: 8787,
        };
        (
            build_app(
                state,
                limiter,
                Arc::new(alerts::SignalAlertHub::with_cooldown_secs(900, false)),
            ),
            hub,
            snap_tx,
        )
    }

    fn test_app() -> (Router, Arc<RwLock<EngineHub>>) {
        let (app, hub, _) = test_app_with_auth(false);
        (app, hub)
    }

    #[tokio::test]
    async fn test_security_headers_lan_origin_and_fetch_metadata() {
        let (app, _) = test_app();

        // 1. Dynamic CSP adapts to LAN Host header safely
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/snapshot")
                    .header("host", "192.168.1.42:8787")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let csp = res
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("ws://192.168.1.42:8787"));
        assert!(csp.contains("require-trusted-types-for 'script'"));
        assert_eq!(res.headers().get("x-frame-options").unwrap(), "DENY");
        assert_eq!(
            res.headers().get("cross-origin-resource-policy").unwrap(),
            "same-origin"
        );

        // 2. /widget route allows SAMEORIGIN
        let res_w = app
            .clone()
            .oneshot(Request::builder().uri("/widget").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res_w.headers().get("x-frame-options").unwrap(), "SAMEORIGIN");

        // 3. Cross-site Sec-Fetch-Site rejected with 403
        let res_cs = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mode")
                    .header("sec-fetch-site", "cross-site")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"mode":"SimShortSqueeze"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_cs.status(), StatusCode::FORBIDDEN);

        // 4. WebSocket untrusted cross-site Origin rejected with 403
        let res_ws_evil = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ws")
                    .header("host", "192.168.1.42:8787")
                    .header("origin", "https://evil.example")
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_ws_evil.status(), StatusCode::FORBIDDEN);

        // 5. Same-origin Android LAN WebSocket Origin passes Origin gate
        assert!(security::is_allowed_ws_origin(
            Some("http://192.168.1.42:8787"),
            Some("192.168.1.42:8787")
        ));
        assert!(!security::is_allowed_ws_origin(
            Some("https://evil.example"),
            Some("192.168.1.42:8787")
        ));
    }

    #[tokio::test]
    async fn test_live_vs_sim_isolation_and_android_endpoints() {
        let (app, hub, snap_tx) = test_app_with_auth(false);

        // Live state must NOT be contaminated when running SimFlashCrash and returning to Live
        let live_btc_before = hub.read().await.live_engines[0].last_price;
        {
            let mut g = hub.write().await;
            g.set_mode(FeedMode::SimFlashCrash);
            let h = &mut *g;
            for k in 0..20 {
                h.sim.step(
                    &mut h.sim_engines,
                    FeedMode::SimFlashCrash,
                    1_797_775_000_000 + k * 250,
                );
            }
            g.refresh_snapshot();
            let (p, lp) = g.current_payloads();
            snap_tx.send_replace(SnapshotBundle::from_payloads(p, lp));
        }

        // Widget default reads live_engines (NOT SimFlashCrash), while ?includeSim=1 sees SimFlashCrash
        let res_w_live = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/widget/BTCUSDT")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_w_live.status(), StatusCode::OK);
        assert_eq!(
            res_w_live.headers().get("cross-origin-resource-policy").unwrap(),
            "cross-origin"
        );
        assert_eq!(
            res_w_live.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=2"
        );
        let w_live_v: serde_json::Value = serde_json::from_slice(
            &res_w_live.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(w_live_v["mode"], "Live");
        assert!((w_live_v["price"].as_f64().unwrap() - live_btc_before).abs() < 1e-6);

        let res_w_sim = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/widget/BTCUSDT?includeSim=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let w_sim_v: serde_json::Value = serde_json::from_slice(
            &res_w_sim.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(w_sim_v["mode"], "SimFlashCrash");
        assert_eq!(w_sim_v["feedStatus"], "sim");

        hub.write().await.set_mode(FeedMode::Live);
        let live_btc_after = hub.read().await.live_engines[0].last_price;
        assert!(
            (live_btc_before - live_btc_after).abs() < 1e-9,
            "SimFlashCrash contaminated live_engines!"
        );

        // Network info endpoint
        let res_net = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/network/info")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_net.status(), StatusCode::OK);
        let net_v: serde_json::Value = serde_json::from_slice(
            &res_net.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(net_v["adbReverseCmd"], "adb reverse tcp:8787 tcp:8787");

        // Android KWGT widget endpoint
        let res_kwgt = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/widget/BTCUSDT/kwgt.txt")
                    .header("host", "192.168.1.42:8787")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_kwgt.status(), StatusCode::OK);
        let kwgt_txt = String::from_utf8(
            res_kwgt
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(kwgt_txt.contains("http://192.168.1.42:8787/api/v1/widget/BTCUSDT"));
        assert!(kwgt_txt.contains("priceFormatted"));
    }

    #[tokio::test]
    async fn test_adversarial_security_inputs_and_rate_limit() {
        let (app, _) = test_app();

        // 1. Invalid symbol & path traversal -> 400
        for bad_uri in [
            "/api/v1/widget/DOGECOIN",
            "/api/v1/widget/..%2F..%2Fetc%2Fpasswd",
            "/api/v1/widget/BTCUSDT%0AEvil/kwgt.txt",
        ] {
            let r = app
                .clone()
                .oneshot(Request::builder().uri(bad_uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "Failed for {bad_uri}");
        }

        // 2. Oversized body (> 64KB) -> 413 Payload Too Large
        let big_body = "x".repeat(70 * 1024);
        let r_big = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mode")
                    .header("content-type", "application/json")
                    .body(Body::from(big_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_big.status(), StatusCode::PAYLOAD_TOO_LARGE);

        // 3. Unknown FeedMode -> 422 Unprocessable Entity
        let r_bad_mode = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mode")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"mode":"InjectedMode"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_bad_mode.status(), StatusCode::UNPROCESSABLE_ENTITY);

        // 4. Spoofed WS Origin variants rejected -> 403
        for evil_origin in [
            "null",
            "http://evil.localhost:8787",
            "https://localhost:8787.evil.com",
        ] {
            assert!(!security::is_allowed_ws_origin(
                Some(evil_origin),
                Some("localhost:8787")
            ));
        }

        // 5. Auth rate limiter enforces burst limit (15 tokens -> 16th hits 429 with Retry-After: 5)
        let mut saw_429 = false;
        for _ in 0..18 {
            let r = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/v1/auth/status")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            if r.status() == StatusCode::TOO_MANY_REQUESTS {
                assert_eq!(r.headers().get(header::RETRY_AFTER).unwrap(), "5");
                saw_429 = true;
                break;
            }
        }
        assert!(saw_429, "Auth rate limiter did not return 429 after burst!");
    }

    #[tokio::test]
    async fn test_auth_logout_preserves_storage_and_login_options_400_when_empty() {
        let (app, _) = test_app();

        // 1. logout must clear ONLY "cookies" — NEVER "storage" or "cache" — and expire Set-Cookie
        let res_out = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/logout")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_out.status(), StatusCode::OK);
        let csd = res_out
            .headers()
            .get("clear-site-data")
            .expect("Clear-Site-Data header missing")
            .to_str()
            .unwrap();
        assert_eq!(csd, "\"cookies\"");
        assert!(!csd.contains("storage"), "Clear-Site-Data MUST NOT wipe storage!");
        assert!(!csd.contains("cache"), "Clear-Site-Data MUST NOT wipe cache!");
        let set_cookie = res_out
            .headers()
            .get(header::SET_COOKIE)
            .expect("Explicit Set-Cookie Max-Age=0 missing")
            .to_str()
            .unwrap();
        assert!(set_cookie.contains("Max-Age=0"));

        // 2. login_options returns 400 JSON (not 500) when 0 credentials exist
        let res_login = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/passkey/login/options")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_login.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value = serde_json::from_slice(
            &res_login.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert!(body["error"].as_str().is_some());
    }

    #[tokio::test]
    async fn test_healthz_widget_summary_ws_default_ports_and_csrf_origin() {
        let (app, _) = test_app();

        // 1. GET /healthz returns expected JSON fields and is exempt from API rate limiting
        let res_h = app
            .clone()
            .oneshot(Request::builder().uri("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res_h.status(), StatusCode::OK);
        let hv: serde_json::Value = serde_json::from_slice(
            &res_h.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(hv["status"], "ok");
        assert_eq!(hv["mode"], "Live");
        assert_eq!(hv["feedStatus"], "stale");
        assert_eq!(hv["lastLiveTickMs"], 0);
        assert_eq!(hv["wsClients"], 0);

        // 2. GET /api/v1/widget/summary returns all 4 symbols + mode + feedStatus + Cache-Control
        let res_sum = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/widget/summary")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_sum.status(), StatusCode::OK);
        assert_eq!(
            res_sum.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=2"
        );
        let sv: serde_json::Value = serde_json::from_slice(
            &res_sum.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(sv["mode"], "Live");
        assert_eq!(sv["feedStatus"], "stale");
        assert_eq!(sv["symbols"].as_array().unwrap().len(), 4);

        // 3. WS origin default port normalization (:443 and :80)
        assert!(security::is_allowed_ws_origin(
            Some("https://quant.example.com"),
            Some("quant.example.com:443")
        ));
        assert!(security::is_allowed_ws_origin(
            Some("https://quant.example.com:443"),
            Some("quant.example.com")
        ));
        assert!(security::is_allowed_ws_origin(
            Some("http://quant.example.com:80"),
            Some("quant.example.com")
        ));
        assert!(!security::is_allowed_ws_origin(
            Some("https://quant.example.com"),
            Some("quant.example.com:80")
        ));
        assert!(!security::is_allowed_ws_origin(
            Some("http://quant.example.com"),
            Some("quant.example.com:443")
        ));

        // 4. Origin-header CSRF fallback on POST without Sec-Fetch-Site (Mi Browser protection)
        let res_csrf = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mode")
                    .header("host", "192.168.1.42:8787")
                    .header("origin", "https://attacker.example")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"mode":"SimFlashCrash"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_csrf.status(), StatusCode::FORBIDDEN);

        // 5. RFC1918 & X-Forwarded-Proto in widget base URL resolver
        assert!(widget_api::is_local_or_rfc1918("172.16.0.1:8787"));
        assert!(widget_api::is_local_or_rfc1918("172.31.255.254:8787"));
        assert!(!widget_api::is_local_or_rfc1918("172.15.0.1:8787"));
        assert!(!widget_api::is_local_or_rfc1918("172.32.0.1:8787"));
        assert!(!widget_api::is_local_or_rfc1918("172.217.0.1"));

        let mut hdrs = HeaderMap::new();
        hdrs.insert(header::HOST, HeaderValue::from_static("192.168.1.42:8787"));
        hdrs.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(
            widget_api::resolve_base_url(&hdrs),
            "https://192.168.1.42:8787"
        );

        // 6. REQUIRE_AUTH=1 blocks unauthenticated POST /api/v1/mode with 401
        let (auth_app, _, _) = test_app_with_auth(true);
        let res_unauth = auth_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mode")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"mode":"SimFlashCrash"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_unauth.status(), StatusCode::UNAUTHORIZED);

        // 7. Static routes & /healthz are exempt from API rate limiter even beyond 120-req burst
        for _ in 0..135 {
            let r = app
                .clone()
                .oneshot(Request::builder().uri("/healthz").body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
        for static_path in ["/", "/widget", "/sw.js", "/manifest.webmanifest", "/assets/main.js", "/icons/icon-192.png"] {
            let r = app
                .clone()
                .oneshot(Request::builder().uri(static_path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_ne!(
                r.status(),
                StatusCode::TOO_MANY_REQUESTS,
                "Static route {static_path} should not be rate limited"
            );
        }
    }

    #[tokio::test]
    async fn test_dynamic_instruments_search_and_watchlist_strip() {
        let (app, _) = test_app();

        // 1. Search for NOT returns NOT-USDT-SWAP from OkxSwap catalog
        let res_okx = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/instruments?q=NOT&venue=OkxSwap")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_okx.status(), StatusCode::OK);
        let okx_items: serde_json::Value = serde_json::from_slice(
            &res_okx.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        let okx_arr = okx_items.as_array().unwrap();
        assert!(
            okx_arr
                .iter()
                .any(|it| it["key"]["symbol"] == "NOT-USDT" && it["rawExchangeSymbol"] == "NOT-USDT-SWAP"),
            "Expected NOT-USDT-SWAP in /api/v1/instruments?q=NOT&venue=OkxSwap"
        );

        // 2. Search for SUI returns SUI-USDT from BybitLinear catalog
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/instruments?q=SUI&venue=BybitLinear")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let items: serde_json::Value = serde_json::from_slice(
            &res.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        let arr = items.as_array().unwrap();
        assert!(
            arr.iter().any(|it| it["key"]["symbol"] == "SUI-USDT"),
            "Expected SUI-USDT in /api/v1/instruments?q=SUI"
        );

        // 2. Watchlist strip responds 200 JSON cleanly
        let res_strip = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/watchlist/strip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_strip.status(), StatusCode::OK);

        // 3. Invalid venue/symbol rejected cleanly with 400
        let res_bad = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/instrument/UnknownVenue/TON-USDT")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_bad.status(), StatusCode::BAD_REQUEST);
    }
}
