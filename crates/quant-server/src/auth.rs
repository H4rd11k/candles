use axum::{
    extract::State,
    http::{header, header::HeaderValue, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::*;

use crate::ingest::AppState;

const CHALLENGE_TTL: Duration = Duration::from_secs(300);
const SESSION_TTL: Duration = Duration::from_secs(86_400);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusResponse {
    pub authenticated: bool,
    pub credential_count: usize,
    pub rp_id: String,
    pub security_headers_active: bool,
}

#[derive(Deserialize)]
pub struct RegisterOptionsRequest {
    #[serde(default)]
    pub promotion: bool,
}

#[derive(Clone)]
pub struct AuthManager {
    webauthn: Arc<Webauthn>,
    rp_id: String,
    is_https: bool,
    require_auth: bool,
    credentials: Arc<RwLock<Vec<Passkey>>>,
    reg_states: Arc<DashMap<String, (PasskeyRegistration, Instant)>>,
    auth_states: Arc<DashMap<String, (PasskeyAuthentication, Instant)>>,
    sessions: Arc<DashMap<String, (Uuid, Instant)>>,
    storage_path: PathBuf,
    user_id: Uuid,
}

impl AuthManager {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let data_dir = std::env::var("DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        let require_auth = std::env::var("REQUIRE_AUTH").as_deref() == Ok("1");
        Self::with_options(data_dir, require_auth)
    }

    pub fn with_options(
        data_dir: PathBuf,
        require_auth: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let rp_id = std::env::var("RP_ID").unwrap_or_else(|_| "localhost".to_string());
        let rp_origin_str =
            std::env::var("RP_ORIGIN").unwrap_or_else(|_| "http://localhost:8787".to_string());
        let rp_origin = Url::parse(&rp_origin_str)?;
        let is_https = rp_origin.scheme() == "https";

        let mut builder = WebauthnBuilder::new(&rp_id, &rp_origin)?
            .rp_name("QuantPulse Institutional");

        if let Ok(extra_origins) = std::env::var("RP_ORIGINS") {
            for raw in extra_origins.split(',') {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(parsed) = Url::parse(trimmed) {
                    builder = builder.append_allowed_origin(&parsed);
                }
            }
        }

        let webauthn = builder.build()?;
        let storage_path = data_dir.join("passkeys.json");
        let credentials = Self::load_credentials(&storage_path);

        Ok(Self {
            webauthn: Arc::new(webauthn),
            rp_id,
            is_https,
            require_auth,
            credentials: Arc::new(RwLock::new(credentials)),
            reg_states: Arc::new(DashMap::new()),
            auth_states: Arc::new(DashMap::new()),
            sessions: Arc::new(DashMap::new()),
            storage_path,
            user_id: Uuid::parse_str("7f5b4a2c-9d1e-4b3a-8c2f-1a2b3c4d5e6f")?,
        })
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    pub fn require_auth(&self) -> bool {
        self.require_auth
    }

    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        let now = Instant::now();
        self.extract_cookie(headers, self.cookie_name())
            .and_then(|tok| {
                self.sessions
                    .get(&tok)
                    .map(|entry| now.duration_since(entry.1) < SESSION_TTL)
            })
            .unwrap_or(false)
    }

    pub fn spawn_cleanup(&self) {
        let reg = self.reg_states.clone();
        let auth = self.auth_states.clone();
        let sess = self.sessions.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let now = Instant::now();
                reg.retain(|_, (_, created)| now.duration_since(*created) < CHALLENGE_TTL);
                auth.retain(|_, (_, created)| now.duration_since(*created) < CHALLENGE_TTL);
                sess.retain(|_, (_, created)| now.duration_since(*created) < SESSION_TTL);
            }
        });
    }

    fn load_credentials(path: &Path) -> Vec<Passkey> {
        let Ok(bytes) = std::fs::read(path) else {
            return Vec::new();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn persist_credentials_sync(path: &Path, creds: &[Passkey]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create credential directory: {e}"))?;
        }
        let json = serde_json::to_vec_pretty(creds)
            .map_err(|e| format!("Failed to serialize passkeys: {e}"))?;
        let tmp = path.with_extension(format!("json.{}.tmp", Uuid::new_v4()));
        std::fs::write(&tmp, json).map_err(|e| format!("Failed to write temp file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Failed to rename passkeys file: {e}")
        })?;
        Ok(())
    }

    async fn persist_credentials_async(&self, creds: Vec<Passkey>) -> Result<(), String> {
        let path = self.storage_path.clone();
        tokio::task::spawn_blocking(move || Self::persist_credentials_sync(&path, &creds))
            .await
            .map_err(|e| format!("Credential persist task failed: {e}"))?
    }

    fn cookie_name(&self) -> &'static str {
        if self.is_https {
            "__Host-qp_session"
        } else {
            "qp_session"
        }
    }

    fn extract_cookie(&self, headers: &HeaderMap, name: &str) -> Option<String> {
        let raw = headers.get(header::COOKIE)?.to_str().ok()?;
        for part in raw.split(';') {
            let mut kv = part.trim().splitn(2, '=');
            if let (Some(k), Some(v)) = (kv.next(), kv.next()) {
                if k == name {
                    return Some(v.to_string());
                }
            }
        }
        None
    }

    fn build_session_cookie(&self, token: &str) -> String {
        let secure = if self.is_https { "; Secure" } else { "" };
        format!(
            "{}={}; SameSite=Lax; HttpOnly{}; Path=/; Max-Age=86400",
            self.cookie_name(),
            token,
            secure
        )
    }

    fn build_expired_session_cookie(&self) -> String {
        let secure = if self.is_https { "; Secure" } else { "" };
        format!(
            "{}=; SameSite=Lax; HttpOnly{}; Path=/; Max-Age=0",
            self.cookie_name(),
            secure
        )
    }

    fn build_challenge_cookie(&self, token: &str) -> String {
        let secure = if self.is_https { "; Secure" } else { "" };
        format!("qp_chal={token}; SameSite=Lax; HttpOnly{secure}; Path=/; Max-Age=300")
    }
}

pub async fn auth_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let auth = &state.auth;
    let authenticated = auth.is_authenticated(&headers);
    let count = auth.credentials.read().await.len();

    Json(AuthStatusResponse {
        authenticated,
        credential_count: count,
        rp_id: auth.rp_id.clone(),
        security_headers_active: true,
    })
    .into_response()
}

pub async fn register_options(
    State(state): State<AppState>,
    req: Option<Json<RegisterOptionsRequest>>,
) -> Response {
    let _is_promotion = req.map(|r| r.promotion).unwrap_or(false);
    let auth = &state.auth;
    let creds = auth.credentials.read().await;
    let exclude: Vec<CredentialID> = creds.iter().map(|c| c.cred_id().clone()).collect();
    let exclude_opt = if exclude.is_empty() {
        None
    } else {
        Some(exclude)
    };

    match auth.webauthn.start_passkey_registration(
        auth.user_id,
        "quantpulse-trader",
        "QuantPulse Trader",
        exclude_opt,
    ) {
        Ok((ccr, reg_state)) => {
            let chal_id = Uuid::new_v4().to_string();
            auth.reg_states.insert(chal_id.clone(), (reg_state, Instant::now()));
            let mut resp = Json(ccr.public_key).into_response();
            if let Ok(hv) = HeaderValue::from_str(&auth.build_challenge_cookie(&chal_id)) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("WebAuthn error: {e}") })),
        )
            .into_response(),
    }
}

pub async fn register_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(reg): Json<RegisterPublicKeyCredential>,
) -> Response {
    let auth = &state.auth;
    let Some(chal_id) = auth.extract_cookie(&headers, "qp_chal") else {
        return (StatusCode::BAD_REQUEST, "Missing challenge cookie").into_response();
    };
    let Some((_, (reg_state, created))) = auth.reg_states.remove(&chal_id) else {
        return (StatusCode::BAD_REQUEST, "Expired or unknown challenge").into_response();
    };
    if created.elapsed() > CHALLENGE_TTL {
        return (StatusCode::BAD_REQUEST, "Challenge expired").into_response();
    }

    match auth.webauthn.finish_passkey_registration(&reg, &reg_state) {
        Ok(passkey) => {
            let snapshot = {
                let mut creds = auth.credentials.write().await;
                creds.push(passkey.clone());
                creds.clone()
            };
            // Persist asynchronously outside the write lock; roll back on I/O failure
            if let Err(e) = auth.persist_credentials_async(snapshot).await {
                let mut creds = auth.credentials.write().await;
                creds.retain(|c| c.cred_id() != passkey.cred_id());
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }

            let sess_id = Uuid::new_v4().to_string();
            auth.sessions
                .insert(sess_id.clone(), (auth.user_id, Instant::now()));

            let mut resp =
                Json(serde_json::json!({ "ok": true, "authenticated": true })).into_response();
            if let Ok(hv) = HeaderValue::from_str(&auth.build_session_cookie(&sess_id)) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(e) => (StatusCode::BAD_REQUEST, format!("Registration failed: {e}")).into_response(),
    }
}

pub async fn login_options(State(state): State<AppState>) -> Response {
    let auth = &state.auth;
    let creds = auth.credentials.read().await;
    if creds.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "No passkeys registered" })),
        )
            .into_response();
    }
    match auth.webauthn.start_passkey_authentication(&creds) {
        Ok((rcr, auth_state)) => {
            let chal_id = Uuid::new_v4().to_string();
            auth.auth_states
                .insert(chal_id.clone(), (auth_state, Instant::now()));
            let mut resp = Json(rcr.public_key).into_response();
            if let Ok(hv) = HeaderValue::from_str(&auth.build_challenge_cookie(&chal_id)) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("WebAuthn error: {e}") })),
        )
            .into_response(),
    }
}

pub async fn login_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(auth_cred): Json<PublicKeyCredential>,
) -> Response {
    let auth = &state.auth;
    let Some(chal_id) = auth.extract_cookie(&headers, "qp_chal") else {
        return (StatusCode::BAD_REQUEST, "Missing challenge cookie").into_response();
    };
    let Some((_, (auth_state, created))) = auth.auth_states.remove(&chal_id) else {
        return (StatusCode::BAD_REQUEST, "Expired or unknown challenge").into_response();
    };
    if created.elapsed() > CHALLENGE_TTL {
        return (StatusCode::BAD_REQUEST, "Challenge expired").into_response();
    }

    {
        let creds = auth.credentials.read().await;
        if !creds.iter().any(|c| c.cred_id() == &auth_cred.raw_id) {
            return (StatusCode::NOT_FOUND, "Credential not found").into_response();
        }
    }

    match auth
        .webauthn
        .finish_passkey_authentication(&auth_cred, &auth_state)
    {
        Ok(auth_result) => {
            let snapshot = {
                let mut creds = auth.credentials.write().await;
                for c in creds.iter_mut() {
                    c.update_credential(&auth_result);
                }
                creds.clone()
            };
            if let Err(e) = auth.persist_credentials_async(snapshot).await {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }

            let sess_id = Uuid::new_v4().to_string();
            auth.sessions
                .insert(sess_id.clone(), (auth.user_id, Instant::now()));

            let mut resp =
                Json(serde_json::json!({ "ok": true, "authenticated": true })).into_response();
            if let Ok(hv) = HeaderValue::from_str(&auth.build_session_cookie(&sess_id)) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(e) => {
            (StatusCode::UNAUTHORIZED, format!("Authentication failed: {e}")).into_response()
        }
    }
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let auth = &state.auth;
    if let Some(tok) = auth.extract_cookie(&headers, auth.cookie_name()) {
        auth.sessions.remove(&tok);
    }
    let mut resp = Json(serde_json::json!({ "ok": true, "authenticated": false })).into_response();
    // CRITICAL: Clear ONLY "cookies" — NEVER "storage" or "cache" so the user's encrypted
    // localStorage AES-256-GCM vault and PWA offline shell are never wiped on logout!
    resp.headers_mut()
        .insert("clear-site-data", HeaderValue::from_static("\"cookies\""));
    if let Ok(hv) = HeaderValue::from_str(&auth.build_expired_session_cookie()) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    resp
}
