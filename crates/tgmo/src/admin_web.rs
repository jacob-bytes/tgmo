//! Embedded desktop Admin Web and its JSON API.
//!
//! Admin Web is intentionally separate from the Telegram Mini App. It uses a
//! one-time link issued by the Bot, server-side sessions, and CSRF validation;
//! it never trusts Mini App `initData` or client-supplied admin IDs.

use std::{
    collections::VecDeque,
    env,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use teloxide::Bot;
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    adapters::{AdapterError, SourceAdapter, whmcs::WhmcsAdapter},
    config::Config,
    domain::SubscriptionTarget,
    http::{HttpFetcher, PageFetcher, validate_source_url_shape},
    store::{
        AdminAuditEntry, AdminSession, ChannelBindingSummary, MerchantSummary, QueueStats,
        SourceSummary, Store,
    },
};
use url::Url;

use crate::verifier::TeloxideChannelVerifier;

const INDEX_HTML: &str = include_str!("../admin-web/index.html");
const LOGIN_HTML: &str = include_str!("../admin-web/login.html");
const ADMIN_JS: &str = include_str!("../admin-web/admin.js");
const LOGIN_JS: &str = include_str!("../admin-web/login.js");
const ADMIN_CSS: &str = include_str!("../admin-web/admin.css");
const SESSION_COOKIE: &str = "tgmo_admin_session";
const CSRF_HEADER: &str = "x-csrf-token";
pub const DEFAULT_ADMIN_WEB_BIND: &str = "127.0.0.1:8081";
pub const DEFAULT_ADMIN_LOGIN_TTL_SECONDS: u64 = 300;
pub const DEFAULT_ADMIN_SESSION_TTL_SECONDS: u64 = 43_200;
pub const DEFAULT_ADMIN_MAX_SESSIONS: u64 = 5;
pub const DEFAULT_ADMIN_LOGIN_RATE_LIMIT: u64 = 20;
const ADMIN_LOGIN_RATE_WINDOW: Duration = Duration::from_secs(60);
const ADMIN_WEB_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

struct LoginAttemptLimiter {
    limit: usize,
    window: Duration,
    attempts: VecDeque<Instant>,
}

impl LoginAttemptLimiter {
    fn new(limit: u64) -> Self {
        Self {
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
            window: ADMIN_LOGIN_RATE_WINDOW,
            attempts: VecDeque::new(),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        while self
            .attempts
            .front()
            .is_some_and(|attempt| now.duration_since(*attempt) >= self.window)
        {
            self.attempts.pop_front();
        }
        if self.attempts.len() >= self.limit {
            return false;
        }
        self.attempts.push_back(now);
        true
    }
}

struct AdminState {
    accounts: AccountsService,
    session_ttl_seconds: u64,
    max_sessions: u64,
    secure_cookie: bool,
    source_fetcher: Arc<dyn PageFetcher>,
    login_limiter: Mutex<LoginAttemptLimiter>,
    channel_verification_available: bool,
}

#[derive(Debug)]
enum ApiError {
    Unauthorized,
    LoginFailed,
    Forbidden,
    BadRequest(String),
    NotFound,
    Conflict(String),
    TooManyRequests,
    Unavailable(String),
    Internal,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
}

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "Admin Web API internal error");
        Self::Internal
    }
}

impl From<ServiceError> for ApiError {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::Unauthorized => Self::Forbidden,
            ServiceError::InvalidInput(message) => Self::BadRequest(message),
            ServiceError::AlreadyExists(message) => Self::Conflict(message),
            ServiceError::NotFound(_) => Self::NotFound,
            ServiceError::Internal(error) => Self::internal(error),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "会话无效或已过期，请在 Bot 中重新发送 /admin web".to_owned(),
            ),
            Self::LoginFailed => (
                StatusCode::UNAUTHORIZED,
                "invalid_login",
                "登录链接无效、已使用或已过期，请在 Bot 中重新发送 /admin web".to_owned(),
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "管理员权限或请求校验失败，请刷新页面后重试".to_owned(),
            ),
            Self::BadRequest(detail) => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                format!("请求参数无效：{detail}"),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "目标不存在或已删除".to_owned(),
            ),
            Self::Conflict(detail) => (
                StatusCode::CONFLICT,
                "conflict",
                format!("操作冲突：{detail}"),
            ),
            Self::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "登录尝试过于频繁，请稍后再试".to_owned(),
            ),
            Self::Unavailable(detail) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                format!("服务暂不可用：{detail}"),
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "服务暂时不可用，请稍后重试".to_owned(),
            ),
        };
        (status, Json(ErrorBody { code, message })).into_response()
    }
}

#[derive(Serialize)]
struct SessionResponse {
    admin_user_id: i64,
    csrf_token: String,
    expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct MerchantAdminDto {
    id: i64,
    slug: String,
    name: String,
    adapter_key: String,
    enabled: bool,
    source_count: i64,
}

impl From<MerchantSummary> for MerchantAdminDto {
    fn from(merchant: MerchantSummary) -> Self {
        Self {
            id: merchant.id,
            slug: merchant.slug,
            name: merchant.name,
            adapter_key: merchant.adapter_key,
            enabled: merchant.enabled,
            source_count: merchant.source_count,
        }
    }
}

#[derive(Serialize)]
struct SourceAdminDto {
    id: i64,
    merchant_id: i64,
    merchant_name: String,
    url: String,
    label: String,
    interval_seconds: i32,
    jitter_seconds: i32,
    health: String,
    enabled: bool,
    last_attempt_at: Option<DateTime<Utc>>,
    last_success_at: Option<DateTime<Utc>>,
    consecutive_failures: i32,
    last_error_kind: Option<String>,
}

impl From<SourceSummary> for SourceAdminDto {
    fn from(source: SourceSummary) -> Self {
        Self {
            id: source.id,
            merchant_id: source.merchant_id,
            merchant_name: source.merchant_name,
            url: source.url,
            label: source.label,
            interval_seconds: source.interval_seconds,
            jitter_seconds: source.jitter_seconds,
            health: source.health,
            enabled: source.enabled,
            last_attempt_at: source.last_attempt_at,
            last_success_at: source.last_success_at,
            consecutive_failures: source.consecutive_failures,
            last_error_kind: source.last_error_kind,
        }
    }
}

#[derive(Serialize)]
struct ChannelAdminDto {
    binding_id: i64,
    channel_chat_id: i64,
    title: String,
    channel_enabled: bool,
    permission_ok: bool,
    target_kind: String,
    target_title: String,
}

impl From<ChannelBindingSummary> for ChannelAdminDto {
    fn from(binding: ChannelBindingSummary) -> Self {
        Self {
            binding_id: binding.binding_id,
            channel_chat_id: binding.channel_chat_id,
            title: binding.title,
            channel_enabled: binding.channel_enabled,
            permission_ok: binding.permission_ok,
            target_kind: binding.target_kind,
            target_title: binding.target_title,
        }
    }
}

#[derive(Serialize)]
struct QueueAdminDto {
    pending: i64,
    sending: i64,
    dead: i64,
    canceled: i64,
    admin_alerts_pending: i64,
    admin_alerts_sending: i64,
    admin_alerts_dead: i64,
    oldest_pending_at: Option<DateTime<Utc>>,
}

impl From<QueueStats> for QueueAdminDto {
    fn from(stats: QueueStats) -> Self {
        Self {
            pending: stats.pending,
            sending: stats.sending,
            dead: stats.dead,
            canceled: stats.canceled,
            admin_alerts_pending: stats.admin_alerts_pending,
            admin_alerts_sending: stats.admin_alerts_sending,
            admin_alerts_dead: stats.admin_alerts_dead,
            oldest_pending_at: stats.oldest_pending_at,
        }
    }
}

#[derive(Serialize)]
struct AuditAdminDto {
    id: i64,
    admin_user_id: i64,
    action: String,
    target_type: String,
    target_id: String,
    details: Value,
    created_at: DateTime<Utc>,
}

impl From<AdminAuditEntry> for AuditAdminDto {
    fn from(entry: AdminAuditEntry) -> Self {
        Self {
            id: entry.id,
            admin_user_id: entry.admin_user_id,
            action: entry.action,
            target_type: entry.target_type,
            target_id: entry.target_id,
            details: entry.details,
            created_at: entry.created_at,
        }
    }
}

#[derive(Serialize)]
struct StatusResponse {
    server_time: DateTime<Utc>,
    merchants: Vec<MerchantAdminDto>,
    sources: Vec<SourceAdminDto>,
    channels: Vec<ChannelAdminDto>,
    queue: QueueAdminDto,
    audit: Vec<AuditAdminDto>,
    channel_verification_available: bool,
}

#[derive(Serialize)]
struct IdResponse {
    id: i64,
}

#[derive(Serialize)]
struct PreviewOfferDto {
    external_id: String,
    name: String,
    url: String,
    stock_state: String,
    stock_quantity: Option<i32>,
    price_text: Option<String>,
}

#[derive(Serialize)]
struct PreviewResponse {
    total_offers: usize,
    offers: Vec<PreviewOfferDto>,
    warnings: Vec<String>,
    total_warnings: usize,
}

#[derive(Deserialize)]
struct ExchangeRequest {
    token: String,
}

#[derive(Deserialize)]
struct TestSourceRequest {
    url: String,
}

#[derive(Deserialize)]
struct AddMerchantRequest {
    slug: String,
    name: String,
    url: String,
    label: Option<String>,
}

#[derive(Deserialize)]
struct AddSourceRequest {
    url: String,
    label: Option<String>,
}

#[derive(Deserialize)]
struct SetEnabledRequest {
    enabled: bool,
}

#[derive(Deserialize)]
struct SetIntervalRequest {
    interval_seconds: i32,
}

#[derive(Deserialize)]
struct SetSourceUrlRequest {
    url: String,
}

#[derive(Deserialize)]
struct ConfirmRequest {
    confirm: bool,
}

#[derive(Deserialize)]
struct DeleteMerchantRequest {
    confirm_slug: String,
}

#[derive(Deserialize)]
struct BindChannelRequest {
    channel_chat_id: i64,
    target_kind: String,
    target_id: i64,
}

#[derive(Deserialize)]
struct SetChannelEnabledRequest {
    enabled: bool,
}

fn env_u64(name: &str, default: u64) -> anyhow::Result<u64> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<u64>()
            .with_context(|| format!("invalid {name}")),
        _ => Ok(default),
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

fn bind_is_loopback(bind: &str) -> bool {
    bind.parse::<std::net::SocketAddr>()
        .map(|address| address.ip().is_loopback())
        .unwrap_or_else(|_| bind.starts_with("localhost:"))
}

fn normalize_admin_web_public_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("TGMO_ADMIN_WEB_URL must not be empty"));
    }
    let url = Url::parse(trimmed).context("invalid TGMO_ADMIN_WEB_URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(anyhow!("TGMO_ADMIN_WEB_URL must use http or https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(anyhow!("TGMO_ADMIN_WEB_URL must not include credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(anyhow!(
            "TGMO_ADMIN_WEB_URL must not include a query or fragment"
        ));
    }
    if url.path() != "/" {
        return Err(anyhow!("TGMO_ADMIN_WEB_URL must not include a path prefix"));
    }
    let host = url
        .host_str()
        .context("TGMO_ADMIN_WEB_URL must include a host")?;
    if url.scheme() == "http" && !is_loopback_host(host) {
        return Err(anyhow!(
            "TGMO_ADMIN_WEB_URL must use https for a non-loopback host"
        ));
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

/// Read the browser-facing Admin Web base URL. The Bot uses this to build its
/// one-time login links; an unset value disables the `/admin web` command.
pub fn admin_web_public_url_from_env() -> anyhow::Result<Option<String>> {
    match env::var("TGMO_ADMIN_WEB_URL") {
        Ok(value) if !value.trim().is_empty() => normalize_admin_web_public_url(&value).map(Some),
        _ => Ok(None),
    }
}

pub fn admin_login_ttl_from_env() -> anyhow::Result<u64> {
    let ttl = env_u64(
        "TGMO_ADMIN_LOGIN_TTL_SECONDS",
        DEFAULT_ADMIN_LOGIN_TTL_SECONDS,
    )?;
    if !(60..=3_600).contains(&ttl) {
        return Err(anyhow!(
            "TGMO_ADMIN_LOGIN_TTL_SECONDS must be between 60 and 3600"
        ));
    }
    Ok(ttl)
}

pub fn login_url(base: &str, token: &str) -> String {
    format!("{}/login#token={token}", base.trim_end_matches('/'))
}

/// Run the optional embedded Admin Web server.
pub async fn run(store: Store, config: Config) -> anyhow::Result<()> {
    if config.admin_user_ids.is_empty() {
        tracing::warn!("TGMO_ADMIN_IDS is empty; no administrator can log in to Admin Web");
    }
    let public_url = admin_web_public_url_from_env()?
        .ok_or_else(|| anyhow!("TGMO_ADMIN_WEB_URL is required for the admin-web process"))?;
    let secure_cookie = public_url.starts_with("https://");
    let bind =
        env::var("TGMO_ADMIN_WEB_BIND").unwrap_or_else(|_| DEFAULT_ADMIN_WEB_BIND.to_owned());
    if bind.trim().is_empty() {
        return Err(anyhow!("TGMO_ADMIN_WEB_BIND must not be empty"));
    }
    if !bind_is_loopback(&bind) && !secure_cookie {
        return Err(anyhow!(
            "TGMO_ADMIN_WEB_URL must be https when TGMO_ADMIN_WEB_BIND is not loopback"
        ));
    }
    let session_ttl_seconds = env_u64(
        "TGMO_ADMIN_SESSION_TTL_SECONDS",
        DEFAULT_ADMIN_SESSION_TTL_SECONDS,
    )?;
    if !(300..=604_800).contains(&session_ttl_seconds) {
        return Err(anyhow!(
            "TGMO_ADMIN_SESSION_TTL_SECONDS must be between 300 and 604800"
        ));
    }
    let max_sessions = env_u64("TGMO_ADMIN_MAX_SESSIONS", DEFAULT_ADMIN_MAX_SESSIONS)?;
    if !(1..=50).contains(&max_sessions) {
        return Err(anyhow!("TGMO_ADMIN_MAX_SESSIONS must be between 1 and 50"));
    }
    let login_rate_limit = env_u64(
        "TGMO_ADMIN_LOGIN_RATE_LIMIT",
        DEFAULT_ADMIN_LOGIN_RATE_LIMIT,
    )?;
    if !(1..=600).contains(&login_rate_limit) {
        return Err(anyhow!(
            "TGMO_ADMIN_LOGIN_RATE_LIMIT must be between 1 and 600 attempts per minute"
        ));
    }
    let source_fetcher: Arc<dyn PageFetcher> = Arc::new(HttpFetcher::new(config.fetch.clone())?);
    let mut accounts = AccountsService::new(store, &config);
    let channel_verification_available = match env::var("TELEGRAM_BOT_TOKEN") {
        Ok(token) if !token.trim().is_empty() => {
            accounts = accounts.with_channel_verifier(Arc::new(TeloxideChannelVerifier::from_bot(
                Bot::new(token.trim().to_owned()),
            )));
            true
        }
        _ => false,
    };
    if !channel_verification_available {
        tracing::warn!(
            "TELEGRAM_BOT_TOKEN is not set; Admin Web channel binding and re-enable are unavailable"
        );
    }
    let state = Arc::new(AdminState {
        accounts,
        session_ttl_seconds,
        max_sessions,
        secure_cookie,
        source_fetcher,
        login_limiter: Mutex::new(LoginAttemptLimiter::new(login_rate_limit)),
        channel_verification_available,
    });
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding Admin Web server on {bind}"))?;
    tracing::info!(%bind, "Admin Web server started");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Admin Web server shutting down");
        })
        .await
        .context("serving Admin Web server")?;
    Ok(())
}

fn build_router(state: Arc<AdminState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/login", get(login))
        .route("/admin.js", get(admin_js))
        .route("/login.js", get(login_js))
        .route("/admin.css", get(admin_css))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/admin/auth/exchange", post(api_exchange))
        .route("/api/admin/me", get(api_me))
        .route("/api/admin/logout", post(api_logout))
        .route(
            "/api/admin/sessions/revoke-all",
            post(api_revoke_all_sessions),
        )
        .route("/api/admin/status", get(api_status))
        .route("/api/admin/test-source", post(api_test_source))
        .route("/api/admin/merchants", post(api_add_merchant))
        .route(
            "/api/admin/merchants/{slug}/enabled",
            post(api_set_merchant_enabled),
        )
        .route("/api/admin/merchants/{slug}/sources", post(api_add_source))
        .route("/api/admin/merchants/{slug}", delete(api_delete_merchant))
        .route(
            "/api/admin/sources/{id}/enabled",
            post(api_set_source_enabled),
        )
        .route(
            "/api/admin/sources/{id}/interval",
            post(api_set_source_interval),
        )
        .route("/api/admin/sources/{id}/url", post(api_set_source_url))
        .route("/api/admin/sources/{id}", delete(api_delete_source))
        .route("/api/admin/channels/bind", post(api_bind_channel))
        .route(
            "/api/admin/channels/{chat_id}/enabled",
            post(api_set_channel_enabled),
        )
        .route(
            "/api/admin/channels/bindings/{id}",
            delete(api_unbind_channel),
        )
        .with_state(state)
        .layer(middleware::from_fn(security_headers))
}

fn static_response(content_type: &'static str, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

async fn index() -> Response {
    static_response("text/html; charset=utf-8", INDEX_HTML)
}

async fn login() -> Response {
    static_response("text/html; charset=utf-8", LOGIN_HTML)
}

async fn admin_js() -> Response {
    static_response("application/javascript; charset=utf-8", ADMIN_JS)
}

async fn login_js() -> Response {
    static_response("application/javascript; charset=utf-8", LOGIN_JS)
}

async fn admin_css() -> Response {
    static_response("text/css; charset=utf-8", ADMIN_CSS)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}

async fn readyz(State(state): State<Arc<AdminState>>) -> Response {
    match state.accounts.store().ping().await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"status": "ready"}))).into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "Admin Web readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"status": "unavailable"})),
            )
                .into_response()
        }
    }
}

fn session_cookie_value(headers: &HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().find_map(|value| {
        let value = value.to_str().ok()?;
        value.split(';').find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name == SESSION_COOKIE).then(|| value.to_owned())
        })
    })
}

fn session_cookie(token: &str, ttl_seconds: u64, secure: bool) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={ttl_seconds}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn clear_session_cookie(secure: bool) -> String {
    let mut cookie = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn constant_time_eq(expected: &str, provided: &str) -> bool {
    let expected = expected.as_bytes();
    let provided = provided.as_bytes();
    if expected.len() != provided.len() {
        return false;
    }
    expected
        .iter()
        .zip(provided)
        .fold(0_u8, |diff, (left, right)| diff | (left ^ right))
        == 0
}

fn ensure_csrf(headers: &HeaderMap, session: &AdminSession) -> Result<(), ApiError> {
    let provided = headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::Forbidden)?;
    if constant_time_eq(&session.csrf_token, provided) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

async fn require_admin(state: &AdminState, headers: &HeaderMap) -> Result<AdminSession, ApiError> {
    let raw = session_cookie_value(headers).ok_or(ApiError::Unauthorized)?;
    state
        .accounts
        .admin_restore_web_session(&raw, Utc::now())
        .await?
        .ok_or(ApiError::Unauthorized)
}

async fn require_admin_csrf(
    state: &AdminState,
    headers: &HeaderMap,
) -> Result<(AdminSession, String), ApiError> {
    let raw = session_cookie_value(headers).ok_or(ApiError::Unauthorized)?;
    let session = state
        .accounts
        .admin_restore_web_session(&raw, Utc::now())
        .await?
        .ok_or(ApiError::Unauthorized)?;
    ensure_csrf(headers, &session)?;
    Ok((session, raw))
}

async fn api_exchange(
    State(state): State<Arc<AdminState>>,
    Json(request): Json<ExchangeRequest>,
) -> Result<Response, ApiError> {
    let allowed = state
        .login_limiter
        .lock()
        .map(|mut limiter| limiter.allow(Instant::now()))
        .unwrap_or(false);
    if !allowed {
        return Err(ApiError::TooManyRequests);
    }
    let Some(session) = state
        .accounts
        .admin_exchange_web_login(
            &request.token,
            state.session_ttl_seconds,
            state.max_sessions,
            Utc::now(),
        )
        .await?
    else {
        return Err(ApiError::LoginFailed);
    };
    let cookie = session_cookie(
        &session.session_token,
        state.session_ttl_seconds,
        state.secure_cookie,
    );
    let mut response = Json(SessionResponse {
        admin_user_id: session.admin_user_id,
        csrf_token: session.csrf_token,
        expires_at: session.expires_at,
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn api_me(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Json<SessionResponse>, ApiError> {
    let session = require_admin(&state, &headers).await?;
    Ok(Json(SessionResponse {
        admin_user_id: session.admin_user_id,
        csrf_token: session.csrf_token,
        expires_at: session.expires_at,
    }))
}

async fn api_logout(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(raw) = session_cookie_value(&headers) {
        if let Some(session) = state
            .accounts
            .admin_restore_web_session(&raw, Utc::now())
            .await?
        {
            ensure_csrf(&headers, &session)?;
            state.accounts.admin_revoke_web_session(&raw).await?;
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_session_cookie(state.secure_cookie))
            .map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn api_revoke_all_sessions(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    state
        .accounts
        .admin_revoke_all_web_sessions(session.admin_user_id, Utc::now())
        .await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&clear_session_cookie(state.secure_cookie))
            .map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn api_status(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Json<StatusResponse>, ApiError> {
    let session = require_admin(&state, &headers).await?;
    let admin_user_id = session.admin_user_id;
    let merchants = state
        .accounts
        .admin_list_merchants(admin_user_id)
        .await?
        .into_iter()
        .map(MerchantAdminDto::from)
        .collect();
    let sources = state
        .accounts
        .admin_source_health(admin_user_id)
        .await?
        .into_iter()
        .map(SourceAdminDto::from)
        .collect();
    let channels = state
        .accounts
        .admin_list_channels(admin_user_id)
        .await?
        .into_iter()
        .map(ChannelAdminDto::from)
        .collect();
    let queue = QueueAdminDto::from(state.accounts.admin_queue_stats(admin_user_id).await?);
    let audit = state
        .accounts
        .admin_recent_audit(admin_user_id, 50)
        .await?
        .into_iter()
        .map(AuditAdminDto::from)
        .collect();
    Ok(Json(StatusResponse {
        server_time: Utc::now(),
        merchants,
        sources,
        channels,
        queue,
        audit,
        channel_verification_available: state.channel_verification_available,
    }))
}

async fn api_test_source(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Json(request): Json<TestSourceRequest>,
) -> Result<Json<PreviewResponse>, ApiError> {
    let _ = require_admin_csrf(&state, &headers).await?;
    let url = Url::parse(request.url.trim())
        .map_err(|error| ApiError::BadRequest(format!("invalid source URL: {error}")))?;
    validate_source_url_shape(&url)
        .map_err(|error| ApiError::BadRequest(format!("invalid source URL: {error}")))?;
    let output = WhmcsAdapter
        .load(&url, state.source_fetcher.as_ref())
        .await
        .map_err(|error| match error {
            AdapterError::Fetch(error) => ApiError::BadRequest(format!("试运行失败：{error}")),
            AdapterError::Parse(error) => ApiError::BadRequest(format!("无法解析页面：{error}")),
        })?;
    let total_offers = output.offers.len();
    let total_warnings = output.warnings.len();
    let offers = output
        .offers
        .into_iter()
        .take(20)
        .map(|offer| PreviewOfferDto {
            external_id: offer.external_id,
            name: offer.name,
            url: offer.url.to_string(),
            stock_state: offer.stock_state.as_str().to_owned(),
            stock_quantity: offer.stock_quantity,
            price_text: offer
                .attributes
                .get("price_text")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        })
        .collect();
    let warnings = output.warnings.into_iter().take(20).collect();
    Ok(Json(PreviewResponse {
        total_offers,
        offers,
        warnings,
        total_warnings,
    }))
}

async fn api_add_merchant(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Json(request): Json<AddMerchantRequest>,
) -> Result<Json<IdResponse>, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    let id = state
        .accounts
        .admin_add_whmcs(
            session.admin_user_id,
            &request.slug,
            &request.name,
            &request.url,
            request.label.as_deref(),
            Utc::now(),
        )
        .await?;
    Ok(Json(IdResponse { id }))
}

async fn api_set_merchant_enabled(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(request): Json<SetEnabledRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    state
        .accounts
        .admin_set_merchant_enabled(session.admin_user_id, &slug, request.enabled, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_delete_merchant(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(request): Json<DeleteMerchantRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    if request.confirm_slug.trim() != slug {
        return Err(ApiError::BadRequest(
            "confirm_slug must exactly match the merchant slug".to_owned(),
        ));
    }
    state
        .accounts
        .admin_delete_merchant(session.admin_user_id, &slug, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_add_source(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(request): Json<AddSourceRequest>,
) -> Result<Json<IdResponse>, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    let id = state
        .accounts
        .admin_add_source(
            session.admin_user_id,
            &slug,
            &request.url,
            request.label.as_deref(),
            Utc::now(),
        )
        .await?;
    Ok(Json(IdResponse { id }))
}

async fn api_set_source_enabled(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<SetEnabledRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    state
        .accounts
        .admin_set_source_enabled(session.admin_user_id, id, request.enabled, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_set_source_interval(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<SetIntervalRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    state
        .accounts
        .admin_set_source_interval(
            session.admin_user_id,
            id,
            request.interval_seconds,
            Utc::now(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_set_source_url(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<SetSourceUrlRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    state
        .accounts
        .admin_set_source_url(session.admin_user_id, id, &request.url, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_delete_source(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ConfirmRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    if !request.confirm {
        return Err(ApiError::BadRequest(
            "deleting a source requires explicit confirmation".to_owned(),
        ));
    }
    state
        .accounts
        .admin_delete_source(session.admin_user_id, id, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_subscription_target(kind: &str, id: i64) -> Option<SubscriptionTarget> {
    if id <= 0 {
        return None;
    }
    match kind.trim().to_ascii_lowercase().as_str() {
        "merchant" => Some(SubscriptionTarget::Merchant(id)),
        "source" | "category" => Some(SubscriptionTarget::Source(id)),
        "offer" => Some(SubscriptionTarget::Offer(id)),
        _ => None,
    }
}

async fn api_bind_channel(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Json(request): Json<BindChannelRequest>,
) -> Result<Json<IdResponse>, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    if !state.channel_verification_available {
        return Err(ApiError::Unavailable(
            "channel verification requires TELEGRAM_BOT_TOKEN in tgmo-admin-web".to_owned(),
        ));
    }
    let target =
        parse_subscription_target(&request.target_kind, request.target_id).ok_or_else(|| {
            ApiError::BadRequest(
                "target_kind must be merchant, source, or offer and target_id must be positive"
                    .to_owned(),
            )
        })?;
    let id = state
        .accounts
        .admin_bind_channel(
            session.admin_user_id,
            request.channel_chat_id,
            target,
            Utc::now(),
        )
        .await?;
    Ok(Json(IdResponse { id }))
}

async fn api_set_channel_enabled(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(chat_id): Path<i64>,
    Json(request): Json<SetChannelEnabledRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    if request.enabled {
        if !state.channel_verification_available {
            return Err(ApiError::Unavailable(
                "channel verification requires TELEGRAM_BOT_TOKEN in tgmo-admin-web".to_owned(),
            ));
        }
        state
            .accounts
            .admin_enable_channel(session.admin_user_id, chat_id, Utc::now())
            .await?;
    } else {
        state
            .accounts
            .admin_disable_channel(session.admin_user_id, chat_id, Utc::now())
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn api_unbind_channel(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ConfirmRequest>,
) -> Result<StatusCode, ApiError> {
    let (session, _) = require_admin_csrf(&state, &headers).await?;
    if !request.confirm {
        return Err(ApiError::BadRequest(
            "unbinding a channel requires explicit confirmation".to_owned(),
        ));
    }
    state
        .accounts
        .admin_unbind_channel(session.admin_user_id, id, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn security_headers(request: axum::http::Request<Body>, next: Next) -> Response {
    let path = request.uri().path();
    let no_store = path.starts_with("/api/")
        || path == "/"
        || path == "/login"
        || path == "/healthz"
        || path == "/readyz";
    let static_asset = path == "/admin.js" || path == "/login.js" || path == "/admin.css";
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(ADMIN_WEB_CSP),
    );
    if no_store {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    } else if static_asset {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use axum::{
        body::to_bytes,
        http::{Method, Request},
    };
    use serde_json::json;
    use sqlx::PgPool;
    use tgmo_core::channels::{ChannelVerificationError, ChannelVerifier, VerifiedChannel};
    use tgmo_core::http::{FetchError, FetchedPage};
    use tower::ServiceExt;

    use super::*;

    const TEST_ADMIN_ID: i64 = 9_000;

    struct FakeFetcher {
        page: FetchedPage,
    }

    #[async_trait]
    impl PageFetcher for FakeFetcher {
        async fn fetch(&self, _url: &Url) -> Result<FetchedPage, FetchError> {
            Ok(self.page.clone())
        }
    }

    struct FakeChannelVerifier;

    #[async_trait]
    impl ChannelVerifier for FakeChannelVerifier {
        async fn verify(&self, chat_id: i64) -> Result<VerifiedChannel, ChannelVerificationError> {
            if chat_id < 0 {
                Ok(VerifiedChannel {
                    chat_id,
                    title: "Channel One".to_owned(),
                })
            } else {
                Err(ChannelVerificationError::NotChannel)
            }
        }
    }

    fn sample_page() -> FetchedPage {
        FetchedPage {
            final_url: Url::parse("https://merchant.example/store").unwrap(),
            status: 200,
            content_type: Some("text/html".to_owned()),
            body: r#"
                <article class="tt-single-product">
                  <div class="tt-product-name"><h5>Alpha VPS</h5></div>
                  <span class="qty">2 available</span>
                  <span class="price">$5.00 USD</span>
                  <a class="btn-order-now" href="/cart.php?a=add&amp;pid=101">Order</a>
                </article>
                <article class="tt-single-product">
                  <div class="tt-product-name"><h5>Beta VPS</h5></div>
                  <span class="qty">Out of stock</span>
                  <span class="price">$9.00 USD</span>
                  <a class="btn-order-now" href="/cart.php?a=add&amp;pid=202">Order</a>
                </article>
            "#
            .to_owned(),
        }
    }

    fn test_config() -> Config {
        let mut config = Config::for_tests("postgres://unused/test");
        config.admin_user_ids.insert(TEST_ADMIN_ID);
        config.fetch.allow_private_hosts = true;
        config
    }

    fn test_state(pool: PgPool, secure_cookie: bool) -> Arc<AdminState> {
        test_state_with(pool, secure_cookie, None, 600, 5)
    }

    fn test_state_with(
        pool: PgPool,
        secure_cookie: bool,
        channel_verifier: Option<Arc<dyn ChannelVerifier>>,
        login_rate_limit: u64,
        max_sessions: u64,
    ) -> Arc<AdminState> {
        let config = test_config();
        let store = Store::new(pool);
        let mut accounts = AccountsService::new(store, &config);
        let channel_verification_available = channel_verifier.is_some();
        if let Some(verifier) = channel_verifier {
            accounts = accounts.with_channel_verifier(verifier);
        }
        Arc::new(AdminState {
            accounts,
            session_ttl_seconds: 3_600,
            max_sessions,
            secure_cookie,
            source_fetcher: Arc::new(FakeFetcher {
                page: sample_page(),
            }),
            login_limiter: std::sync::Mutex::new(LoginAttemptLimiter::new(login_rate_limit)),
            channel_verification_available,
        })
    }

    fn request(
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        csrf: Option<&str>,
        body: Option<Value>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = csrf {
            builder = builder.header(CSRF_HEADER, csrf);
        }
        let body = if let Some(body) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        } else {
            Body::empty()
        };
        builder.body(body).unwrap()
    }

    async fn response_json(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    async fn start_session(state: &Arc<AdminState>) -> (String, String, String) {
        let app = build_router(state.clone());
        let token = state
            .accounts
            .admin_create_web_login(TEST_ADMIN_ID, 300, Utc::now())
            .await
            .unwrap();
        let response = app
            .oneshot(request(
                Method::POST,
                "/api/admin/auth/exchange",
                None,
                None,
                Some(json!({"token": token})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        let body = response_json(response).await;
        let csrf = body["csrf_token"].as_str().unwrap().to_owned();
        (cookie, csrf, set_cookie)
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn admin_web_requires_session_csrf_and_audits_actions(pool: PgPool) {
        let state = test_state(pool.clone(), false);
        let app = build_router(state.clone());
        let response = app
            .clone()
            .oneshot(request(Method::GET, "/api/admin/status", None, None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store"
        );
        let page = app
            .clone()
            .oneshot(request(Method::GET, "/", None, None, None))
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(
            page.headers()
                .get(header::X_FRAME_OPTIONS)
                .unwrap()
                .to_str()
                .unwrap(),
            "DENY"
        );
        assert!(
            page.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert_eq!(
            page.headers()
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store"
        );
        let script = app
            .clone()
            .oneshot(request(Method::GET, "/admin.js", None, None, None))
            .await
            .unwrap();
        assert_eq!(
            script
                .headers()
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-cache"
        );

        let invalid_login = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/auth/exchange",
                None,
                None,
                Some(json!({"token": "not-a-valid-token"})),
            ))
            .await
            .unwrap();
        assert_eq!(invalid_login.status(), StatusCode::UNAUTHORIZED);

        let (cookie, csrf, set_cookie) = start_session(&state).await;
        assert!(!set_cookie.contains("; Secure"));

        let me = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/me",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(me.status(), StatusCode::OK);
        let me = response_json(me).await;
        assert_eq!(me["admin_user_id"], TEST_ADMIN_ID);
        assert_eq!(me["csrf_token"], csrf.as_str());

        let status = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(status.status(), StatusCode::OK);
        let status = response_json(status).await;
        assert_eq!(status["merchants"], json!([]));

        let without_csrf = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/merchants",
                Some(&cookie),
                None,
                Some(json!({
                    "slug": "web-demo",
                    "name": "Web Demo",
                    "url": "https://merchant.example/store"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(without_csrf.status(), StatusCode::FORBIDDEN);
        let wrong_csrf = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/merchants",
                Some(&cookie),
                Some("wrong-csrf-token"),
                Some(json!({
                    "slug": "web-demo",
                    "name": "Web Demo",
                    "url": "https://merchant.example/store"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN);
        let merchant_count: i64 = sqlx::query_scalar("SELECT count(*) FROM merchants")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(merchant_count, 0);

        let added = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/merchants",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "slug": "web-demo",
                    "name": "Web Demo",
                    "url": "https://merchant.example/store",
                    "label": "主商品列表"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(added.status(), StatusCode::OK);
        let added = response_json(added).await;
        let merchant_id = added["id"].as_i64().unwrap();
        assert!(merchant_id > 0);
        let audit_action: String = sqlx::query_scalar(
            "SELECT action FROM admin_audit WHERE admin_user_id = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(TEST_ADMIN_ID)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audit_action, "merchant.add");

        let status = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        let status = response_json(status).await;
        assert_eq!(status["merchants"][0]["slug"], "web-demo");
        let source_id = status["sources"][0]["id"].as_i64().unwrap();
        assert_eq!(
            status["sources"][0]["url"],
            "https://merchant.example/store"
        );

        let disabled = app
            .clone()
            .oneshot(request(
                Method::POST,
                &format!("/api/admin/sources/{source_id}/enabled"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"enabled": false})),
            ))
            .await
            .unwrap();
        assert_eq!(disabled.status(), StatusCode::NO_CONTENT);
        let enabled: bool = sqlx::query_scalar("SELECT enabled FROM sources WHERE id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!enabled);

        let unconfirmed = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/api/admin/sources/{source_id}"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm": false})),
            ))
            .await
            .unwrap();
        assert_eq!(unconfirmed.status(), StatusCode::BAD_REQUEST);
        let wrong_merchant_confirm = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                "/api/admin/merchants/web-demo",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm_slug": "other"})),
            ))
            .await
            .unwrap();
        assert_eq!(wrong_merchant_confirm.status(), StatusCode::BAD_REQUEST);

        let deleted_source = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/api/admin/sources/{source_id}"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm": true})),
            ))
            .await
            .unwrap();
        assert_eq!(deleted_source.status(), StatusCode::NO_CONTENT);
        let deleted_merchant = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                "/api/admin/merchants/web-demo",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm_slug": "web-demo"})),
            ))
            .await
            .unwrap();
        assert_eq!(deleted_merchant.status(), StatusCode::NO_CONTENT);
        let remaining_merchants: i64 = sqlx::query_scalar("SELECT count(*) FROM merchants")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining_merchants, 0);

        let logout = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/logout",
                Some(&cookie),
                Some(&csrf),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(logout.status(), StatusCode::NO_CONTENT);
        assert!(
            logout
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        let after_logout = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn admin_web_test_source_previews_without_writing(pool: PgPool) {
        let state = test_state(pool.clone(), false);
        let app = build_router(state.clone());
        let (cookie, csrf, _) = start_session(&state).await;
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/test-source",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"url": "https://merchant.example/store"})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let preview = response_json(response).await;
        assert_eq!(preview["total_offers"], 2);
        assert_eq!(preview["offers"][0]["name"], "Alpha VPS");
        assert_eq!(preview["offers"][0]["stock_state"], "in_stock");
        assert_eq!(preview["offers"][0]["price_text"], "$5.00 USD");
        assert_eq!(preview["offers"][1]["stock_state"], "out_of_stock");
        for table in ["merchants", "sources", "offers", "events", "deliveries"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "test_source must not write {table}");
        }

        let bad = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/test-source",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"url": "not a url"})),
            ))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        let forbidden_scheme = app
            .oneshot(request(
                Method::POST,
                "/api/admin/test-source",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"url": "file:///etc/passwd"})),
            ))
            .await
            .unwrap();
        assert_eq!(forbidden_scheme.status(), StatusCode::BAD_REQUEST);
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn admin_web_binds_disables_enables_and_unbinds_channels(pool: PgPool) {
        let state = test_state_with(
            pool.clone(),
            false,
            Some(Arc::new(FakeChannelVerifier)),
            600,
            5,
        );
        let app = build_router(state.clone());
        let (cookie, csrf, _) = start_session(&state).await;
        let merchant_id = state
            .accounts
            .admin_add_whmcs(
                TEST_ADMIN_ID,
                "web-channel",
                "Web Channel",
                "https://merchant.example/store",
                None,
                Utc::now(),
            )
            .await
            .unwrap();

        let invalid_target = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/channels/bind",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "channel_chat_id": -1001,
                    "target_kind": "not-a-target",
                    "target_id": merchant_id
                })),
            ))
            .await
            .unwrap();
        assert_eq!(invalid_target.status(), StatusCode::BAD_REQUEST);

        let bound = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/channels/bind",
                Some(&cookie),
                Some(&csrf),
                Some(json!({
                    "channel_chat_id": -1001,
                    "target_kind": "merchant",
                    "target_id": merchant_id
                })),
            ))
            .await
            .unwrap();
        assert_eq!(bound.status(), StatusCode::OK);
        let binding_id = response_json(bound).await["id"].as_i64().unwrap();

        let status = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        let status = response_json(status).await;
        assert_eq!(status["channel_verification_available"], true);
        assert_eq!(status["channels"][0]["channel_enabled"], true);
        assert_eq!(status["channels"][0]["title"], "Channel One");

        let disabled = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/channels/-1001/enabled",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"enabled": false})),
            ))
            .await
            .unwrap();
        assert_eq!(disabled.status(), StatusCode::NO_CONTENT);
        let status = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(
            response_json(status).await["channels"][0]["channel_enabled"],
            false
        );

        let enabled = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/channels/-1001/enabled",
                Some(&cookie),
                Some(&csrf),
                Some(json!({"enabled": true})),
            ))
            .await
            .unwrap();
        assert_eq!(enabled.status(), StatusCode::NO_CONTENT);

        let unconfirmed = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/api/admin/channels/bindings/{binding_id}"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm": false})),
            ))
            .await
            .unwrap();
        assert_eq!(unconfirmed.status(), StatusCode::BAD_REQUEST);
        let unbound = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/api/admin/channels/bindings/{binding_id}"),
                Some(&cookie),
                Some(&csrf),
                Some(json!({"confirm": true})),
            ))
            .await
            .unwrap();
        assert_eq!(unbound.status(), StatusCode::NO_CONTENT);
        let status = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/admin/status",
                Some(&cookie),
                None,
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response_json(status).await["channels"], json!([]));

        let no_verifier_state = test_state(pool.clone(), false);
        let no_verifier_app = build_router(no_verifier_state.clone());
        let (no_verifier_cookie, no_verifier_csrf, _) = start_session(&no_verifier_state).await;
        let unavailable = no_verifier_app
            .oneshot(request(
                Method::POST,
                "/api/admin/channels/bind",
                Some(&no_verifier_cookie),
                Some(&no_verifier_csrf),
                Some(json!({
                    "channel_chat_id": -1001,
                    "target_kind": "merchant",
                    "target_id": merchant_id
                })),
            ))
            .await
            .unwrap();
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response_json(unavailable).await["code"], "unavailable");
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn admin_web_rate_limits_login_exchange(pool: PgPool) {
        let state = test_state_with(pool, false, None, 1, 5);
        let app = build_router(state);
        let first = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/auth/exchange",
                None,
                None,
                Some(json!({"token": "bad-token"})),
            ))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::UNAUTHORIZED);
        let second = app
            .oneshot(request(
                Method::POST,
                "/api/admin/auth/exchange",
                None,
                None,
                Some(json!({"token": "bad-token"})),
            ))
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response_json(second).await["code"], "too_many_requests");
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn admin_web_revokes_all_sessions(pool: PgPool) {
        let state = test_state(pool.clone(), false);
        let app = build_router(state.clone());
        let (cookie, csrf, _) = start_session(&state).await;
        let second_token = state
            .accounts
            .admin_create_web_login(TEST_ADMIN_ID, 300, Utc::now())
            .await
            .unwrap();
        let second = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/auth/exchange",
                None,
                None,
                Some(json!({"token": second_token})),
            ))
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second_cookie = second
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        let revoked = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/admin/sessions/revoke-all",
                Some(&cookie),
                Some(&csrf),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
        assert!(
            revoked
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        for stale_cookie in [&cookie, &second_cookie] {
            let status = app
                .clone()
                .oneshot(request(
                    Method::GET,
                    "/api/admin/status",
                    Some(stale_cookie),
                    None,
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(status.status(), StatusCode::UNAUTHORIZED);
        }
        let details: Value = sqlx::query_scalar(
            "SELECT details FROM admin_audit WHERE action = 'admin.sessions.revoke_all' ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(details["sessions_revoked"], 2);
    }

    #[test]
    fn session_cookie_sets_secure_only_when_configured() {
        let plain = session_cookie("abc", 300, false);
        assert!(plain.contains("HttpOnly"));
        assert!(plain.contains("SameSite=Strict"));
        assert!(!plain.contains("; Secure"));
        assert!(session_cookie("abc", 300, true).contains("; Secure"));
    }

    #[test]
    fn admin_web_public_url_is_normalized_and_requires_safe_http() {
        assert_eq!(
            normalize_admin_web_public_url("https://admin.example.test/").unwrap(),
            "https://admin.example.test"
        );
        assert_eq!(
            normalize_admin_web_public_url("http://127.0.0.1:8081").unwrap(),
            "http://127.0.0.1:8081"
        );
        assert_eq!(
            normalize_admin_web_public_url("http://[::1]:8081").unwrap(),
            "http://[::1]:8081"
        );
        assert!(normalize_admin_web_public_url("http://admin.example.test").is_err());
        assert!(normalize_admin_web_public_url("https://admin.example.test/base").is_err());
        assert!(normalize_admin_web_public_url("https://user:pass@admin.example.test").is_err());
        assert!(normalize_admin_web_public_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn admin_login_url_puts_the_token_in_the_fragment() {
        let url = login_url("https://admin.example.test/", "abc123");
        assert_eq!(url, "https://admin.example.test/login#token=abc123");
        assert!(!url.contains("?token="));
    }
}
