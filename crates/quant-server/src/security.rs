use axum::{
    body::Body,
    extract::{ConnectInfo, Request},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use dashmap::DashMap;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

static TRUST_PROXY: OnceLock<bool> = OnceLock::new();

fn trust_proxy() -> bool {
    *TRUST_PROXY.get_or_init(|| std::env::var("TRUST_PROXY").as_deref() == Ok("1"))
}

#[derive(Clone)]
pub struct RateLimiter {
    buckets: Arc<DashMap<String, (f64, Instant)>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            buckets: Arc::new(DashMap::new()),
        }
    }

    pub fn allow(&self, key: &str, capacity: f64, refill_per_sec: f64) -> bool {
        let now = Instant::now();
        let mut entry = self
            .buckets
            .entry(key.to_string())
            .or_insert((capacity, now));
        let (tokens, last) = entry.value_mut();
        let elapsed = now.duration_since(*last).as_secs_f64();
        *tokens = (*tokens + elapsed * refill_per_sec).min(capacity);
        *last = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub fn sanitize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn parse_origin(origin: &str) -> Option<(String, String, u16)> {
    let parsed = Url::parse(origin).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((parsed.scheme().to_string(), host, port))
}

pub fn is_allowed_ws_origin(origin: Option<&str>, request_host: Option<&str>) -> bool {
    let Some(orig) = origin else {
        return false;
    };
    if matches!(
        orig,
        "http://localhost:8787"
            | "http://127.0.0.1:8787"
            | "https://localhost:8787"
            | "http://localhost:5173"
    ) {
        return true;
    }
    if let Ok(extra) = std::env::var("APP_ORIGIN") {
        if orig == extra.trim() {
            return true;
        }
    }
    if let Ok(extra_list) = std::env::var("RP_ORIGINS") {
        if extra_list.split(',').any(|item| orig == item.trim()) {
            return true;
        }
    }
    // Same-origin Host match with default-port normalization (:80 for http, :443 for https):
    // allows Android over Wi-Fi LAN (e.g., 192.168.x.x:8787) or HTTPS reverse proxy while
    // strictly blocking cross-site CSWSH and cross-port mismatches.
    if let (Some((scheme, orig_host, orig_port)), Some(req_host_raw)) =
        (parse_origin(orig), request_host)
    {
        if let Some(req_host) = sanitize_host(req_host_raw) {
            if let Ok(req_url) = Url::parse(&format!("{scheme}://{req_host}")) {
                if let (Some(rh), Some(rp)) = (req_url.host_str(), req_url.port_or_known_default())
                {
                    if orig_host.eq_ignore_ascii_case(rh) && orig_port == rp {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn should_rate_limit(path: &str) -> bool {
    path.starts_with("/api/") || path == "/ws"
}

pub async fn security_middleware(
    axum::extract::State(limiter): axum::extract::State<RateLimiter>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let req_host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_host);

    // Rate limiting ONLY on /api/* and /ws — exempt static assets, /, /widget, /sw.js, /healthz
    if should_rate_limit(&path) {
        let is_auth = path.starts_with("/api/v1/auth/");
        let (cap, rate) = if is_auth { (15.0, 0.25) } else { (120.0, 12.0) };
        let client_ip = if trust_proxy() {
            req.headers()
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(',').next())
                .map(|s| s.trim().to_string())
        } else {
            None
        }
        .or_else(|| {
            req.extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0.ip().to_string())
        })
        .unwrap_or_else(|| "local".to_string());

        let key = format!("{}:{client_ip}", if is_auth { "auth" } else { "api" });
        if !limiter.allow(&key, cap, rate) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "5")],
                "Rate limit exceeded",
            )
                .into_response();
        }
    }

    // WebSocket Handshake Origin validation (CSWSH protection)
    if path == "/ws" {
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        if !is_allowed_ws_origin(origin, req_host.as_deref()) {
            return (StatusCode::FORBIDDEN, "WebSocket Origin rejected").into_response();
        }
    }

    // Fetch Metadata Resource Isolation + Origin CSRF fallback on /api/* (except public /api/v1/widget/*)
    if path.starts_with("/api/") && !path.starts_with("/api/v1/widget/") {
        if let Some(site) = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
        {
            if !matches!(site, "same-origin" | "same-site" | "none") {
                return (StatusCode::FORBIDDEN, "Cross-site API request blocked").into_response();
            }
        } else if req.method() == Method::POST {
            // Fallback CSRF check when Sec-Fetch-Site is absent (e.g. Mi Browser) and Origin is present
            if let Some(origin) = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
                if !is_allowed_ws_origin(Some(origin), req_host.as_deref()) {
                    return (StatusCode::FORBIDDEN, "Cross-origin POST blocked").into_response();
                }
            }
        }
    }

    let is_widget_route = path == "/widget" || path.starts_with("/widget/");
    let is_widget_api = path.starts_with("/api/v1/widget/");
    let mut res = next.run(req).await;
    let headers = res.headers_mut();

    let frame_ancestors = if is_widget_route {
        "frame-ancestors 'self'"
    } else {
        "frame-ancestors 'none'"
    };
    let ws_connect = match req_host {
        Some(ref h) => format!("ws://{h} wss://{h}"),
        None => "ws://localhost:8787 ws://127.0.0.1:8787 wss:".to_string(),
    };
    let csp = format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self' {ws_connect}; worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; {frame_ancestors}; trusted-types qp-sw-policy; require-trusted-types-for 'script'"
    );
    if let Ok(val) = HeaderValue::from_str(&csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, val);
    }

    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static(if is_widget_route { "SAMEORIGIN" } else { "DENY" }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), geolocation=(), microphone=(), payment=(), usb=()"),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin-allow-popups"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static(if is_widget_api {
            "cross-origin"
        } else {
            "same-origin"
        }),
    );
    headers.insert(
        header::VARY,
        HeaderValue::from_static("Sec-Fetch-Dest, Sec-Fetch-Mode, Sec-Fetch-Site"),
    );

    res
}

pub fn spawn_rate_limiter_cleanup(limiter: RateLimiter) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(120));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let now = Instant::now();
            limiter
                .buckets
                .retain(|_, (_, last)| now.duration_since(*last) < Duration::from_secs(300));
        }
    });
}
