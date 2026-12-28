use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use sqlx::PgPool;
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    adapters::AdapterRegistry,
    channels::{ChannelVerificationError, ChannelVerifier, VerifiedChannel},
    config::Config,
    domain::SubscriptionTarget,
    http::{FetchError, FetchedPage, PageFetcher},
    monitor::Monitor,
    notify::{
        AlertOutcome, DeliveryButton, DeliveryError, DeliveryOutcome, DeliveryWorker,
        MessageSender, SendError,
    },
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
    calls: Mutex<Vec<(i64, String, Option<DeliveryButton>)>>,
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

#[derive(Clone)]
enum FakeChannelReply {
    Ok(String),
    NotChannel,
    MissingRights,
}

struct FakeVerifier {
    replies: Mutex<HashMap<i64, FakeChannelReply>>,
    calls: Mutex<Vec<i64>>,
}

impl FakeVerifier {
    fn new(replies: &[(i64, FakeChannelReply)]) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.iter().cloned().collect()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn set(&self, chat_id: i64, reply: FakeChannelReply) {
        self.replies.lock().unwrap().insert(chat_id, reply);
    }
}

#[async_trait]
impl ChannelVerifier for FakeVerifier {
    async fn verify(&self, chat_id: i64) -> Result<VerifiedChannel, ChannelVerificationError> {
        self.calls.lock().unwrap().push(chat_id);
        match self.replies.lock().unwrap().get(&chat_id).cloned() {
            Some(FakeChannelReply::Ok(title)) => Ok(VerifiedChannel { chat_id, title }),
            Some(FakeChannelReply::NotChannel) => Err(ChannelVerificationError::NotChannel),
            Some(FakeChannelReply::MissingRights) => {
                Err(ChannelVerificationError::MissingPostRights)
            }
            None => Err(ChannelVerificationError::NotFound),
        }
    }
}

#[async_trait]
impl MessageSender for FakeSender {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError> {
        self.send_delivery(chat_id, html, None).await
    }

    async fn send_delivery(
        &self,
        chat_id: i64,
        html: &str,
        button: Option<DeliveryButton>,
    ) -> Result<i64, SendError> {
        self.calls
            .lock()
            .unwrap()
            .push((chat_id, html.to_owned(), button));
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
        vec![ADMIN_ID],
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
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t1)
        .await
        .unwrap();
    let sender = FakeSender::new(vec![Err(SendError::RetryAfter { seconds: 2 }), Ok(7001)]);
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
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
    assert!(next_attempt_at >= first + Duration::seconds(2));
    assert!(
        next_attempt_at <= first + Duration::seconds(2) + Duration::milliseconds(1_500),
        "next attempt must be response time + retry_after + bounded jitter"
    );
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
    assert_eq!(
        calls[0].2.as_ref().map(|button| button.url.as_str()),
        Some("https://merchant.example/store/example/product-9001")
    );
    assert_eq!(
        calls[0].2.as_ref().map(|button| button.label.as_str()),
        Some("查看商品")
    );
    assert!(calls[0].1.contains("不保证下单时仍有货"));
}

#[sqlx::test]
async fn rate_limit_pauses_other_destinations_until_retry_after(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001, 1002]).await;
    let sender = FakeSender::new(vec![Err(SendError::RetryAfter { seconds: 1 }), Ok(7006)]);
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );

    let first = worker.process_one(t1 + Duration::seconds(1)).await.unwrap();
    assert!(matches!(first, DeliveryOutcome::RetryScheduled { .. }));
    assert_eq!(sender.call_count(), 1);

    // The second delivery belongs to a different chat and is already due.
    // A Telegram 429 from one send must still pause the shared send loop
    // until retry_after (plus jitter) has elapsed.
    let started = Instant::now();
    let second = worker
        .process_one(t1 + Duration::seconds(10))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert!(matches!(second, DeliveryOutcome::Sent { .. }));
    assert_eq!(sender.call_count(), 2);
    assert!(
        elapsed >= std::time::Duration::from_millis(900),
        "second destination was sent after only {elapsed:?}, ignoring the 429 penalty"
    );
}

#[sqlx::test]
async fn pause_during_rate_limit_wait_prevents_the_send(pool: PgPool) {
    let mut config = base_config();
    config.notifier.per_chat_interval_ms = 1_000;
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, &config, t0).await;
    store.ensure_user(1001, 1001, None, None, t0).await.unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0, 0])),
        FakeReply::Page(page_offers(&[1, 1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    let subscription_id = accounts.list_subscriptions(1001).await.unwrap()[0].id;

    let sender = FakeSender::new(vec![Ok(7007), Ok(7008)]);
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let first = worker
        .process_one(restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert!(matches!(first, DeliveryOutcome::Sent { .. }));
    assert_eq!(sender.call_count(), 1);

    let pending_id: i64 = sqlx::query_scalar(
        "SELECT id FROM deliveries WHERE status = 'pending' ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let pause_store = store.clone();
    let pause_config = config.clone();
    let worker_task =
        tokio::spawn(async move { worker.process_one(restock_at + Duration::seconds(2)).await });

    // Wait until the second delivery is claimed (`sending`), then give the
    // worker time to pass its pre-wait checks while it sleeps for the rate
    // limiter. The pause therefore lands between the two checks.
    let mut claimed = false;
    for _ in 0..200 {
        let status: String = sqlx::query_scalar("SELECT status FROM deliveries WHERE id = $1")
            .bind(pending_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if status == "sending" {
            claimed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(claimed, "second delivery was never claimed");
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let pause_accounts = AccountsService::new(pause_store, &pause_config);
    pause_accounts
        .set_subscription_enabled(
            1001,
            subscription_id,
            false,
            restock_at + Duration::seconds(3),
        )
        .await
        .unwrap();

    let outcome = worker_task.await.unwrap().unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Canceled {
            delivery_id: pending_id,
            reason: "subscription_inactive",
        }
    );
    assert_eq!(sender.call_count(), 1);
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
    let mut worker = DeliveryWorker::new(store, sender, config.notifier.clone(), vec![ADMIN_ID]);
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
async fn pausing_subscription_cancels_pending_delivery_immediately(pool: PgPool) {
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
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[0].2, 0);
    assert_eq!(rows[0].3.as_deref(), Some("subscription_inactive"));

    let sender = FakeSender::new(vec![Ok(7003)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let outcome = worker.process_one(t1 + Duration::seconds(1)).await.unwrap();
    assert_eq!(outcome, DeliveryOutcome::Idle);
    assert_eq!(sender.call_count(), 0);
}

#[sqlx::test]
async fn resubscribing_after_pause_does_not_revive_a_canceled_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let accounts = AccountsService::new(store.clone(), &config);
    let subscription = &accounts.list_subscriptions(1001).await.unwrap()[0];

    accounts
        .set_subscription_enabled(1001, subscription.id, false, t1 + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(delivery_rows(&pool).await[0].1, "canceled");
    accounts
        .set_subscription_enabled(1001, subscription.id, true, t1 + Duration::seconds(2))
        .await
        .unwrap();
    assert_eq!(
        delivery_rows(&pool).await[0].1,
        "canceled",
        "resuming a subscription must not resurrect an event canceled by pausing"
    );

    let sender = FakeSender::new(vec![Ok(7004)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    assert_eq!(
        worker.process_one(t1 + Duration::seconds(3)).await.unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 0);
}

#[sqlx::test]
async fn resubscribing_after_delete_does_not_revive_a_canceled_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let accounts = AccountsService::new(store.clone(), &config);
    let subscription = &accounts.list_subscriptions(1001).await.unwrap()[0];
    let source_id: i64 = sqlx::query_scalar("SELECT source_id FROM subscriptions WHERE id = $1")
        .bind(subscription.id)
        .fetch_one(&pool)
        .await
        .unwrap();

    accounts
        .delete_subscription(1001, subscription.id, t1 + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(delivery_rows(&pool).await[0].1, "canceled");
    accounts
        .subscribe(
            1001,
            SubscriptionTarget::Source(source_id),
            t1 + Duration::seconds(2),
        )
        .await
        .unwrap();
    assert_eq!(
        delivery_rows(&pool).await[0].1,
        "canceled",
        "a new subscription must not backfill an event from before the deletion"
    );

    let sender = FakeSender::new(vec![Ok(7005)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    assert_eq!(
        worker.process_one(t1 + Duration::seconds(3)).await.unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 0);
}

#[sqlx::test]
async fn pausing_one_subscription_keeps_delivery_covered_by_another(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let accounts = AccountsService::new(store.clone(), &config);
    let source_subscription = accounts.list_subscriptions(1001).await.unwrap()[0].clone();
    let merchant_id: i64 = sqlx::query_scalar("SELECT merchant_id FROM sources WHERE id = $1")
        .bind(source_subscription.target_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let merchant_subscription = accounts
        .subscribe(
            1001,
            SubscriptionTarget::Merchant(merchant_id),
            t1 + Duration::seconds(1),
        )
        .await
        .unwrap();

    accounts
        .set_subscription_enabled(
            1001,
            source_subscription.id,
            false,
            t1 + Duration::seconds(2),
        )
        .await
        .unwrap();
    assert_eq!(
        delivery_rows(&pool).await[0].1,
        "pending",
        "the enabled merchant subscription still covers the event"
    );

    accounts
        .set_subscription_enabled(
            1001,
            merchant_subscription,
            false,
            t1 + Duration::seconds(3),
        )
        .await
        .unwrap();
    assert_eq!(delivery_rows(&pool).await[0].1, "canceled");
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
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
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
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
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
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );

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
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t1)
        .await
        .unwrap();
    let sender = FakeSender::new(vec![
        Err(SendError::Retryable("network down".to_owned())),
        Err(SendError::Retryable("network still down".to_owned())),
    ]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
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
    let alerts: Vec<(String, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT kind, status, dedupe_key, recipient_chat_id FROM admin_alerts ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].0, "delivery_dead");
    assert_eq!(alerts[0].1, "pending");
    assert!(
        alerts[0]
            .2
            .as_deref()
            .is_some_and(|key| key.starts_with("dead:user_dm:send_failed:"))
    );
    assert_eq!(alerts[0].3, ADMIN_ID);
}

#[sqlx::test]
async fn delete_me_removes_user_subscriptions_and_pending_deliveries(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    restock_ready(&pool, &config, &[1001]).await;
    store
        .enqueue_admin_alert(&[1001], "delete_me_test", None, "delete this", now())
        .await
        .unwrap();
    let accounts = AccountsService::new(store.clone(), &config);
    assert!(accounts.delete_user(1001).await.unwrap());
    for table in ["users", "subscriptions", "deliveries", "admin_alerts"] {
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
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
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
async fn instance_advisory_locks_are_exclusive_and_release_with_the_connection(pool: PgPool) {
    let store = Store::new(pool);
    let first = store
        .try_acquire_advisory_lock(0x5447_4d4f_0000_0001)
        .await
        .unwrap()
        .expect("first instance should acquire the lock");
    assert!(
        store
            .try_acquire_advisory_lock(0x5447_4d4f_0000_0001)
            .await
            .unwrap()
            .is_none(),
        "a second instance must not acquire the same lock"
    );
    first.release().await.unwrap();
    assert!(
        store
            .try_acquire_advisory_lock(0x5447_4d4f_0000_0001)
            .await
            .unwrap()
            .is_some(),
        "releasing the guard must release the lock"
    );
}

#[sqlx::test]
async fn migration_status_reports_all_embedded_migrations_applied(pool: PgPool) {
    let status = Store::new(pool).migration_status().await.unwrap();
    assert!(status.failed.is_empty());
    assert_eq!(status.applied, status.available);
    assert!(status.available.contains(&20261227000003));
    assert!(status.available.contains(&20261228000001));
}

#[sqlx::test]
async fn admin_web_login_tokens_are_hashed_single_use_and_sessions_are_revocable(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let accounts = AccountsService::new(store, &config);
    let t0 = now();

    let denied = accounts
        .admin_create_web_login(1001, 300, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::Unauthorized));
    let bad_ttl = accounts
        .admin_create_web_login(ADMIN_ID, 59, t0)
        .await
        .unwrap_err();
    assert!(matches!(bad_ttl, ServiceError::InvalidInput(_)));

    let token = accounts
        .admin_create_web_login(ADMIN_ID, 300, t0)
        .await
        .unwrap();
    assert_eq!(token.len(), 64);
    let (token_hash, used_at): (Vec<u8>, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT token_hash, used_at FROM admin_login_tokens")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(token_hash.len(), 32);
    assert_ne!(token_hash, token.as_bytes());
    assert!(used_at.is_none());

    let session = accounts
        .admin_exchange_web_login(&token, 3_600, 5, t0)
        .await
        .unwrap()
        .expect("first exchange must succeed");
    assert_eq!(session.admin_user_id, ADMIN_ID);
    assert!(
        accounts
            .admin_exchange_web_login(&token, 3_600, 5, t0)
            .await
            .unwrap()
            .is_none(),
        "a login token must not be reusable"
    );
    let session_hash: Vec<u8> =
        sqlx::query_scalar("SELECT session_hash FROM admin_sessions LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(session_hash.len(), 32);
    assert_ne!(session_hash, session.session_token.as_bytes());
    let restored = accounts
        .admin_restore_web_session(&session.session_token, t0)
        .await
        .unwrap()
        .expect("active session must be restorable");
    assert_eq!(restored.admin_user_id, ADMIN_ID);
    assert_eq!(restored.csrf_token, session.csrf_token);

    let removed_admin_config = Config::for_tests("postgres://unused/test");
    let without_admin = AccountsService::new(Store::new(pool.clone()), &removed_admin_config);
    assert!(
        without_admin
            .admin_restore_web_session(&session.session_token, t0)
            .await
            .unwrap()
            .is_none(),
        "a session must be rejected after the admin ID is removed"
    );
    assert!(
        accounts
            .admin_restore_web_session(&session.session_token, t0)
            .await
            .unwrap()
            .is_none(),
        "rejecting a removed admin must revoke the stored session"
    );

    let second_token = accounts
        .admin_create_web_login(ADMIN_ID, 300, t0)
        .await
        .unwrap();
    let second = accounts
        .admin_exchange_web_login(&second_token, 3_600, 5, t0)
        .await
        .unwrap()
        .expect("second exchange must succeed");
    accounts
        .admin_revoke_web_session(&second.session_token)
        .await
        .unwrap();
    assert!(
        accounts
            .admin_restore_web_session(&second.session_token, t0)
            .await
            .unwrap()
            .is_none(),
        "logout must revoke the session"
    );

    let expired_token = accounts
        .admin_create_web_login(ADMIN_ID, 60, t0)
        .await
        .unwrap();
    assert!(
        accounts
            .admin_exchange_web_login(&expired_token, 3_600, 5, t0 + Duration::seconds(61))
            .await
            .unwrap()
            .is_none(),
        "an expired login token must be rejected"
    );
}

#[sqlx::test]
async fn admin_web_enforces_session_limit_and_can_revoke_all_sessions(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let accounts = AccountsService::new(store, &config);
    let t0 = now();
    let mut session_tokens = Vec::new();
    for second in 0..4_i64 {
        let token = accounts
            .admin_create_web_login(ADMIN_ID, 300, t0 + Duration::seconds(second))
            .await
            .unwrap();
        let session = accounts
            .admin_exchange_web_login(&token, 3_600, 2, t0 + Duration::seconds(second))
            .await
            .unwrap()
            .unwrap();
        session_tokens.push(session.session_token);
    }
    assert!(
        accounts
            .admin_restore_web_session(&session_tokens[0], t0 + Duration::seconds(4))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accounts
            .admin_restore_web_session(&session_tokens[1], t0 + Duration::seconds(4))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        accounts
            .admin_restore_web_session(&session_tokens[2], t0 + Duration::seconds(4))
            .await
            .unwrap()
            .is_some()
    );
    let revoked = accounts
        .admin_revoke_all_web_sessions(ADMIN_ID, t0 + Duration::seconds(5))
        .await
        .unwrap();
    assert_eq!(revoked, 2);
    assert!(
        accounts
            .admin_restore_web_session(&session_tokens[3], t0 + Duration::seconds(6))
            .await
            .unwrap()
            .is_none()
    );
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action = 'admin.sessions.revoke_all'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit_count, 1);
}

#[sqlx::test]
async fn admin_adds_and_manages_multiple_sources_with_audit(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, first_source) = add_merchant_and_source(&store, &config, t0).await;
    let second_url = "https://merchant.example/store/second";
    let third_url = "https://merchant.example/store/third";
    let summaries = accounts.admin_source_health(ADMIN_ID).await.unwrap();
    assert_eq!(summaries[0].url, PAGE_URL);

    let denied = accounts
        .admin_add_source(1001, "merchant", second_url, None, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::Unauthorized));

    let second_source = accounts
        .admin_add_source(
            ADMIN_ID,
            "merchant",
            second_url,
            Some("Second list"),
            t0 + Duration::seconds(1),
        )
        .await
        .unwrap();
    assert_ne!(second_source, first_source);
    let sources = accounts.admin_source_health(ADMIN_ID).await.unwrap();
    assert_eq!(sources.len(), 2);
    let second = sources
        .iter()
        .find(|source| source.id == second_source)
        .unwrap();
    assert_eq!(second.label, "Second list");
    assert_eq!(second.interval_seconds, 60);
    assert_eq!(second.jitter_seconds, 0);
    assert!(second.enabled);

    let duplicate = accounts
        .admin_add_source(
            ADMIN_ID,
            "merchant",
            second_url,
            None,
            t0 + Duration::seconds(2),
        )
        .await
        .unwrap_err();
    assert!(matches!(duplicate, ServiceError::AlreadyExists(_)));
    let missing = accounts
        .admin_add_source(
            ADMIN_ID,
            "missing",
            "https://merchant.example/store/missing",
            None,
            t0 + Duration::seconds(2),
        )
        .await
        .unwrap_err();
    assert!(matches!(missing, ServiceError::NotFound(_)));
    let long_label = "x".repeat(201);
    let rejected = accounts
        .admin_add_source(
            ADMIN_ID,
            "merchant",
            "https://merchant.example/store/long-label",
            Some(&long_label),
            t0 + Duration::seconds(2),
        )
        .await
        .unwrap_err();
    assert!(matches!(rejected, ServiceError::InvalidInput(_)));

    accounts
        .admin_set_source_enabled(ADMIN_ID, second_source, false, t0 + Duration::seconds(3))
        .await
        .unwrap();
    accounts
        .admin_set_source_interval(ADMIN_ID, second_source, 120, t0 + Duration::seconds(4))
        .await
        .unwrap();
    let (enabled, interval, jitter): (bool, i32, i32) = sqlx::query_as(
        "SELECT enabled, interval_seconds, jitter_seconds FROM sources WHERE id = $1",
    )
    .bind(second_source)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((enabled, interval, jitter), (false, 120, 0));
    for interval in [0, 86_401] {
        let rejected = accounts
            .admin_set_source_interval(ADMIN_ID, second_source, interval, t0)
            .await
            .unwrap_err();
        assert!(matches!(rejected, ServiceError::InvalidInput(_)));
    }

    sqlx::query("UPDATE sources SET locked_until = $2 WHERE id = $1")
        .bind(second_source)
        .bind(t0 + Duration::seconds(120))
        .execute(&pool)
        .await
        .unwrap();
    let busy = accounts
        .admin_set_source_url(
            ADMIN_ID,
            second_source,
            third_url,
            t0 + Duration::seconds(10),
        )
        .await
        .unwrap_err();
    assert!(matches!(busy, ServiceError::InvalidInput(_)));
    sqlx::query("UPDATE sources SET locked_until = NULL WHERE id = $1")
        .bind(second_source)
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("UPDATE sources SET health = 'degraded' WHERE id = $1")
        .bind(second_source)
        .execute(&pool)
        .await
        .unwrap();
    accounts
        .admin_set_source_url(
            ADMIN_ID,
            second_source,
            third_url,
            t0 + Duration::seconds(11),
        )
        .await
        .unwrap();
    let (url, health): (String, String) =
        sqlx::query_as("SELECT url, health FROM sources WHERE id = $1")
            .bind(second_source)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(url, third_url);
    assert_eq!(health, "unknown");
    let conflict = accounts
        .admin_set_source_url(
            ADMIN_ID,
            second_source,
            "https://merchant.example/store/category",
            t0 + Duration::seconds(12),
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict, ServiceError::AlreadyExists(_)));

    accounts
        .admin_delete_source(ADMIN_ID, second_source, t0 + Duration::seconds(13))
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM sources")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 1);
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM admin_audit WHERE action LIKE 'source.%' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for expected in [
        "source.add",
        "source.disable",
        "source.interval",
        "source.url",
        "source.remove",
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "{expected}"
        );
    }
}

#[sqlx::test]
async fn admin_deletes_source_and_merchant_cascades_with_lease_guards(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (accounts, source_id) = add_merchant_and_source(&store, &config, t0).await;
    store.ensure_user(1001, 1001, None, None, t0).await.unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    sqlx::query("UPDATE sources SET locked_until = $2 WHERE id = $1")
        .bind(source_id)
        .bind(t0 + Duration::seconds(60))
        .execute(&pool)
        .await
        .unwrap();
    let busy = accounts
        .admin_delete_source(ADMIN_ID, source_id, t0 + Duration::seconds(1))
        .await
        .unwrap_err();
    assert!(matches!(busy, ServiceError::InvalidInput(_)));
    sqlx::query("UPDATE sources SET locked_until = NULL WHERE id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .unwrap();
    accounts
        .admin_delete_source(ADMIN_ID, source_id, t0 + Duration::seconds(2))
        .await
        .unwrap();
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM sources), (SELECT count(*) FROM subscriptions)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        counts,
        (0, 0),
        "deleting a source cascades its subscriptions"
    );

    let merchant_id = accounts
        .admin_add_whmcs(
            ADMIN_ID,
            "delete-me",
            "Delete Me",
            "https://merchant.example/store/delete-me",
            None,
            t0 + Duration::seconds(3),
        )
        .await
        .unwrap();
    let source_id: i64 = sqlx::query_scalar("SELECT id FROM sources WHERE merchant_id = $1")
        .bind(merchant_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Merchant(merchant_id), t0)
        .await
        .unwrap();
    sqlx::query("UPDATE sources SET locked_until = $2 WHERE id = $1")
        .bind(source_id)
        .bind(t0 + Duration::seconds(120))
        .execute(&pool)
        .await
        .unwrap();
    let busy = accounts
        .admin_delete_merchant(ADMIN_ID, "delete-me", t0 + Duration::seconds(4))
        .await
        .unwrap_err();
    assert!(matches!(busy, ServiceError::InvalidInput(_)));
    sqlx::query("UPDATE sources SET locked_until = NULL WHERE id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .unwrap();
    accounts
        .admin_delete_merchant(ADMIN_ID, "delete-me", t0 + Duration::seconds(5))
        .await
        .unwrap();
    let remaining: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM merchants), (SELECT count(*) FROM sources), (SELECT count(*) FROM subscriptions)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        remaining,
        (1, 0, 0),
        "the unrelated merchant remains while the deleted merchant and its subscriptions are gone"
    );
    let remaining_slug: String = sqlx::query_scalar("SELECT slug FROM merchants")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining_slug, "merchant");
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM admin_audit ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(actions.iter().any(|action| action == "source.remove"));
    assert!(actions.iter().any(|action| action == "merchant.remove"));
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
        .delete_subscription(1002, subscription_id, t0)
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

#[sqlx::test]
async fn channel_binding_requires_verified_permissions_and_admin_rights(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let merchant_id: i64 = sqlx::query_scalar("SELECT merchant_id FROM sources WHERE id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let verifier = FakeVerifier::new(&[
        (-1001, FakeChannelReply::Ok("Channel One".to_owned())),
        (-1002, FakeChannelReply::MissingRights),
        (-1003, FakeChannelReply::NotChannel),
    ]);
    let accounts =
        AccountsService::new(store.clone(), &config).with_channel_verifier(verifier.clone());

    let denied = accounts
        .admin_bind_channel(1001, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::Unauthorized));
    assert!(verifier.calls.lock().unwrap().is_empty());
    let denied_enable = accounts
        .admin_enable_channel(1001, -1001, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied_enable, ServiceError::Unauthorized));

    let invalid_positive = accounts
        .admin_bind_channel(ADMIN_ID, 1234, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap_err();
    assert!(matches!(invalid_positive, ServiceError::InvalidInput(_)));
    for (chat_id, expected) in [(-1002, "rights"), (-1003, "channel")] {
        let error = accounts
            .admin_bind_channel(ADMIN_ID, chat_id, SubscriptionTarget::Source(source_id), t0)
            .await
            .unwrap_err();
        assert!(matches!(error, ServiceError::InvalidInput(_)), "{expected}");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM channels")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "failed verification must not create a channel");

    let first_binding = accounts
        .admin_bind_channel(ADMIN_ID, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    let same_binding = accounts
        .admin_bind_channel(ADMIN_ID, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    assert_eq!(first_binding, same_binding);
    let second_binding = accounts
        .admin_bind_channel(
            ADMIN_ID,
            -1001,
            SubscriptionTarget::Merchant(merchant_id),
            t0,
        )
        .await
        .unwrap();
    assert_ne!(first_binding, second_binding);

    let channel: (String, bool, bool) = sqlx::query_as(
        "SELECT title, enabled, permission_ok FROM channels WHERE telegram_chat_id = -1001",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(channel, ("Channel One".to_owned(), true, true));

    let denied_list = accounts.admin_list_channels(1001).await.unwrap_err();
    assert!(matches!(denied_list, ServiceError::Unauthorized));
    let bindings = accounts.admin_list_channels(ADMIN_ID).await.unwrap();
    assert_eq!(bindings.len(), 2);
    assert!(
        bindings
            .iter()
            .all(|binding| binding.channel_chat_id == -1001)
    );
    assert!(
        bindings
            .iter()
            .any(|binding| binding.target_kind == "merchant")
    );
    assert!(
        bindings
            .iter()
            .any(|binding| binding.target_kind == "source")
    );

    let denied_unbind = accounts
        .admin_unbind_channel(1001, first_binding, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied_unbind, ServiceError::Unauthorized));
    accounts
        .admin_unbind_channel(ADMIN_ID, first_binding, t0)
        .await
        .unwrap();
    assert_eq!(
        accounts.admin_list_channels(ADMIN_ID).await.unwrap().len(),
        1
    );
    let missing = accounts
        .admin_unbind_channel(ADMIN_ID, first_binding, t0)
        .await
        .unwrap_err();
    assert!(matches!(missing, ServiceError::NotFound(_)));

    let denied_disable = accounts
        .admin_disable_channel(1001, -1001, t0)
        .await
        .unwrap_err();
    assert!(matches!(denied_disable, ServiceError::Unauthorized));
    accounts
        .admin_disable_channel(ADMIN_ID, -1001, t0)
        .await
        .unwrap();
    let channel: (bool, bool) = sqlx::query_as(
        "SELECT enabled, permission_ok FROM channels WHERE telegram_chat_id = -1001",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(channel, (false, true));
    assert!(
        accounts
            .admin_list_channels(ADMIN_ID)
            .await
            .unwrap()
            .iter()
            .all(|binding| !binding.channel_enabled)
    );
    accounts
        .admin_enable_channel(ADMIN_ID, -1001, t0)
        .await
        .unwrap();
    let channel_enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM channels WHERE telegram_chat_id = -1001")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(channel_enabled);
    let missing_disable = accounts
        .admin_disable_channel(ADMIN_ID, -1999, t0)
        .await
        .unwrap_err();
    assert!(matches!(missing_disable, ServiceError::NotFound(_)));
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM admin_audit WHERE action IN ('channel.disable', 'channel.enable') ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(actions.iter().any(|action| action == "channel.disable"));
    assert!(actions.iter().any(|action| action == "channel.enable"));
}

#[sqlx::test]
async fn channel_posts_once_per_event_when_bound_to_multiple_levels(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let merchant_id: i64 = sqlx::query_scalar("SELECT merchant_id FROM sources WHERE id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let verifier = FakeVerifier::new(&[(-1001, FakeChannelReply::Ok("Channel One".to_owned()))]);
    let accounts = AccountsService::new(store.clone(), &config).with_channel_verifier(verifier);
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0])),
        FakeReply::Page(page_offers(&[1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);

    monitor.process_one(t0).await.unwrap();
    let offer_id: i64 = sqlx::query_scalar("SELECT id FROM offers WHERE external_id = '9001'")
        .fetch_one(&pool)
        .await
        .unwrap();
    for target in [
        SubscriptionTarget::Source(source_id),
        SubscriptionTarget::Offer(offer_id),
        SubscriptionTarget::Merchant(merchant_id),
    ] {
        accounts
            .admin_bind_channel(ADMIN_ID, -1001, target, t0)
            .await
            .unwrap();
    }

    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 1, "channel must receive the event only once");
    assert_eq!(rows[0].1, "pending");
    let destinations: Vec<(String, i64)> =
        sqlx::query_as("SELECT destination_kind, destination_chat_id FROM deliveries ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(destinations, vec![("channel".to_owned(), -1001)]);

    let sender = FakeSender::new(vec![Ok(8100)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let outcome = worker
        .process_one(restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Sent {
            delivery_id: rows[0].0,
            message_id: 8100,
        }
    );
    {
        let calls = sender.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, -1001);
        assert!(calls[0].1.contains("补货通知"));
        assert!(calls[0].1.contains("VPS 1"));
    }
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_alerts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(alerts, 0);
}

#[sqlx::test]
async fn channel_unbind_before_send_cancels_pending_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let verifier = FakeVerifier::new(&[(-1001, FakeChannelReply::Ok("Channel One".to_owned()))]);
    let accounts = AccountsService::new(store.clone(), &config).with_channel_verifier(verifier);
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0])),
        FakeReply::Page(page_offers(&[1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    let binding_id = accounts
        .admin_bind_channel(ADMIN_ID, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    assert_eq!(delivery_rows(&pool).await.len(), 1);

    accounts
        .admin_unbind_channel(ADMIN_ID, binding_id, restock_at)
        .await
        .unwrap();
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    assert_eq!(rows[0].3.as_deref(), Some("subscription_inactive"));
    let sender = FakeSender::new(vec![Ok(8110)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let outcome = worker
        .process_one(restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(outcome, DeliveryOutcome::Idle);
    assert_eq!(sender.call_count(), 0);
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "canceled");
    let channel_enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM channels WHERE telegram_chat_id = -1001")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        channel_enabled,
        "unbinding must not disable unrelated channel bindings"
    );
}

#[sqlx::test]
async fn rebinding_channel_after_unbind_does_not_revive_old_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let verifier = FakeVerifier::new(&[(-1001, FakeChannelReply::Ok("Channel One".to_owned()))]);
    let accounts = AccountsService::new(store.clone(), &config).with_channel_verifier(verifier);
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0])),
        FakeReply::Page(page_offers(&[1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    let binding_id = accounts
        .admin_bind_channel(ADMIN_ID, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    assert_eq!(delivery_rows(&pool).await[0].1, "pending");

    accounts
        .admin_unbind_channel(ADMIN_ID, binding_id, restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(delivery_rows(&pool).await[0].1, "canceled");
    accounts
        .admin_bind_channel(
            ADMIN_ID,
            -1001,
            SubscriptionTarget::Source(source_id),
            restock_at + Duration::seconds(2),
        )
        .await
        .unwrap();
    assert_eq!(
        delivery_rows(&pool).await[0].1,
        "canceled",
        "rebinding a channel must not resurrect an event canceled by unbinding"
    );

    let sender = FakeSender::new(vec![Ok(8111)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    assert_eq!(
        worker
            .process_one(restock_at + Duration::seconds(3))
            .await
            .unwrap(),
        DeliveryOutcome::Idle
    );
    assert_eq!(sender.call_count(), 0);
}

#[sqlx::test]
async fn channel_loss_pauses_channel_cancels_pending_and_alerts_admins(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let verifier = FakeVerifier::new(&[(-1001, FakeChannelReply::Ok("Channel One".to_owned()))]);
    let accounts =
        AccountsService::new(store.clone(), &config).with_channel_verifier(verifier.clone());
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_offers(&[0, 0])),
        FakeReply::Page(page_offers(&[1, 1])),
    ]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();
    accounts
        .admin_bind_channel(ADMIN_ID, -1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    assert_eq!(delivery_rows(&pool).await.len(), 2);

    let sender = FakeSender::new(vec![
        Err(SendError::Blocked(
            "bot was kicked from the channel".to_owned(),
        )),
        Ok(8200),
    ]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let outcome = worker
        .process_one(restock_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Dead {
            delivery_id: 1,
            error_kind: "channel_unavailable",
        }
    );
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "dead");
    assert_eq!(rows[0].3.as_deref(), Some("channel_unavailable"));
    assert_eq!(rows[1].1, "canceled");
    assert_eq!(rows[1].3.as_deref(), Some("channel_unavailable"));

    let channel: (bool, bool, Option<String>) = sqlx::query_as(
        "SELECT enabled, permission_ok, last_error_kind FROM channels WHERE telegram_chat_id = -1001",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        channel,
        (false, false, Some("channel_unavailable".to_owned()))
    );
    let alert: (String, String, String, i64) = sqlx::query_as(
        "SELECT kind, status, message, recipient_chat_id FROM admin_alerts ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(alert.0, "channel_unavailable");
    assert_eq!(alert.1, "pending");
    assert!(alert.2.contains("频道发布不可用"));
    assert!(alert.2.contains("-1001"));
    assert_eq!(alert.3, ADMIN_ID);
    let stats = worker.store().queue_stats().await.unwrap();
    assert_eq!(stats.admin_alerts_pending, 1);
    assert_eq!(stats.admin_alerts_sending, 0);
    assert_eq!(stats.admin_alerts_dead, 0);

    let alert_outcome = worker
        .process_admin_alert(restock_at + Duration::seconds(2))
        .await
        .unwrap();
    assert_eq!(
        alert_outcome,
        AlertOutcome::Sent {
            alert_id: 1,
            message_id: 8200,
        }
    );
    {
        let calls = sender.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, ADMIN_ID);
        assert!(calls[1].1.contains("TGMO 管理员告警"));
        assert!(calls[1].1.contains("频道发布不可用"));
    }
    let alert_status: String = sqlx::query_scalar("SELECT status FROM admin_alerts WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(alert_status, "sent");

    verifier.set(-1001, FakeChannelReply::MissingRights);
    let denied = accounts
        .admin_enable_channel(ADMIN_ID, -1001, restock_at + Duration::seconds(3))
        .await
        .unwrap_err();
    assert!(matches!(denied, ServiceError::InvalidInput(_)));
    verifier.set(-1001, FakeChannelReply::Ok("Channel One".to_owned()));
    accounts
        .admin_enable_channel(ADMIN_ID, -1001, restock_at + Duration::seconds(4))
        .await
        .unwrap();
    let enabled: (bool, bool) = sqlx::query_as(
        "SELECT enabled, permission_ok FROM channels WHERE telegram_chat_id = -1001",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(enabled, (true, true));
    let binding_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_subscriptions WHERE channel_chat_id = -1001",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(binding_count, 1);
}

#[sqlx::test]
async fn five_thousand_deliveries_are_queued_rate_limited_canceled_and_retried(pool: PgPool) {
    let mut config = base_config();
    config.notifier.min_interval_ms = 1;
    config.notifier.per_chat_interval_ms = 0;
    config.notifier.max_attempts = 3;
    let store = Store::new(pool.clone());
    let t0 = now();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![FakeReply::Page(page(0)), FakeReply::Page(page(1))]);
    let monitor = monitor(&store, &config, fetcher);
    monitor.process_one(t0).await.unwrap();

    // Five thousand distinct subscribers, inserted as a set to keep setup fast.
    sqlx::query(
        r#"
        INSERT INTO users (telegram_user_id, dm_chat_id)
        SELECT id, id FROM generate_series(100000, 104999) AS id
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO subscriptions (user_id, source_id, enabled)
        SELECT id, $1, TRUE FROM generate_series(100000, 104999) AS id
        "#,
    )
    .bind(source_id)
    .execute(&pool)
    .await
    .unwrap();

    let restock_at = t0 + Duration::seconds(61);
    monitor.process_one(restock_at).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deliveries")
            .fetch_one(&pool)
            .await
            .unwrap(),
        5_000
    );

    // Two users pause after the event was queued; their rows must be canceled.
    sqlx::query(
        r#"
        UPDATE subscriptions
        SET enabled = FALSE
        WHERE user_id IN (100010, 100020)
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let sender = Arc::new(LoadSender {
        retry_chat_id: 100030,
        calls: AtomicUsize::new(0),
        retried: AtomicBool::new(false),
    });
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![],
    );
    let first_pass_at = restock_at + Duration::seconds(1);
    let started = Instant::now();
    let mut sent = 0usize;
    let mut canceled = 0usize;
    let mut retry_scheduled = 0usize;
    let mut retry_at = None;
    let mut retry_delivery_id = None;
    loop {
        match worker.process_one(first_pass_at).await.unwrap() {
            DeliveryOutcome::Idle => break,
            DeliveryOutcome::Sent { .. } => sent += 1,
            DeliveryOutcome::Canceled { .. } => canceled += 1,
            DeliveryOutcome::RetryScheduled {
                delivery_id,
                next_attempt_at,
                ..
            } => {
                retry_scheduled += 1;
                retry_at = Some(next_attempt_at);
                retry_delivery_id = Some(delivery_id);
            }
            DeliveryOutcome::Dead { error_kind, .. } => {
                panic!("unexpected dead delivery in load test: {error_kind}")
            }
        }
    }
    assert_eq!(sent, 4_997);
    assert_eq!(canceled, 2);
    assert_eq!(retry_scheduled, 1);
    assert_eq!(sender.calls.load(Ordering::SeqCst), 4_998);

    let retry_at = retry_at.expect("one delivery should have been rate limited");
    let retried = worker.process_one(retry_at).await.unwrap();
    assert_eq!(
        retried,
        DeliveryOutcome::Sent {
            delivery_id: retry_delivery_id.expect("retry delivery ID"),
            message_id: 100030,
        }
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= std::time::Duration::from_secs(4),
        "1 ms global pacing over 4,999 sends should take at least ~5s, got {elapsed:?}"
    );
    assert_eq!(sender.calls.load(Ordering::SeqCst), 4_999);
    assert_eq!(
        worker.process_one(retry_at).await.unwrap(),
        DeliveryOutcome::Idle
    );

    let status_counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, count(*) FROM deliveries GROUP BY status ORDER BY status")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        status_counts,
        vec![("canceled".to_owned(), 2), ("sent".to_owned(), 4_998),]
    );
    let stats = store.queue_stats().await.unwrap();
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.sending, 0);
    assert_eq!(stats.dead, 0);
}

struct LoadSender {
    retry_chat_id: i64,
    calls: AtomicUsize,
    retried: AtomicBool,
}

#[async_trait]
impl MessageSender for LoadSender {
    async fn send_html(&self, chat_id: i64, _html: &str) -> Result<i64, SendError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if chat_id == self.retry_chat_id && !self.retried.swap(true, Ordering::SeqCst) {
            return Err(SendError::RetryAfter { seconds: 1 });
        }
        Ok(chat_id)
    }
}

#[sqlx::test]
async fn admin_alert_queue_retries_and_escapes_plain_text(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    store
        .enqueue_admin_alert(
            &[ADMIN_ID],
            "test_alert",
            None,
            "Something <unsafe> & raw",
            t0,
        )
        .await
        .unwrap();
    let sender = FakeSender::new(vec![Err(SendError::RetryAfter { seconds: 2 }), Ok(8300)]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );

    let outcome = worker.process_admin_alert(t0).await.unwrap();
    let next_attempt_at = match outcome {
        AlertOutcome::RetryScheduled {
            alert_id,
            error_kind,
            next_attempt_at,
        } => {
            assert_eq!(alert_id, 1);
            assert_eq!(error_kind, "rate_limited");
            assert!(next_attempt_at >= t0 + Duration::seconds(2));
            assert!(
                next_attempt_at <= t0 + Duration::seconds(2) + Duration::milliseconds(1_500),
                "next attempt must be response time + retry_after + bounded jitter"
            );
            next_attempt_at
        }
        other => panic!("unexpected outcome: {other:?}"),
    };
    let state: (String, i32) =
        sqlx::query_as("SELECT status, attempts FROM admin_alerts WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, ("pending".to_owned(), 1));
    assert_eq!(sender.call_count(), 1);

    let outcome = worker.process_admin_alert(next_attempt_at).await.unwrap();
    assert_eq!(
        outcome,
        AlertOutcome::Sent {
            alert_id: 1,
            message_id: 8300,
        }
    );
    assert_eq!(sender.call_count(), 2);
    let status: String = sqlx::query_scalar("SELECT status FROM admin_alerts WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "sent");
    let calls = sender.calls.lock().unwrap();
    assert!(calls[0].1.contains("TGMO 管理员告警"));
    assert!(calls[0].1.contains("Something &lt;unsafe&gt; &amp; raw"));
    assert!(!calls[0].1.contains("<unsafe>"));
}

#[sqlx::test]
async fn authentication_failure_does_not_dead_letter_pending_delivery(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t1 = restock_ready(&pool, &config, &[1001]).await;
    let sender = FakeSender::new(vec![
        Err(SendError::Auth("invalid bot token".to_owned())),
        Ok(7002),
    ]);
    let mut worker = DeliveryWorker::new(
        store,
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    let first = t1 + Duration::seconds(1);

    let error = worker.process_one(first).await.unwrap_err();
    assert!(matches!(error, DeliveryError::Authentication(_)));
    let rows = delivery_rows(&pool).await;
    assert_eq!(rows[0].1, "sending");
    assert_eq!(
        rows[0].2, 0,
        "authentication failure must not consume an attempt"
    );
    assert_eq!(rows[0].3, None);
    assert_eq!(sender.call_count(), 1);

    let retry =
        first + Duration::seconds(config.notifier.lease_seconds as i64) + Duration::seconds(1);
    let outcome = worker.process_one(retry).await.unwrap();
    assert_eq!(
        outcome,
        DeliveryOutcome::Sent {
            delivery_id: 1,
            message_id: 7002,
        }
    );
}

#[sqlx::test]
async fn blocked_admin_alert_cancels_other_alerts_and_marks_admin_unreachable(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    store
        .enqueue_admin_alert(&[ADMIN_ID], "first", None, "First alert", t0)
        .await
        .unwrap();
    store
        .enqueue_admin_alert(&[ADMIN_ID], "second", None, "Second alert", t0)
        .await
        .unwrap();
    let sender = FakeSender::new(vec![Err(SendError::Blocked(
        "bot was blocked by the user".to_owned(),
    ))]);
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );

    let outcome = worker.process_admin_alert(t0).await.unwrap();
    assert_eq!(
        outcome,
        AlertOutcome::Dead {
            alert_id: 1,
            error_kind: "admin_unreachable",
        }
    );
    let alerts: Vec<(i64, String, Option<String>)> =
        sqlx::query_as("SELECT id, status, last_error_kind FROM admin_alerts ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        alerts,
        vec![
            (1, "dead".to_owned(), Some("admin_unreachable".to_owned())),
            (
                2,
                "canceled".to_owned(),
                Some("destination_unreachable".to_owned())
            ),
        ]
    );
    let reachable: bool =
        sqlx::query_scalar("SELECT dm_reachable FROM users WHERE telegram_user_id = $1")
            .bind(ADMIN_ID)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!reachable);
    assert_eq!(
        store
            .enqueue_admin_alert(&[ADMIN_ID], "third", None, "Third alert", t0)
            .await
            .unwrap(),
        0
    );
    assert_eq!(sender.call_count(), 1);

    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0 + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(
        store
            .enqueue_admin_alert(
                &[ADMIN_ID],
                "fourth",
                None,
                "Fourth alert",
                t0 + Duration::seconds(1)
            )
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn alert_for_removed_or_unreachable_admin_is_canceled_before_send(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    store
        .enqueue_admin_alert(&[ADMIN_ID], "first", None, "First alert", t0)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET dm_reachable = FALSE WHERE telegram_user_id = $1")
        .bind(ADMIN_ID)
        .execute(&pool)
        .await
        .unwrap();
    let sender = FakeSender::new(vec![Ok(8400)]);
    let mut worker = DeliveryWorker::new(
        store.clone(),
        sender.clone(),
        config.notifier.clone(),
        vec![ADMIN_ID],
    );
    assert_eq!(
        worker.process_admin_alert(t0).await.unwrap(),
        AlertOutcome::Canceled {
            alert_id: 1,
            reason: "recipient_not_admin",
        }
    );
    assert_eq!(sender.call_count(), 0);

    store
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0 + Duration::seconds(1))
        .await
        .unwrap();
    store
        .enqueue_admin_alert(
            &[ADMIN_ID],
            "second",
            None,
            "Second alert",
            t0 + Duration::seconds(1),
        )
        .await
        .unwrap();
    let mut worker =
        DeliveryWorker::new(store, sender.clone(), config.notifier.clone(), Vec::new());
    assert_eq!(
        worker
            .process_admin_alert(t0 + Duration::seconds(2))
            .await
            .unwrap(),
        AlertOutcome::Canceled {
            alert_id: 2,
            reason: "recipient_not_admin",
        }
    );
    assert_eq!(sender.call_count(), 0);
    let alerts: Vec<(String, i32, Option<String>)> =
        sqlx::query_as("SELECT status, attempts, last_error_kind FROM admin_alerts ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        alerts,
        vec![
            (
                "canceled".to_owned(),
                0,
                Some("recipient_not_admin".to_owned())
            ),
            (
                "canceled".to_owned(),
                0,
                Some("recipient_not_admin".to_owned())
            ),
        ]
    );
}

#[sqlx::test]
async fn retention_prune_removes_only_old_terminal_history(pool: PgPool) {
    let config = base_config();
    let store = Store::new(pool.clone());
    let t0 = now();
    let (_, source_id) = add_merchant_and_source(&store, &config, t0).await;
    let merchant_id: i64 = sqlx::query_scalar("SELECT merchant_id FROM sources WHERE id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let old = t0 - Duration::days(40);
    let recent = t0 - Duration::days(5);

    let offer_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO offers (
            merchant_id, external_id, authoritative_source_id,
            canonical_url, name
        )
        VALUES ($1, 'prune-offer', $2, 'https://merchant.example/prune', 'Prune')
        RETURNING id
        "#,
    )
    .bind(merchant_id)
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let event_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO events (
            offer_id, kind, from_state, to_state, transition_version, occurred_at
        )
        VALUES ($1, 'restock', 'out_of_stock', 'in_stock', 1, $2)
        RETURNING id
        "#,
    )
    .bind(offer_id)
    .bind(old)
    .fetch_one(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO deliveries (
            event_id, destination_kind, destination_chat_id, status, attempts,
            sent_at, telegram_message_id, created_at
        )
        VALUES ($1, 'user_dm', 1001, 'sent', 1, $2, 1001, $2)
        "#,
    )
    .bind(event_id)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO deliveries (
            event_id, destination_kind, destination_chat_id, status, attempts,
            sent_at, telegram_message_id, created_at
        )
        VALUES ($1, 'user_dm', 1002, 'sent', 1, $2, 1002, $2)
        "#,
    )
    .bind(event_id)
    .bind(recent)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO deliveries (
            event_id, destination_kind, destination_chat_id, status,
            last_error_kind, last_error_at, created_at
        )
        VALUES ($1, 'user_dm', 1003, 'canceled', 'superseded', $2, $2)
        "#,
    )
    .bind(event_id)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO deliveries (
            event_id, destination_kind, destination_chat_id, status,
            last_error_kind, last_error_at, created_at
        )
        VALUES ($1, 'user_dm', 1004, 'dead', 'send_failed', $2, $2)
        "#,
    )
    .bind(event_id)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO deliveries (
            event_id, destination_kind, destination_chat_id, status,
            next_attempt_at, created_at
        )
        VALUES ($1, 'user_dm', 1005, 'pending', $2, $2)
        "#,
    )
    .bind(event_id)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO admin_alerts (
            recipient_chat_id, kind, message, status, attempts,
            sent_at, telegram_message_id, created_at
        )
        VALUES (9000, 'old_sent', 'old', 'sent', 1, $1, 2001, $1)
        "#,
    )
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO admin_alerts (
            recipient_chat_id, kind, message, status, attempts,
            sent_at, telegram_message_id, created_at
        )
        VALUES (9000, 'recent_sent', 'recent', 'sent', 1, $1, 2002, $1)
        "#,
    )
    .bind(recent)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO admin_alerts (
            recipient_chat_id, kind, message, status, last_error_kind,
            last_error_at, created_at
        )
        VALUES (9000, 'old_dead', 'old', 'dead', 'send_failed', $1, $1)
        "#,
    )
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        INSERT INTO admin_alerts (
            recipient_chat_id, kind, message, status, next_attempt_at, created_at
        )
        VALUES (9000, 'old_pending', 'pending', 'pending', $1, $1)
        "#,
    )
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO admin_audit (
            admin_user_id, action, target_type, target_id, created_at
        )
        VALUES (9000, 'old.audit', 'test', '1', $1), (9000, 'new.audit', 'test', '2', $2)
        "#,
    )
    .bind(old)
    .bind(recent)
    .execute(&pool)
    .await
    .unwrap();

    let report = store.prune_terminal_records(t0, 30).await.unwrap();
    assert_eq!(report.cutoff, t0 - Duration::days(30));
    assert_eq!(report.deliveries_deleted, 3);
    assert_eq!(report.admin_alerts_deleted, 2);
    assert_eq!(report.admin_audit_deleted, 1);

    let delivery_statuses: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, count(*) FROM deliveries GROUP BY status ORDER BY status")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        delivery_statuses,
        vec![("pending".to_owned(), 1), ("sent".to_owned(), 1)]
    );
    let alert_statuses: Vec<(String, i64)> =
        sqlx::query_as("SELECT status, count(*) FROM admin_alerts GROUP BY status ORDER BY status")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        alert_statuses,
        vec![("pending".to_owned(), 1), ("sent".to_owned(), 1)]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_audit")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}
