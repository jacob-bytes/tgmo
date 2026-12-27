//! Embedded Mini App frontend and its JSON API.
//!
//! Every API request is authenticated from the Telegram-signed `initData`
//! header. There are no cookies or server-side sessions.

use std::{env, sync::Arc};

use anyhow::Context;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    config::Config,
    domain::SubscriptionTarget,
    store::{OfferOption, Store},
    telegram_auth::{TelegramIdentity, validate_init_data},
};

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const INIT_DATA_HEADER: &str = "x-telegram-init-data";
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' https://telegram.org; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'self'; form-action 'none'; frame-ancestors 'self' https://web.telegram.org https://telegram.org https://*.telegram.org https://t.me https://*.t.me";

struct WebState {
    accounts: AccountsService,
    bot_token: String,
    init_data_max_age_seconds: u64,
}

#[derive(Debug)]
enum ApiError {
    Unauthorized,
    NotRegistered,
    BadRequest(String),
    NotFound,
    Conflict(String),
    Internal,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
}

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "Mini App API internal error");
        Self::Internal
    }
}

impl From<ServiceError> for ApiError {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::Unauthorized => {
                Self::BadRequest("administrator permission required".to_owned())
            }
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
                "登录信息无效或已过期，请重新打开小程序".to_owned(),
            ),
            Self::NotRegistered => (
                StatusCode::FORBIDDEN,
                "not_registered",
                "请先在 Bot 私聊中发送 /start".to_owned(),
            ),
            Self::BadRequest(detail) => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                format!("请求参数无效：{detail}"),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "目标不存在或已停用".to_owned(),
            ),
            Self::Conflict(detail) => (
                StatusCode::CONFLICT,
                "conflict",
                format!("操作冲突：{detail}"),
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
struct MeResponse {
    registered: bool,
    is_admin: bool,
    user_id: i64,
    first_name: String,
    username: Option<String>,
}

#[derive(Serialize)]
struct MerchantDto {
    id: i64,
    slug: String,
    name: String,
}

#[derive(Serialize)]
struct SourceOptionDto {
    id: i64,
    label: String,
}

#[derive(Serialize)]
struct MerchantDetailResponse {
    merchant: MerchantDto,
    sources: Vec<SourceOptionDto>,
}

#[derive(Serialize)]
struct SourceInfoDto {
    id: i64,
    merchant_id: i64,
    merchant_name: String,
    label: String,
    health: String,
    last_success_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct OfferDto {
    id: i64,
    name: String,
    url: String,
    stock_state: String,
    stock_quantity: Option<i32>,
    last_verified_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct SourceDetailResponse {
    source: SourceInfoDto,
    offers: Vec<OfferDto>,
}

#[derive(Serialize)]
struct SubscriptionDto {
    id: i64,
    enabled: bool,
    target_kind: String,
    target_id: i64,
    title: String,
    available: bool,
}

#[derive(Deserialize)]
struct CreateSubscriptionRequest {
    target_kind: String,
    target_id: i64,
}

#[derive(Deserialize)]
struct UpdateSubscriptionRequest {
    enabled: bool,
}

#[derive(Serialize)]
struct IdResponse {
    id: i64,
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

/// Run the optional embedded Mini App server.
pub async fn run(store: Store, config: Config) -> anyhow::Result<()> {
    let bot_token = env::var("TELEGRAM_BOT_TOKEN")
        .context("TELEGRAM_BOT_TOKEN is required for the web process")?;
    if bot_token.trim().is_empty() {
        return Err(anyhow::anyhow!("TELEGRAM_BOT_TOKEN must not be empty"));
    }

    let bind = env::var("TGMO_WEB_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    if bind.trim().is_empty() {
        return Err(anyhow::anyhow!("TGMO_WEB_BIND must not be empty"));
    }
    let init_data_max_age_seconds = env_u64("TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS", 86_400)?;
    if !(60..=604_800).contains(&init_data_max_age_seconds) {
        return Err(anyhow::anyhow!(
            "TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS must be between 60 and 604800"
        ));
    }

    let accounts = AccountsService::new(store, &config);
    let state = Arc::new(WebState {
        accounts,
        bot_token,
        init_data_max_age_seconds,
    });
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding Mini App web server on {bind}"))?;
    tracing::info!(%bind, "Mini App web server started");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Mini App web server shutting down");
        })
        .await
        .context("serving Mini App web server")?;
    Ok(())
}

fn build_router(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/styles.css", get(styles_css))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/me", get(api_me))
        .route("/api/catalog/merchants", get(api_merchants))
        .route("/api/catalog/merchants/{id}", get(api_merchant))
        .route("/api/catalog/sources/{id}", get(api_source))
        .route(
            "/api/subscriptions",
            get(api_list_subscriptions).post(api_create_subscription),
        )
        .route(
            "/api/subscriptions/{id}",
            patch(api_update_subscription).delete(api_delete_subscription),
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

async fn app_js() -> Response {
    static_response("application/javascript; charset=utf-8", APP_JS)
}

async fn styles_css() -> Response {
    static_response("text/css; charset=utf-8", STYLES_CSS)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}

async fn readyz(State(state): State<Arc<WebState>>) -> Response {
    match state.accounts.store().ping().await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"status": "ready"}))).into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "Mini App readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"status": "unavailable"})),
            )
                .into_response()
        }
    }
}

async fn security_headers(request: axum::http::Request<Body>, next: Next) -> Response {
    let path = request.uri().path();
    let no_store = path.starts_with("/api/") || path == "/healthz" || path == "/readyz";
    let static_asset = path == "/" || path == "/app.js" || path == "/styles.css";
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    // Telegram Web embeds Mini Apps in an iframe. X-Frame-Options cannot
    // express an allow-list, so framing is limited with CSP frame-ancestors
    // below to this origin and official Telegram Web origins.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    if no_store {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    } else if static_asset {
        // The binary embeds its assets without content hashes. Force browsers
        // to revalidate so an upgrade does not leave an old app.js cached.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

fn authenticate(headers: &HeaderMap, state: &WebState) -> Result<TelegramIdentity, ApiError> {
    let init_data = headers
        .get(INIT_DATA_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::Unauthorized)?;
    validate_init_data(
        init_data,
        &state.bot_token,
        Utc::now(),
        state.init_data_max_age_seconds,
    )
    .map_err(|error| {
        tracing::debug!(error = %error, "rejected Mini App initData");
        ApiError::Unauthorized
    })
}

async fn is_registered(identity: &TelegramIdentity, state: &WebState) -> Result<bool, ApiError> {
    state
        .accounts
        .store()
        .is_registered(identity.user_id)
        .await
        .map_err(ApiError::internal)
}

async fn require_registered_user(
    headers: &HeaderMap,
    state: &WebState,
) -> Result<TelegramIdentity, ApiError> {
    let identity = authenticate(headers, state)?;
    if !is_registered(&identity, state).await? {
        return Err(ApiError::NotRegistered);
    }
    Ok(identity)
}

async fn api_me(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
) -> Result<Json<MeResponse>, ApiError> {
    let identity = authenticate(&headers, &state)?;
    let registered = is_registered(&identity, &state).await?;
    Ok(Json(MeResponse {
        registered,
        is_admin: state.accounts.is_admin(identity.user_id),
        user_id: identity.user_id,
        first_name: identity.first_name,
        username: identity.username,
    }))
}

fn merchant_dto(merchant: tgmo_core::store::MerchantOption) -> MerchantDto {
    MerchantDto {
        id: merchant.id,
        slug: merchant.slug,
        name: merchant.name,
    }
}

async fn api_merchants(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<MerchantDto>>, ApiError> {
    require_registered_user(&headers, &state).await?;
    let merchants = state
        .accounts
        .store()
        .list_enabled_merchants()
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(merchants.into_iter().map(merchant_dto).collect()))
}

async fn api_merchant(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path(merchant_id): Path<i64>,
) -> Result<Json<MerchantDetailResponse>, ApiError> {
    require_registered_user(&headers, &state).await?;
    let merchants = state
        .accounts
        .store()
        .list_enabled_merchants()
        .await
        .map_err(ApiError::internal)?;
    let merchant = merchants
        .into_iter()
        .find(|merchant| merchant.id == merchant_id)
        .ok_or(ApiError::NotFound)?;
    let sources = state
        .accounts
        .store()
        .list_enabled_sources(merchant_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(MerchantDetailResponse {
        merchant: merchant_dto(merchant),
        sources: sources
            .into_iter()
            .map(|source| SourceOptionDto {
                id: source.id,
                label: source.label,
            })
            .collect(),
    }))
}

fn offer_dto(offer: OfferOption) -> OfferDto {
    OfferDto {
        id: offer.id,
        name: offer.name,
        url: offer.canonical_url,
        stock_state: offer.stock_state,
        stock_quantity: offer.stock_quantity,
        last_verified_at: offer.last_verified_at,
    }
}

async fn api_source(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path(source_id): Path<i64>,
) -> Result<Json<SourceDetailResponse>, ApiError> {
    require_registered_user(&headers, &state).await?;
    let source = state
        .accounts
        .store()
        .enabled_source_detail(source_id)
        .await
        .map_err(ApiError::internal)?
        .ok_or(ApiError::NotFound)?;
    let offers = state
        .accounts
        .store()
        .list_offers_for_source(source_id)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(SourceDetailResponse {
        source: SourceInfoDto {
            id: source.id,
            merchant_id: source.merchant_id,
            merchant_name: source.merchant_name,
            label: source.label,
            health: source.health,
            last_success_at: source.last_success_at,
        },
        offers: offers
            .into_iter()
            .filter(|offer| offer.active)
            .map(offer_dto)
            .collect(),
    }))
}

async fn api_list_subscriptions(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<SubscriptionDto>>, ApiError> {
    let identity = require_registered_user(&headers, &state).await?;
    let subscriptions = state.accounts.list_subscriptions(identity.user_id).await?;
    Ok(Json(
        subscriptions
            .into_iter()
            .map(|item| SubscriptionDto {
                id: item.id,
                enabled: item.enabled,
                target_kind: item.target_kind,
                target_id: item.target_id,
                title: item.target_title,
                available: item.available,
            })
            .collect(),
    ))
}

fn parse_target(kind: &str, id: i64) -> Result<SubscriptionTarget, ApiError> {
    if id <= 0 {
        return Err(ApiError::BadRequest(
            "target_id must be positive".to_owned(),
        ));
    }
    match kind {
        "merchant" => Ok(SubscriptionTarget::Merchant(id)),
        "source" | "category" => Ok(SubscriptionTarget::Source(id)),
        "offer" => Ok(SubscriptionTarget::Offer(id)),
        _ => Err(ApiError::BadRequest("unknown target_kind".to_owned())),
    }
}

async fn api_create_subscription(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(payload): Json<CreateSubscriptionRequest>,
) -> Result<Json<IdResponse>, ApiError> {
    let identity = require_registered_user(&headers, &state).await?;
    let target = parse_target(&payload.target_kind, payload.target_id)?;
    let id = state
        .accounts
        .subscribe(identity.user_id, target, Utc::now())
        .await?;
    Ok(Json(IdResponse { id }))
}

async fn api_update_subscription(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path(subscription_id): Path<i64>,
    Json(payload): Json<UpdateSubscriptionRequest>,
) -> Result<StatusCode, ApiError> {
    let identity = require_registered_user(&headers, &state).await?;
    if subscription_id <= 0 {
        return Err(ApiError::BadRequest("invalid subscription id".to_owned()));
    }
    state
        .accounts
        .set_subscription_enabled(
            identity.user_id,
            subscription_id,
            payload.enabled,
            Utc::now(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_delete_subscription(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Path(subscription_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let identity = require_registered_user(&headers, &state).await?;
    if subscription_id <= 0 {
        return Err(ApiError::BadRequest("invalid subscription id".to_owned()));
    }
    state
        .accounts
        .delete_subscription(identity.user_id, subscription_id, Utc::now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request},
    };
    use hmac::{Hmac, Mac};
    use serde_json::{Value, json};
    use sha2::Sha256;
    use sqlx::PgPool;
    use tower::ServiceExt;

    use super::*;

    const TEST_TOKEN: &str = "123456:WEB_TEST_TOKEN_abcdefghijklmnop";

    fn signed_init_data(token: &str, user_id: i64, first_name: &str, auth_date: i64) -> String {
        let mut fields = BTreeMap::new();
        fields.insert("auth_date".to_owned(), auth_date.to_string());
        fields.insert("query_id".to_owned(), "AAHdF6IQAAAAAN0XohDhrOrc".to_owned());
        fields.insert("signature".to_owned(), "test-signature".to_owned());
        fields.insert(
            "user".to_owned(),
            json!({
                "id": user_id,
                "first_name": first_name,
                "username": "tester",
                "language_code": "zh"
            })
            .to_string(),
        );

        let data_check_string = fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut secret_mac = Hmac::<Sha256>::new_from_slice(b"WebAppData").unwrap();
        secret_mac.update(token.as_bytes());
        let secret = secret_mac.finalize().into_bytes();
        let mut payload_mac = Hmac::<Sha256>::new_from_slice(&secret).unwrap();
        payload_mac.update(data_check_string.as_bytes());
        let hash = hex::encode(payload_mac.finalize().into_bytes());

        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &fields {
            serializer.append_pair(key, value);
        }
        format!("{}&hash={hash}", serializer.finish())
    }

    fn test_state(pool: PgPool) -> Arc<WebState> {
        let store = Store::new(pool);
        let config = Config::for_tests("postgres://unused/test");
        Arc::new(WebState {
            accounts: AccountsService::new(store, &config),
            bot_token: TEST_TOKEN.to_owned(),
            init_data_max_age_seconds: 3_600,
        })
    }

    fn request(
        method: Method,
        uri: &str,
        init_data: Option<&str>,
        body: Option<Value>,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(init_data) = init_data {
            builder = builder.header(INIT_DATA_HEADER, init_data);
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

    async fn seed_catalog(pool: &PgPool) -> (i64, i64) {
        let now = Utc::now();
        let merchant_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO merchants (slug, name, adapter_key)
            VALUES ('ownership-demo', 'Ownership Demo', 'whmcs')
            RETURNING id
            "#,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let source_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO sources (merchant_id, url, label)
            VALUES ($1, 'https://merchant.example/store', 'Main')
            RETURNING id
            "#,
        )
        .bind(merchant_id)
        .fetch_one(pool)
        .await
        .unwrap();
        let offer_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO offers (
                merchant_id, external_id, authoritative_source_id,
                canonical_url, name
            )
            VALUES ($1, 'sku-1', $2, 'https://merchant.example/store/sku-1', 'VPS One')
            RETURNING id
            "#,
        )
        .bind(merchant_id)
        .bind(source_id)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO offer_state (
                offer_id, stock_state, state_version, last_verified_at, state_changed_at
            )
            VALUES ($1, 'in_stock', 1, $2, $2)
            "#,
        )
        .bind(offer_id)
        .bind(now)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO source_offers (source_id, offer_id, merchant_id, visible)
            VALUES ($1, $2, $3, TRUE)
            "#,
        )
        .bind(source_id)
        .bind(offer_id)
        .bind(merchant_id)
        .execute(pool)
        .await
        .unwrap();
        (merchant_id, source_id)
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn mini_app_api_enforces_ownership_idempotency_and_target_rules(pool: PgPool) {
        let store = Store::new(pool.clone());
        let now = Utc::now();
        for user_id in [9_101_i64, 9_102] {
            store
                .ensure_user(user_id, user_id, Some("synthetic"), Some("en"), now)
                .await
                .unwrap();
        }
        let (merchant_id, source_id) = seed_catalog(&pool).await;
        let app = build_router(test_state(pool.clone()));
        let owner = signed_init_data(TEST_TOKEN, 9_101, "Owner", now.timestamp());
        let other = signed_init_data(TEST_TOKEN, 9_102, "Other", now.timestamp());

        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(&owner),
                Some(json!({"target_kind": "merchant", "target_id": merchant_id})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let merchant_subscription = response_json(response).await["id"]
            .as_i64()
            .expect("merchant subscription id");

        // Repeating the same subscription request is idempotent.
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(&owner),
                Some(json!({"target_kind": "merchant", "target_id": merchant_id})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["id"], merchant_subscription);

        // `category` is accepted as an alias for a source subscription.
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(&owner),
                Some(json!({"target_kind": "category", "target_id": source_id})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let source_subscription = response_json(response).await["id"]
            .as_i64()
            .expect("source subscription id");
        assert_ne!(source_subscription, merchant_subscription);

        // Another registered user must not be able to change or delete the
        // owner's subscription, and the owner's row must remain untouched.
        for (method, body) in [
            (Method::PATCH, Some(json!({"enabled": false}))),
            (Method::DELETE, None),
        ] {
            let response = app
                .clone()
                .oneshot(request(
                    method,
                    &format!("/api/subscriptions/{merchant_subscription}"),
                    Some(&other),
                    body,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response_json(response).await["code"], "not_found");
        }
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/subscriptions",
                Some(&owner),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store"),
            "authenticated API responses must not be cached"
        );
        let subscriptions = response_json(response).await;
        assert_eq!(subscriptions.as_array().unwrap().len(), 2);
        assert_eq!(subscriptions[0]["id"], merchant_subscription);
        assert_eq!(subscriptions[0]["enabled"], true);
        assert_eq!(subscriptions[1]["id"], source_subscription);
        assert_eq!(subscriptions[1]["target_kind"], "source");
        assert_eq!(subscriptions[1]["target_id"], source_id);

        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(&owner),
                Some(json!({"target_kind": "merchant", "target_id": 999_999})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Disabled targets are unavailable even when the owner already has a
        // subscription row for them.
        sqlx::query("UPDATE merchants SET enabled = FALSE WHERE id = $1")
            .bind(merchant_id)
            .execute(&pool)
            .await
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(&owner),
                Some(json!({"target_kind": "merchant", "target_id": merchant_id})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(request(Method::GET, "/healthz", None, None))
            .await
            .unwrap();
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store")
        );

        // `/readyz` must surface database unavailability as 503, not as a
        // healthy liveness response.
        pool.close().await;
        let response = app
            .oneshot(request(Method::GET, "/readyz", None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response_json(response).await["status"], "unavailable");
    }

    #[sqlx::test(migrations = "../tgmo-core/migrations")]
    async fn mini_app_api_authenticates_and_manages_user_subscriptions(pool: PgPool) {
        let store = Store::new(pool.clone());
        let now = Utc::now();
        let user_id = 42_i64;
        store
            .ensure_user(user_id, user_id, Some("tester"), Some("zh"), now)
            .await
            .unwrap();
        // Opening the Mini App is not `/start`; it must not make a previously
        // unreachable bot look reachable again.
        sqlx::query("UPDATE users SET dm_reachable = FALSE WHERE telegram_user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();

        let merchant_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO merchants (slug, name, adapter_key)
            VALUES ('demo', 'Demo Store', 'whmcs')
            RETURNING id
            "#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let source_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO sources (merchant_id, url, label)
            VALUES ($1, 'https://merchant.example/store', 'Main')
            RETURNING id
            "#,
        )
        .bind(merchant_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let offer_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO offers (
                merchant_id, external_id, authoritative_source_id,
                canonical_url, name
            )
            VALUES (
                $1, 'sku-1', $2, 'https://merchant.example/store/sku-1', 'VPS One'
            )
            RETURNING id
            "#,
        )
        .bind(merchant_id)
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO offer_state (
                offer_id, stock_state, state_version, last_verified_at,
                state_changed_at
            )
            VALUES ($1, 'in_stock', 1, $2, $2)
            "#,
        )
        .bind(offer_id)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO source_offers (source_id, offer_id, merchant_id, visible)
            VALUES ($1, $2, $3, TRUE)
            "#,
        )
        .bind(source_id)
        .bind(offer_id)
        .bind(merchant_id)
        .execute(&pool)
        .await
        .unwrap();

        let app = build_router(test_state(pool.clone()));
        let init_data = signed_init_data(TEST_TOKEN, user_id, "Tester", Utc::now().timestamp());
        let user_init_data = init_data.as_str();

        let response = app
            .clone()
            .oneshot(request(Method::GET, "/api/me", None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        for (path, expected) in [("/healthz", "ok"), ("/readyz", "ready")] {
            let response = app
                .clone()
                .oneshot(request(Method::GET, path, None, None))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response_json(response).await["status"], expected);
        }

        let wrong_token = signed_init_data(
            "123456:OTHER_TEST_TOKEN_abcdefghijklmnop",
            user_id,
            "Tester",
            Utc::now().timestamp(),
        );
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/me",
                Some(wrong_token.as_str()),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let expired = signed_init_data(
            TEST_TOKEN,
            user_id,
            "Tester",
            Utc::now().timestamp() - 7_200,
        );
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/me",
                Some(expired.as_str()),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(request(Method::GET, "/api/me", Some(user_init_data), None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["registered"], true);
        assert_eq!(body["user_id"], user_id);
        assert_eq!(body["first_name"], "Tester");
        assert_eq!(body["is_admin"], false);
        let reachable: bool =
            sqlx::query_scalar("SELECT dm_reachable FROM users WHERE telegram_user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!reachable, "Mini App must not restore bot reachability");

        let unregistered = signed_init_data(TEST_TOKEN, 99, "New User", Utc::now().timestamp());
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/me",
                Some(unregistered.as_str()),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["registered"], false);
        let unregistered_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM users WHERE telegram_user_id = 99")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(unregistered_rows, 0);
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/catalog/merchants",
                Some(unregistered.as_str()),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response_json(response).await["code"], "not_registered");

        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/catalog/merchants",
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let merchants = response_json(response).await;
        assert_eq!(merchants[0]["name"], "Demo Store");

        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                &format!("/api/catalog/merchants/{merchant_id}"),
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let detail = response_json(response).await;
        assert_eq!(detail["merchant"]["id"], merchant_id);
        assert_eq!(detail["sources"][0]["id"], source_id);
        assert_eq!(detail["sources"][0]["label"], "Main");

        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                &format!("/api/catalog/sources/{source_id}"),
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let detail = response_json(response).await;
        assert_eq!(detail["source"]["label"], "Main");
        assert_eq!(detail["offers"][0]["name"], "VPS One");
        assert_eq!(detail["offers"][0]["stock_state"], "in_stock");
        assert_eq!(detail["offers"][0]["stock_quantity"], Value::Null);

        let response = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/api/subscriptions",
                Some(user_init_data),
                Some(json!({"target_kind": "merchant", "target_id": merchant_id})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let subscription_id = response_json(response).await["id"]
            .as_i64()
            .expect("subscription id");

        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/subscriptions",
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let subscriptions = response_json(response).await;
        assert_eq!(subscriptions[0]["id"], subscription_id);
        assert_eq!(subscriptions[0]["target_kind"], "merchant");
        assert_eq!(subscriptions[0]["target_id"], merchant_id);
        assert_eq!(subscriptions[0]["title"], "Demo Store");
        assert_eq!(subscriptions[0]["enabled"], true);
        assert_eq!(subscriptions[0]["available"], true);

        let response = app
            .clone()
            .oneshot(request(
                Method::PATCH,
                &format!("/api/subscriptions/{subscription_id}"),
                Some(user_init_data),
                Some(json!({"enabled": false})),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/subscriptions",
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response_json(response).await[0]["enabled"], false);

        let response = app
            .clone()
            .oneshot(request(
                Method::DELETE,
                &format!("/api/subscriptions/{subscription_id}"),
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/api/subscriptions",
                Some(user_init_data),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(response_json(response).await, json!([]));

        let response = app
            .oneshot(request(Method::GET, "/", None, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key("x-frame-options"));
        let csp = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .expect("CSP header");
        assert!(
            csp.contains("frame-ancestors 'self' https://web.telegram.org"),
            "Telegram Web must be allowed to frame the Mini App: {csp}"
        );
        assert!(
            csp.contains("https://*.telegram.org"),
            "Telegram Web subdomains must be allowed to frame the Mini App: {csp}"
        );
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-cache")
        );
    }
}
