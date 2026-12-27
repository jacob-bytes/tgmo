use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use sqlx::PgPool;
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    adapters::AdapterRegistry,
    config::Config,
    domain::SubscriptionTarget,
    http::{FetchError, FetchedPage, PageFetcher},
    monitor::Monitor,
    notify::{DeliveryOutcome, DeliveryWorker, MessageSender, SendError},
    store::Store,
};
use url::Url;

const ADMIN_ID: i64 = 9_000;
const PAGE_URL: &str = "https://merchant.example/store/category";

enum FakeReply {
    Page(FetchedPage),
}

struct FakeFetcher {
    replies: Mutex<VecDeque<FakeReply>>,
}

impl FakeFetcher {
    fn new(replies: Vec<FakeReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
        })
    }
}

#[async_trait]
impl PageFetcher for FakeFetcher {
    async fn fetch(&self, _url: &Url) -> Result<FetchedPage, FetchError> {
        match self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("test did not enqueue enough fake fetch replies")
        {
            FakeReply::Page(page) => Ok(page),
        }
    }
}

struct FakeSender {
    replies: Mutex<VecDeque<Result<i64, SendError>>>,
    calls: Mutex<Vec<(i64, String)>>,
}

impl FakeSender {
    fn new(replies: Vec<Result<i64, SendError>>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl MessageSender for FakeSender {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError> {
        self.calls.lock().unwrap().push((chat_id, html.to_owned()));
        self.replies.lock().unwrap().pop_front().unwrap_or_else(|| {
            Err(SendError::Permanent(
                "fake sender has no replies left".to_owned(),
            ))
        })
    }
}

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0).single().unwrap()
}

fn base_config() -> Config {
    let mut config = Config::for_tests("postgres://unused/test");
    config.admin_user_ids.insert(ADMIN_ID);
    config.fetch.allow_private_hosts = true;
    config.source_defaults.interval_seconds = 60;
    config.source_defaults.jitter_seconds = 0;
    config.source_defaults.confirmations_required = 1;
    config.source_defaults.restock_cooldown_seconds = 300;
    config.notifier.min_interval_ms = 0;
    config.notifier.per_chat_interval_ms = 0;
    config.notifier.lease_seconds = 60;
    config.notifier.max_attempts = 3;
    config.notifier.retry_base_seconds = 1;
    config
}

fn page(quantity: i32) -> FetchedPage {
    page_offers(&[quantity])
}

fn page_offers(quantities: &[i32]) -> FetchedPage {
    let mut cards = String::new();
    for (index, quantity) in quantities.iter().enumerate() {
        let product_id = 9001 + index;
        cards.push_str(&format!(
            r#"
            <article class="tt-single-product" id="product{product_id}">
              <div class="tt-product-name"><h5>VPS {}</h5></div>
              <span class="price">$10.00 USD</span>
              <span class="qty">{quantity} available</span>
              <a href="/store/example/product-{product_id}" class="btn-order-now">Order now</a>
            </article>
            "#,
            index + 1
        ));
    }
    let body = format!("<!doctype html><html><body>{cards}</body></html>");
    FetchedPage {
        final_url: Url::parse(PAGE_URL).unwrap(),
        status: 200,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        body,
    }
}

async fn add_merchant_and_source(
    store: &Store,
    config: &Config,
    at: DateTime<Utc>,
) -> (AccountsService, i64) {
    let accounts = AccountsService::new(store.clone(), config);
    let merchant_id = accounts
        .admin_add_whmcs(ADMIN_ID, "merchant", "Merchant Example", PAGE_URL, None, at)
        .await
        .unwrap();
    let source_id: i64 = sqlx::query_scalar("SELECT id FROM sources WHERE merchant_id = $1")
        .bind(merchant_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    (accounts, source_id)
}

fn monitor(store: &Store, config: &Config, fetcher: Arc<FakeFetcher>) -> Monitor {
    Monitor::new(
        store.clone(),
        fetcher,
        AdapterRegistry::builtin(),
        config.worker.clone(),
    )
}

/// Create one confirmed restock event and one pending delivery per user.
async fn restock_ready(pool: &PgPool, config: &Config, users: &[i64]) -> DateTime<Utc> {
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, config, t0).await;
    let fetcher = FakeFetcher::new(vec![FakeReply::Page(page(0)), FakeReply::Page(page(2))]);
    let monitor = monitor(&store, config, fetcher);
    monitor.process_one(t0).await.unwrap();

    for user_id in users {
        store
            .ensure_user(*user_id, *user_id, None, None, t0)
            .await
            .unwrap();
        accounts
            .subscribe(*user_id, SubscriptionTarget::Source(source_id), t0)
            .await
            .unwrap();
    }

    let t1 = t0 + Duration::seconds(61);
    monitor.process_one(t1).await.unwrap();
    t1
}

async fn delivery_rows(
    pool: &PgPool,
) -> Vec<(
    i64,
    String,
    i32,
    Option<String>,
    Option<i64>,
    Option<DateTime<Utc>>,
)> {
    sqlx::query_as(
        r#"
        SELECT id, status, attempts, last_error_kind, telegram_message_id, locked_until
        FROM deliveries ORDER BY id
        "#,
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test]
async fn rate_limit_is_respected_without_duplicate_logical_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let sender = FakeSender::new(vec![Err(SendError::RetryAfter { seconds: 2 }), Ok(7001)]);
    let mut worker = DeliveryWorker::new(store.clone(), sender.clone(), config.notifier.clone());
    let first = t1 + Duration::seconds(1);

    let outcome = worker.process_one(first).await.unwrap();
    let (delivery_id, next_attempt_at) = match outcome {
        DeliveryOutcome::RetryScheduled {
            delivery_id,
            error_kind,
            next_attempt_at,
        } => {
            assert_eq!(error_kind, "rate_limited");
            (delivery_id, next_attempt_at)
        }
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert_eq!(next_attempt_at, first + Duration::seconds(2));
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, delivery_id);
    assert_eq!(rows[0].1, "pending");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[0].3.as_deref(), Some("rate_limited"));
    assert_eq!(rows[0].5, None);

    // Before the retry deadline the queue is idle and no extra API call occurs.
    assert_eq!(
        worker
            .process_one(first + Duration::seconds(1))
            .await
            .unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 1);

    let outcome = worker.process_one(next_attempt_at).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Sent {
            delivery_id,
            message_id: 7001,
        }
    );
    assert_eq!(sender.call_count(), 2);
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "sent");
    assert_eq!(rows[0].2, 2);
    assert_eq!(rows[0].4, Some(7001));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );

    // The message contains the escaped merchant content and item link.
    let calls = sender.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].1.contains("补货通知"));
    assert!(calls[0].1.contains("Merchant Example"));
    assert!(
        calls[0]
            .1
            .contains("href=\"https://merchant.example/store/example/product-9001\"")
    );
    assert!(calls[0].1.contains("不保证下单时仍有货"));
}

#[sqlx::test]
async fn expired_sending_lease_is_recovered(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let delivery_id: i64 = sqlx::query_scalar("SELECT id FROM deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();

    // Simulate a worker that crashed after claiming the row.
    sqlx::query("UPDATE deliveries SET status = 'sending', locked_until = $1 WHERE id = $2")
        .bind(t1)
        .bind(delivery_id)
        .execute(&pool)
        .await
        .unwrap();

    let sender = FakeSender::new(vec![Ok(7002)]);
    let mut worker = DeliveryWorker::new(store, sender, config.notifier.clone());
    let outcome = worker.process_one(t1 + Duration::seconds(1)).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Sent {
            delivery_id,
            message_id: 7002,
        }
    );
}

#[sqlx::test]
async fn canceled_subscription_is_rechecked_before_send(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let accounts = AccountsService::new(store.clone(), &config);
    let subscription = accounts.list_subscriptions(1001).await.unwrap();
    assert_eq!(subscription.len(), 1);
    accounts
        .set_subscription_enabled(1001, subscription[0].id, false, t1)
        .await
        .unwrap();

    let sender = FakeSender::new(vec![Ok(7003)]);
    let mut worker = DeliveryWorker::new(store, sender.clone(), config.notifier.clone());
    let outcome = worker.process_one(t1 + Duration::seconds(1)).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Canceled {
            delivery_id: 1,
            reason: "subscription_inactive",
        }
    );
    assert_eq!(sender.call_count(), 0);
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[0].2, 0);
    assert_eq!(rows[0].3.as_deref(), Some("subscription_inactive"));
}

#[sqlx::test]
async fn blocked_destination_stops_all_pending_messages_until_start(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0, 0])),
        FakeReply::Page(page_offers(&[1, 1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    store.ensure_user(1001, 1001, None, None, t0).await.unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    let last_poll = t0 + Duration::seconds(61);
    monitor.process_one(last_poll).await.unwrap();
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "pending");
    assert_eq!(rows[1].1, "pending");

    let sender = FakeSender::new(vec![
        Err(SendError::Blocked("bot was blocked".to_owned())),
        Ok(7004),
    ]);
    let mut worker = DeliveryWorker::new(store.clone(), sender.clone(), config.notifier.clone());
    let first = last_poll + Duration::seconds(1);
    let outcome = worker.process_one(first).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Dead {
            delivery_id: 1,
            error_kind: "bot_blocked",
        }
    );
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "dead");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[0].3.as_deref(), Some("bot_blocked"));
    assert_eq!(rows[1].1, "canceled");
    assert_eq!(rows[1].3.as_deref(), Some("destination_unreachable"));
    assert_eq!(sender.call_count(), 1);

    let reachable: bool =
        sqlx::query_scalar("SELECT dm_reachable FROM users WHERE telegram_user_id = 1001")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!reachable);
    assert_eq!(
        worker
            .process_one(first + Duration::seconds(1))
            .await
            .unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 1);

    // /start calls ensure_user, which restores reachability without recreating
    // subscriptions. Deliveries for already-canceled events are not resurrected.
    store
        .ensure_user(1001, 1001, None, None, first + Duration::seconds(2))
        .await
        .unwrap();
    let reachable: bool =
        sqlx::query_scalar("SELECT dm_reachable FROM users WHERE telegram_user_id = 1001")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reachable);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn newer_restock_supersedes_older_pending_delivery_for_same_offer(pool: PgPool) {
    let mut config = base_config();
    config.source_defaults.restock_cooldown_seconds = 0;
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(0)),
        FakeReply::Page(page(1)),
        FakeReply::Page(page(0)),
        FakeReply::Page(page(1)),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    store.ensure_user(1001, 1001, None, None, t0).await.unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    monitor
        .process_one(t0 + Duration::seconds(61))
        .await
        .unwrap();
    monitor
        .process_one(t0 + Duration::seconds(130))
        .await
        .unwrap();
    let second_restock_at = t0 + Duration::seconds(200);
    monitor.process_one(second_restock_at).await.unwrap();

    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[0].3.as_deref(), Some("superseded"));
    assert_eq!(rows[1].1, "pending");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );

    let sender = FakeSender::new(vec![Ok(7010)]);
    let mut worker = DeliveryWorker::new(store, sender.clone(), config.notifier.clone());
    let outcome = worker
        .process_one(second_restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Sent {
            delivery_id: 2,
            message_id: 7010,
        }
    );
    assert_eq!(sender.call_count(), 1, "only the newest restock is sent");
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[1].1, "sent");
}

#[sqlx::test]
async fn stale_pending_delivery_is_canceled_without_calling_telegram(pool: PgPool) {
    let mut config = base_config();
    config.notifier.max_delivery_age_seconds = 60;
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let sender = FakeSender::new(vec![Ok(7020)]);
    let mut worker = DeliveryWorker::new(store, sender.clone(), config.notifier.clone());

    let outcome = worker
        .process_one(t1 + Duration::seconds(62))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Canceled {
            delivery_id: 1,
            reason: "stale_event",
        }
    );
    assert_eq!(sender.call_count(), 0);
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[0].3.as_deref(), Some("stale_event"));
}

#[sqlx::test]
async fn retryable_failures_reach_dead_after_max_attempts(pool: PgPool) {
    let mut config = base_config();
    config.notifier.max_attempts = 2;
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let sender = FakeSender::new(vec![
        Err(SendError::Retryable("network down".to_owned())),
        Err(SendError::Retryable("network still down".to_owned())),
    ]);
    let mut worker = DeliveryWorker::new(store, sender.clone(), config.notifier.clone());
    let first = t1 + Duration::seconds(1);

    let outcome = worker.process_one(first).await.unwrap();
    let next = match outcome {
        DeliveryOutcome::RetryScheduled {
            error_kind,
            next_attempt_at,
            ..
        } => {
            assert_eq!(error_kind, "send_failed");
            next_attempt_at
        }
        other => panic!("unexpected outcome: {other:?}"),
    };
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "pending");
    assert_eq!(rows[0].2, 1);

    let outcome = worker.process_one(next).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Dead {
            delivery_id: 1,
            error_kind: "send_failed",
        }
    );
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "dead");
    assert_eq!(rows[0].2, 2);
    assert_eq!(sender.call_count(), 2);
}

#[sqlx::test]
async fn delete_me_removes_user_subscriptions_and_pending_deliveries(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    restock_ready(&pool, &config, &[1001]).await;
    let accounts = AccountsService::new(store.clone(), &config);
    assert!(accounts.delete_user(1001).await.unwrap());
    for table in ["users", "subscriptions", "deliveries"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} should also be empty");
    }
    // Events have no personal data and remain as inventory history.
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(events, 1);
    assert!(
        !store
            .touch_user(1001, 1001, None, None, now() + Duration::seconds(10))
            .await
            .unwrap(),
        "a non-/start interaction must not recreate a deleted profile"
    );

    let sender = FakeSender::new(vec![Ok(7005)]);
    let mut worker = DeliveryWorker::new(store, sender.clone(), config.notifier.clone());
    assert_eq!(
        worker
            .process_one(now() + Duration::seconds(1_000))
            .await
            .unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 0);
}

#[sqlx::test]
async fn admin_paths_require_authorization_and_private_targets_are_rejected(pool: PgPool) {
    let mut config = base_config();
    config.fetch.allow_private_hosts = false;
    let accounts = AccountsService::new(Store::new(pool.clone()), &config);
    let t0 = now();

    let denied = accounts
        .admin_add_whmcs(1001, "merchant", "Merchant", PAGE_URL, None, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::Unauthorized));
    let denied = accounts.admin_list_merchants(1001).await.unwrap_err();
    assert!(matches!(denied, ServiceError::Unauthorized));

    let rejected = accounts
        .admin_add_whmcs(
            ADMIN_ID,
            "local",
            "Local Target",
            "http://127.0.0.1:9/store",
            None,
            t0,
        )
        .await
        .unwrap_err();
    assert!(matches!(rejected, ServiceError::InvalidInput(_)));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM merchants")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn users_only_modify_their_own_subscriptions_and_disabled_targets_are_unavailable(
    pool: PgPool,
) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, &config, t0).await;
    for user_id in [1001, 1002] {
        store
            .ensure_user(user_id, user_id, None, None, t0)
            .await
            .unwrap();
    }
    let subscription_id = accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    let denied = accounts
        .set_subscription_enabled(1002, subscription_id, false, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::NotFound(_)));
    let denied = accounts
        .delete_subscription(1002, subscription_id)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::NotFound(_)));
    assert!(accounts.list_subscriptions(1002).await.unwrap().is_empty());
    assert_eq!(accounts.list_subscriptions(1001).await.unwrap().len(), 1);
    assert!(accounts.list_subscriptions(1001).await.unwrap()[0].enabled);

    accounts
        .admin_set_merchant_enabled(ADMIN_ID, "merchant", false, t0)
        .await
        .unwrap();
    let merchant_id: i64 = sqlx::query_scalar("SELECT merchant_id FROM sources WHERE id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let unavailable = accounts
        .subscribe(1002, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap_err();
    assert!(matches!(unavailable, ServiceError::NotFound(_)));
    let unavailable = accounts
        .subscribe(1002, SubscriptionTarget::Merchant(merchant_id), t0)
        .await
        .unwrap_err();
    assert!(matches!(unavailable, ServiceError::NotFound(_)));
}
