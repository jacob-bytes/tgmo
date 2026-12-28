use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use sqlx::PgPool;
use tgmo_core::{
    accounts::AccountsService,
    adapters::AdapterRegistry,
    config::Config,
    domain::SubscriptionTarget,
    http::{FetchError, FetchedPage, PageFetcher},
    monitor::{Monitor, ProcessOutcome},
    store::Store,
};
use url::Url;

const ADMIN_ID: i64 = 9_000;
const PAGE_URL: &str = "https://merchant.example/store/category";

enum FakeReply {
    Page(FetchedPage),
    NetworkError,
    Blocked,
}

struct FakeFetcher {
    replies: Mutex<VecDeque<FakeReply>>,
    calls: Mutex<Vec<String>>,
}

impl FakeFetcher {
    fn new(replies: Vec<FakeReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl PageFetcher for FakeFetcher {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        self.calls.lock().unwrap().push(url.to_string());
        match self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("test did not enqueue enough fake fetch replies")
        {
            FakeReply::Page(page) => Ok(page),
            FakeReply::NetworkError => {
                Err(FetchError::Request("simulated network failure".to_owned()))
            }
            FakeReply::Blocked => Err(FetchError::AccessBlocked {
                status: 403,
                challenge: true,
            }),
        }
    }
}

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0).single().unwrap()
}

fn test_config() -> Config {
    let mut config = Config::for_tests("postgres://unused/test");
    config.admin_user_ids.insert(ADMIN_ID);
    config.fetch.allow_private_hosts = true;
    config.source_defaults.interval_seconds = 60;
    config.source_defaults.jitter_seconds = 0;
    config.source_defaults.confirmations_required = 1;
    config.source_defaults.restock_cooldown_seconds = 300;
    config
}

fn page(products: &[(&str, &str, Option<i32>)]) -> FetchedPage {
    let mut cards = String::new();
    for (id, name, quantity) in products {
        let stock = quantity
            .map(|quantity| {
                format!(
                    r#"<span class="qty text-muted small">{quantity} <span>available</span></span>"#
                )
            })
            .unwrap_or_default();
        cards.push_str(&format!(
            r#"
            <article class="tt-single-product" id="product{id}">
              <div class="tt-product-name"><h5>{name}</h5></div>
              <div class="product-pricing"><span class="price">$10.00 USD</span></div>
              <div>{stock}</div>
              <a href="/store/example/product-{id}" class="btn btn-primary btn-order-now">Order now</a>
            </article>
            "#
        ));
    }
    FetchedPage {
        final_url: Url::parse(PAGE_URL).unwrap(),
        status: 200,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        body: format!("<html><body><section>{cards}</section></body></html>"),
    }
}

fn page_with_price(quantity: Option<i32>, price: &str) -> FetchedPage {
    let stock = quantity
        .map(|quantity| {
            format!(
                r#"<span class="qty text-muted small">{quantity} <span>available</span></span>"#
            )
        })
        .unwrap_or_default();
    FetchedPage {
        final_url: Url::parse(PAGE_URL).unwrap(),
        status: 200,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        body: format!(
            r#"
            <html><body>
              <article class="tt-single-product" id="product9001">
                <div class="tt-product-name"><h5>History VPS</h5></div>
                <span class="price">{price}</span>
                {stock}
                <a href="/store/example/history-vps" class="btn-order-now">Order now</a>
              </article>
            </body></html>
            "#
        ),
    }
}

async fn add_merchant(
    pool: &PgPool,
    config: &Config,
    at: DateTime<Utc>,
) -> (AccountsService, i64, i64) {
    let accounts = AccountsService::new(Store::new(pool.clone()), config);
    let merchant_id = accounts
        .admin_add_whmcs(ADMIN_ID, "merchant", "Merchant Example", PAGE_URL, None, at)
        .await
        .unwrap();
    let source_id: i64 = sqlx::query_scalar("SELECT id FROM sources WHERE merchant_id = $1")
        .bind(merchant_id)
        .fetch_one(pool)
        .await
        .unwrap();
    (accounts, merchant_id, source_id)
}

async fn offer_id(pool: &PgPool, external_id: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM offers WHERE external_id = $1")
        .bind(external_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn state(pool: &PgPool, offer_id: i64) -> (String, Option<String>, i32) {
    sqlx::query_as(
        r#"
        SELECT stock_state, pending_confirmation_state, pending_confirmation_count
        FROM offer_state WHERE offer_id = $1
        "#,
    )
    .bind(offer_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn monitor(pool: &PgPool, config: &Config, fetcher: Arc<FakeFetcher>) -> Monitor {
    Monitor::new(
        Store::new(pool.clone()),
        fetcher,
        AdapterRegistry::builtin(),
        config.worker.clone(),
        vec![ADMIN_ID],
    )
}

#[sqlx::test]
async fn baseline_restock_dedup_failure_and_cooldown(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (accounts, merchant_id, source_id) = add_merchant(&pool, &config, t0).await;
    let store = Store::new(pool.clone());

    // The admin path leaves an audit record and starts with no offers/events.
    let audit_count: i64 = sqlx::query_scalar("SELECT count(*) FROM admin_audit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(audit_count, 1);

    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(&[
            ("9001", "VPS One", Some(0)),
            ("9002", "VPS Two", Some(2)),
        ])),
        FakeReply::Page(page(&[
            ("9001", "VPS One", Some(3)),
            ("9002", "VPS Two", Some(2)),
        ])),
        FakeReply::Page(page(&[
            ("9001", "VPS One", Some(4)),
            ("9002", "VPS Two", Some(2)),
        ])),
        FakeReply::NetworkError,
        FakeReply::Page(page(&[
            ("9001", "VPS One", Some(0)),
            ("9002", "VPS Two", Some(2)),
        ])),
        FakeReply::Page(page(&[
            ("9001", "VPS One", Some(1)),
            ("9002", "VPS Two", Some(2)),
        ])),
        FakeReply::Blocked,
    ]);
    let monitor = monitor(&pool, &config, fetcher.clone());

    // First poll: two baselines, no events and no deliveries.
    let outcome = monitor.process_one(t0).await.unwrap();
    assert_eq!(
        outcome,
        ProcessOutcome::Polled {
            source_id,
            offers_seen: 2,
            events_created: 0,
            degraded: false,
        }
    );
    let offer_one = offer_id(&pool, "9001").await;
    let offer_two = offer_id(&pool, "9002").await;
    assert_eq!(state(&pool, offer_one).await.0, "out_of_stock");
    assert_eq!(state(&pool, offer_two).await.0, "in_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    // Two users, with the first user matching at three levels.
    store
        .ensure_user(1001, 1001, Some("alice"), Some("zh"), t0)
        .await
        .unwrap();
    store
        .ensure_user(1002, 1002, Some("bob"), Some("zh"), t0)
        .await
        .unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Merchant(merchant_id), t0)
        .await
        .unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Offer(offer_one), t0)
        .await
        .unwrap();
    accounts
        .subscribe(1002, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    // Restock at t0+61: one event, one delivery per destination (not per rule).
    let t1 = t0 + Duration::seconds(61);
    let outcome = monitor.process_one(t1).await.unwrap();
    assert_eq!(
        outcome,
        ProcessOutcome::Polled {
            source_id,
            offers_seen: 2,
            events_created: 1,
            degraded: false,
        }
    );
    assert_eq!(state(&pool, offer_one).await.0, "in_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let delivery_counts: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT destination_chat_id, count(*) FROM deliveries GROUP BY destination_chat_id ORDER BY destination_chat_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(delivery_counts, vec![(1001, 1), (1002, 1)]);

    // Still in stock: no new event and no new delivery.
    let outcome = monitor
        .process_one(t0 + Duration::seconds(130))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 0,
            ..
        }
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deliveries")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );

    // A fetch failure must not alter inventory state or create events.
    let outcome = monitor
        .process_one(t0 + Duration::seconds(200))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ProcessOutcome::Failed {
            source_id,
            error_kind: "request_failed",
            health: "degraded",
        }
    );
    assert_eq!(state(&pool, offer_one).await.0, "in_stock");
    let health: (String, i32, Option<String>) = sqlx::query_as(
        "SELECT health, consecutive_failures, last_error_kind FROM sources WHERE id = $1",
    )
    .bind(source_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        health,
        ("degraded".to_owned(), 1, Some("request_failed".to_owned()))
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );

    // Explicit out-of-stock is a state change but not a customer event.
    let outcome = monitor
        .process_one(t0 + Duration::seconds(270))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 0,
            ..
        }
    ));
    assert_eq!(state(&pool, offer_one).await.0, "out_of_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deliveries")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );

    // Cooldown elapsed since the first event; a second restock fans out again.
    let outcome = monitor
        .process_one(t0 + Duration::seconds(400))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 1,
            ..
        }
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deliveries")
            .fetch_one(&pool)
            .await
            .unwrap(),
        4
    );
    let source_after_success: (String, i32) =
        sqlx::query_as("SELECT health, consecutive_failures FROM sources WHERE id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(source_after_success, ("healthy".to_owned(), 0));

    // Access-blocked pages are explicit health failures, not product events.
    let outcome = monitor
        .process_one(t0 + Duration::seconds(470))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ProcessOutcome::Failed {
            source_id,
            error_kind: "access_blocked",
            health: "blocked",
        }
    );
    assert_eq!(state(&pool, offer_one).await.0, "in_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(fetcher.calls.lock().unwrap().len(), 7);
}

#[sqlx::test]
async fn missing_stock_is_unknown_and_does_not_change_state(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, source_id) = add_merchant(&pool, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(&[("9001", "VPS One", Some(0))])),
        FakeReply::Page(page(&[("9001", "VPS One", None)])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(1))])),
    ]);
    let monitor = monitor(&pool, &config, fetcher);

    monitor.process_one(t0).await.unwrap();
    let offer = offer_id(&pool, "9001").await;
    assert_eq!(state(&pool, offer).await.0, "out_of_stock");

    let outcome = monitor
        .process_one(t0 + Duration::seconds(61))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ProcessOutcome::Polled {
            source_id,
            offers_seen: 1,
            events_created: 0,
            degraded: true,
        }
    );
    assert_eq!(state(&pool, offer).await.0, "out_of_stock");
    let health: (String, Option<String>) =
        sqlx::query_as("SELECT health, last_error_kind FROM sources WHERE id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        health,
        ("degraded".to_owned(), Some("unknown_stock".to_owned()))
    );

    let outcome = monitor
        .process_one(t0 + Duration::seconds(122))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 1,
            ..
        }
    ));
    assert_eq!(state(&pool, offer).await.0, "in_stock");
}

#[sqlx::test]
async fn two_confirmations_are_required_for_restock(pool: PgPool) {
    let mut config = test_config();
    config.source_defaults.confirmations_required = 2;
    config.source_defaults.restock_cooldown_seconds = 0;
    let t0 = now();
    let (accounts, _, source_id) = add_merchant(&pool, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(&[("9001", "VPS One", Some(0))])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(2))])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(2))])),
    ]);
    let monitor = monitor(&pool, &config, fetcher);
    let store = Store::new(pool.clone());

    monitor.process_one(t0).await.unwrap();
    let offer = offer_id(&pool, "9001").await;
    store.ensure_user(1001, 1001, None, None, t0).await.unwrap();
    accounts
        .subscribe(1001, SubscriptionTarget::Source(source_id), t0)
        .await
        .unwrap();

    let outcome = monitor
        .process_one(t0 + Duration::seconds(61))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 0,
            ..
        }
    ));
    assert_eq!(
        state(&pool, offer).await,
        ("out_of_stock".to_owned(), Some("in_stock".to_owned()), 1)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    let outcome = monitor
        .process_one(t0 + Duration::seconds(122))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessOutcome::Polled {
            events_created: 1,
            ..
        }
    ));
    assert_eq!(state(&pool, offer).await, ("in_stock".to_owned(), None, 0));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deliveries")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn source_claim_is_exclusive_and_disabled_merchants_are_skipped(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (accounts, merchant_id, source_id) = add_merchant(&pool, &config, t0).await;
    let store = Store::new(pool.clone());

    let first = store.claim_due_source(t0, 300).await.unwrap();
    assert_eq!(first.map(|job| job.source_id), Some(source_id));
    let second = store.claim_due_source(t0, 300).await.unwrap();
    assert!(second.is_none());

    accounts
        .admin_set_merchant_enabled(ADMIN_ID, "merchant", false, t0)
        .await
        .unwrap();
    // Expire the first lease to prove the merchant filter, not the lease, is
    // responsible for the next result.
    sqlx::query("UPDATE sources SET locked_until = NULL WHERE id = $1")
        .bind(source_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(store.claim_due_source(t0, 300).await.unwrap().is_none());
    let merchant_still_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merchants WHERE id = $1)")
            .bind(merchant_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(merchant_still_exists);
}

#[sqlx::test]
async fn non_authoritative_source_cannot_change_inventory_state_or_duplicate_events(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, merchant_id, first_source_id) = add_merchant(&pool, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(&[("9001", "VPS One", Some(0))])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(5))])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(1))])),
    ]);
    let monitor = monitor(&pool, &config, fetcher);

    monitor.process_one(t0).await.unwrap();
    let offer = offer_id(&pool, "9001").await;
    assert_eq!(state(&pool, offer).await.0, "out_of_stock");

    // A second category page lists the same merchant offer. M1 has no admin
    // command for additional sources, so insert this monitored page directly.
    let second_source_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO sources (
            merchant_id, kind, url, label, enabled, interval_seconds,
            jitter_seconds, confirmations_required, restock_cooldown_seconds,
            next_check_at, health, created_at, updated_at
        )
        VALUES (
            $1, 'listing', 'https://merchant.example/store/category-2',
            'Second list', TRUE, 60, 0, 1, 300, $2, 'unknown', $2, $2
        )
        RETURNING id
        "#,
    )
    .bind(merchant_id)
    .bind(t0 + Duration::seconds(1))
    .fetch_one(&pool)
    .await
    .unwrap();

    let second_poll = monitor
        .process_one(t0 + Duration::seconds(2))
        .await
        .unwrap();
    assert_eq!(
        second_poll,
        ProcessOutcome::Polled {
            source_id: second_source_id,
            offers_seen: 1,
            events_created: 0,
            degraded: false,
        }
    );
    assert_eq!(state(&pool, offer).await.0, "out_of_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM offers")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_offers")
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
        0
    );

    // The authoritative source still drives the only restock event.
    let first_poll = monitor
        .process_one(t0 + Duration::seconds(61))
        .await
        .unwrap();
    assert_eq!(
        first_poll,
        ProcessOutcome::Polled {
            source_id: first_source_id,
            offers_seen: 1,
            events_created: 1,
            degraded: false,
        }
    );
    assert_eq!(state(&pool, offer).await.0, "in_stock");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn source_failure_alert_fires_once_when_threshold_is_reached(pool: PgPool) {
    let mut config = test_config();
    config.worker.source_failure_alert_threshold = 2;
    let t0 = now();
    let (_, _, source_id) = add_merchant(&pool, &config, t0).await;
    Store::new(pool.clone())
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![
        FakeReply::NetworkError,
        FakeReply::Blocked,
        FakeReply::NetworkError,
    ]);
    let monitor = monitor(&pool, &config, fetcher);

    assert_eq!(
        monitor.process_one(t0).await.unwrap(),
        ProcessOutcome::Failed {
            source_id,
            error_kind: "request_failed",
            health: "degraded",
        }
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    assert_eq!(
        monitor
            .process_one(t0 + Duration::seconds(61))
            .await
            .unwrap(),
        ProcessOutcome::Failed {
            source_id,
            error_kind: "access_blocked",
            health: "blocked",
        }
    );
    let alert: (String, String, String, i64) = sqlx::query_as(
        "SELECT kind, status, message, recipient_chat_id FROM admin_alerts ORDER BY id LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(alert.0, "source_failure");
    assert_eq!(alert.1, "pending");
    assert!(alert.2.contains("数据源连续失败"));
    assert!(alert.2.contains("连续失败：2 次"));
    assert_eq!(alert.3, ADMIN_ID);

    // Further failures in the same streak do not repeat the alert.
    monitor
        .process_one(t0 + Duration::seconds(200))
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let failures: i32 =
        sqlx::query_scalar("SELECT consecutive_failures FROM sources WHERE id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(failures, 3);
}

#[sqlx::test]
async fn blocked_failure_does_not_repeat_alert_when_threshold_is_reached_later(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, source_id) = add_merchant(&pool, &config, t0).await;
    Store::new(pool.clone())
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Blocked,
        FakeReply::NetworkError,
        FakeReply::NetworkError,
        FakeReply::NetworkError,
    ]);
    let monitor = monitor(&pool, &config, fetcher);
    for at in [0, 61, 182, 423] {
        monitor
            .process_one(t0 + Duration::seconds(at))
            .await
            .unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1,
        "a continuous failure streak must produce exactly one alert"
    );
    let alert: (Option<String>, String) =
        sqlx::query_as("SELECT dedupe_key, message FROM admin_alerts ORDER BY id LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        alert.0.unwrap_or_default().starts_with("source_failure:"),
        "source failure alerts must carry a per-streak dedupe key"
    );
    assert!(alert.1.contains(&format!("数据源：#{source_id}")));
    assert!(
        alert.1.contains("连续失败：1 次"),
        "the original immediate blocked alert is not replaced: {}",
        alert.1
    );
}

#[sqlx::test]
async fn later_blocked_failure_does_not_repeat_an_alert_sent_at_threshold(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, _) = add_merchant(&pool, &config, t0).await;
    Store::new(pool.clone())
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![
        FakeReply::NetworkError,
        FakeReply::NetworkError,
        FakeReply::NetworkError,
        FakeReply::Blocked,
    ]);
    let monitor = monitor(&pool, &config, fetcher);
    for at in [0, 61, 182, 423] {
        monitor
            .process_one(t0 + Duration::seconds(at))
            .await
            .unwrap();
    }
    let alerts: Vec<(Option<String>, String)> =
        sqlx::query_as("SELECT dedupe_key, message FROM admin_alerts ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(alerts.len(), 1, "alerts: {alerts:?}");
    assert!(alerts[0].1.contains("连续失败：3 次"));
}

#[sqlx::test]
async fn offer_history_records_stock_and_price_changes_without_duplicates(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, source_id) = add_merchant(&pool, &config, t0).await;
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page_with_price(Some(0), "$10.00 USD")),
        FakeReply::Page(page_with_price(Some(0), "$8.00 USD")),
        FakeReply::Page(page_with_price(Some(2), "$8.00 USD")),
        FakeReply::Page(page_with_price(Some(2), "$8.00 USD")),
    ]);
    let monitor = monitor(&pool, &config, fetcher);
    for at in [0, 61, 122, 183] {
        monitor
            .process_one(t0 + Duration::seconds(at))
            .await
            .unwrap();
    }
    let history: Vec<(String, Option<i32>, Option<String>)> = sqlx::query_as(
        "SELECT h.stock_state, h.stock_quantity, h.price_text FROM offer_history h JOIN offers o ON o.id = h.offer_id WHERE o.external_id = '9001' ORDER BY h.observed_at, h.id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        vec![
            (
                "out_of_stock".to_owned(),
                Some(0),
                Some("$10.00 USD".to_owned())
            ),
            (
                "out_of_stock".to_owned(),
                Some(0),
                Some("$8.00 USD".to_owned())
            ),
            ("in_stock".to_owned(), Some(2), Some("$8.00 USD".to_owned())),
        ]
    );
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(events, 1, "history rows must not create duplicate events");
    let source_health: String = sqlx::query_scalar("SELECT health FROM sources WHERE id = $1")
        .bind(source_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(source_health, "healthy");
}

#[sqlx::test]
async fn blocked_source_alerts_immediately_without_waiting_for_threshold(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, source_id) = add_merchant(&pool, &config, t0).await;
    Store::new(pool.clone())
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![FakeReply::Blocked, FakeReply::Blocked]);
    let monitor = monitor(&pool, &config, fetcher);

    assert_eq!(
        monitor.process_one(t0).await.unwrap(),
        ProcessOutcome::Failed {
            source_id,
            error_kind: "access_blocked",
            health: "blocked",
        }
    );
    monitor
        .process_one(t0 + Duration::seconds(61))
        .await
        .unwrap();
    let alerts: Vec<(String, i64)> =
        sqlx::query_as("SELECT kind, recipient_chat_id FROM admin_alerts ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(alerts, vec![("source_failure".to_owned(), ADMIN_ID)]);
    let failures: i32 =
        sqlx::query_scalar("SELECT consecutive_failures FROM sources WHERE id = $1")
            .bind(source_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(failures, 2, "default alert threshold is 3");
}

#[sqlx::test]
async fn parse_degradation_alert_fires_once_per_episode(pool: PgPool) {
    let config = test_config();
    let t0 = now();
    let (_, _, _) = add_merchant(&pool, &config, t0).await;
    Store::new(pool.clone())
        .ensure_user(ADMIN_ID, ADMIN_ID, None, None, t0)
        .await
        .unwrap();
    let fetcher = FakeFetcher::new(vec![
        FakeReply::Page(page(&[("9001", "VPS One", Some(0))])),
        FakeReply::Page(page(&[("9001", "VPS One", None)])),
        FakeReply::Page(page(&[("9001", "VPS One", None)])),
        FakeReply::Page(page(&[("9001", "VPS One", Some(0))])),
        FakeReply::Page(page(&[("9001", "VPS One", None)])),
    ]);
    let monitor = monitor(&pool, &config, fetcher);

    monitor.process_one(t0).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    for at_seconds in [61, 122] {
        monitor
            .process_one(t0 + Duration::seconds(at_seconds))
            .await
            .unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    monitor
        .process_one(t0 + Duration::seconds(183))
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM admin_alerts")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    monitor
        .process_one(t0 + Duration::seconds(244))
        .await
        .unwrap();
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM admin_alerts ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(kinds, vec!["source_degraded", "source_degraded"]);
    let message: String =
        sqlx::query_scalar("SELECT message FROM admin_alerts ORDER BY id LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(message.contains("数据源解析不完整"));
    assert!(message.contains("unknown_stock"));
}
