//! PostgreSQL persistence, claiming, transactional event/delivery creation,
//! and diagnostic queries.

use std::{collections::HashSet, str::FromStr};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

use crate::{
    adapters::AdapterOutput,
    config::SourceDefaults,
    domain::{
        DetectionDecision, DetectionPolicy, StateSnapshot, StockState, SubscriptionTarget,
        decide_detection,
    },
    http::FetchError,
};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn migrate(&self) -> Result<()> {
        MIGRATOR
            .run(&self.pool)
            .await
            .context("failed to run PostgreSQL migrations")
    }

    pub async fn migration_status(&self) -> Result<MigrationStatus> {
        let rows: Vec<(i64, bool)> =
            sqlx::query_as("SELECT version, success FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&self.pool)
                .await
                .context("reading applied PostgreSQL migrations")?;
        let applied = rows
            .iter()
            .filter(|(_, success)| *success)
            .map(|(version, _)| *version)
            .collect();
        let failed = rows
            .iter()
            .filter(|(_, success)| !*success)
            .map(|(version, _)| *version)
            .collect();
        let available = MIGRATOR.migrations.iter().map(|m| m.version).collect();
        Ok(MigrationStatus {
            applied,
            failed,
            available,
        })
    }

    /// Take a session-level PostgreSQL advisory lock on a dedicated pooled
    /// connection. Keep the returned guard alive for the lifetime of the
    /// process, and call `InstanceLock::release` during a graceful shutdown.
    pub async fn try_acquire_advisory_lock(&self, key: i64) -> Result<Option<InstanceLock>> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .context("acquiring PostgreSQL connection for instance lock")?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut *connection)
            .await
            .context("acquiring PostgreSQL advisory lock")?;
        if acquired {
            Ok(Some(InstanceLock {
                connection: Some(connection),
                key,
            }))
        } else {
            Ok(None)
        }
    }
}

/// A held PostgreSQL session advisory lock. Dropping the guard without
/// releasing it returns the locked connection to the pool; call `release` for
/// a clean handoff, otherwise the operating system releases it on exit.
pub struct InstanceLock {
    connection: Option<sqlx::pool::PoolConnection<Postgres>>,
    key: i64,
}

impl InstanceLock {
    pub async fn release(mut self) -> Result<()> {
        let Some(mut connection) = self.connection.take() else {
            return Ok(());
        };
        let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(self.key)
            .fetch_one(&mut *connection)
            .await
            .context("releasing PostgreSQL advisory lock")?;
        if !unlocked {
            return Err(anyhow!(
                "PostgreSQL advisory lock was not held by this session"
            ));
        }
        drop(connection);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct MigrationStatus {
    pub applied: Vec<i64>,
    pub failed: Vec<i64>,
    pub available: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct SourceJob {
    pub source_id: i64,
    pub merchant_id: i64,
    pub merchant_name: String,
    pub adapter_key: String,
    pub url: String,
    pub label: String,
    pub interval_seconds: i32,
    pub jitter_seconds: i32,
    pub consecutive_failures: i32,
    pub confirmations_required: i16,
    pub restock_cooldown_seconds: i32,
}

#[derive(Debug, Clone)]
pub struct ApplyOutcome {
    pub offers_seen: usize,
    pub events_created: usize,
    pub degraded: bool,
}

#[derive(Debug, Clone, FromRow)]
struct SourceJobRow {
    source_id: i64,
    merchant_id: i64,
    merchant_name: String,
    adapter_key: String,
    url: String,
    label: String,
    interval_seconds: i32,
    jitter_seconds: i32,
    consecutive_failures: i32,
    confirmations_required: i16,
    restock_cooldown_seconds: i32,
}

impl From<SourceJobRow> for SourceJob {
    fn from(row: SourceJobRow) -> Self {
        Self {
            source_id: row.source_id,
            merchant_id: row.merchant_id,
            merchant_name: row.merchant_name,
            adapter_key: row.adapter_key,
            url: row.url,
            label: row.label,
            interval_seconds: row.interval_seconds,
            jitter_seconds: row.jitter_seconds,
            consecutive_failures: row.consecutive_failures,
            confirmations_required: row.confirmations_required,
            restock_cooldown_seconds: row.restock_cooldown_seconds,
        }
    }
}

#[derive(Debug, FromRow)]
struct SourceStateRow {
    stock_state: String,
    stock_quantity: Option<i32>,
    state_version: i64,
    pending_confirmation_state: Option<String>,
    pending_confirmation_count: i32,
    last_restock_event_at: Option<DateTime<Utc>>,
}

impl SourceStateRow {
    fn snapshot(&self) -> Result<StateSnapshot> {
        let stock_state = StockState::from_str(&self.stock_state)
            .map_err(|err| anyhow!("invalid persisted stock state: {err}"))?;
        let pending_state = self
            .pending_confirmation_state
            .as_deref()
            .map(StockState::from_str)
            .transpose()
            .map_err(|err| anyhow!("invalid pending stock state: {err}"))?;
        Ok(StateSnapshot {
            stock_state,
            state_version: self.state_version,
            pending_state,
            pending_count: self.pending_confirmation_count,
            last_restock_event_at: self.last_restock_event_at,
        })
    }
}

#[derive(Debug, FromRow)]
struct OfferUpsertRow {
    id: i64,
    authoritative_source_id: i64,
    active: bool,
}

#[derive(Debug, Clone)]
pub struct MerchantOption {
    pub id: i64,
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct SourceOption {
    pub id: i64,
    pub label: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct SourceDetail {
    pub id: i64,
    pub merchant_id: i64,
    pub merchant_name: String,
    pub label: String,
    pub health: String,
    pub last_success_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OfferOption {
    pub id: i64,
    pub external_id: String,
    pub name: String,
    pub canonical_url: String,
    pub active: bool,
    pub stock_state: String,
    pub stock_quantity: Option<i32>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub price_text: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OfferHistoryItem {
    pub observed_at: DateTime<Utc>,
    pub stock_state: String,
    pub stock_quantity: Option<i32>,
    pub price_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SubscriptionItem {
    pub id: i64,
    pub enabled: bool,
    pub target_kind: String,
    pub target_id: i64,
    pub target_title: String,
    pub available: bool,
}

#[derive(Debug, FromRow)]
struct SubscriptionItemRow {
    id: i64,
    enabled: bool,
    merchant_id: Option<i64>,
    source_id: Option<i64>,
    offer_id: Option<i64>,
    target_title: Option<String>,
    available: Option<bool>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MerchantSummary {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub adapter_key: String,
    pub enabled: bool,
    pub source_count: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct SourceSummary {
    pub id: i64,
    pub merchant_id: i64,
    pub merchant_name: String,
    pub url: String,
    pub label: String,
    pub interval_seconds: i32,
    pub jitter_seconds: i32,
    pub health: String,
    pub enabled: bool,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub consecutive_failures: i32,
    pub last_error_kind: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct QueueStats {
    pub pending: i64,
    pub sending: i64,
    pub dead: i64,
    pub canceled: i64,
    pub admin_alerts_pending: i64,
    pub admin_alerts_sending: i64,
    pub admin_alerts_dead: i64,
    pub oldest_pending_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AdminSession {
    pub id: i64,
    pub admin_user_id: i64,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AdminAuditEntry {
    pub id: i64,
    pub admin_user_id: i64,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub details: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeliveryJob {
    pub delivery_id: i64,
    pub event_id: i64,
    pub chat_id: i64,
    pub destination_kind: String,
    pub attempts: i32,
    pub offer_id: i64,
    pub offer_name: String,
    pub offer_url: String,
    pub attributes: Value,
    pub merchant_name: String,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AdminAlertJob {
    pub alert_id: i64,
    pub recipient_chat_id: i64,
    pub message: String,
    pub attempts: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct ChannelBindingSummary {
    pub binding_id: i64,
    pub channel_chat_id: i64,
    pub title: String,
    pub channel_enabled: bool,
    pub permission_ok: bool,
    pub target_kind: String,
    pub target_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneReport {
    pub cutoff: DateTime<Utc>,
    pub deliveries_deleted: u64,
    pub admin_alerts_deleted: u64,
    pub admin_audit_deleted: u64,
}

// ---------------------------------------------------------------------------
// Metric scheduler
// ---------------------------------------------------------------------------

impl Store {
    /// Atomically claim one due source for a worker lease. Only enabled sources
    /// of enabled merchants are eligible.
    pub async fn claim_due_source(
        &self,
        now: DateTime<Utc>,
        lease_seconds: u64,
    ) -> Result<Option<SourceJob>> {
        let row = sqlx::query_as::<_, SourceJobRow>(
            r#"
            WITH candidate AS (
                SELECT s.id
                FROM sources s
                JOIN merchants m ON m.id = s.merchant_id
                WHERE s.enabled
                  AND m.enabled
                  AND s.next_check_at <= $1
                  AND (s.locked_until IS NULL OR s.locked_until <= $1)
                ORDER BY s.next_check_at ASC, s.id ASC
                FOR UPDATE OF s SKIP LOCKED
                LIMIT 1
            )
            UPDATE sources s
            SET locked_until = $1 + make_interval(secs => $2::double precision),
                last_attempt_at = $1,
                updated_at = $1
            FROM candidate c, merchants m
            WHERE s.id = c.id
              AND m.id = s.merchant_id
            RETURNING
                s.id AS source_id,
                s.merchant_id,
                m.name AS merchant_name,
                m.adapter_key,
                s.url,
                s.label,
                s.interval_seconds,
                s.jitter_seconds,
                s.consecutive_failures,
                s.confirmations_required,
                s.restock_cooldown_seconds
            "#,
        )
        .bind(now)
        .bind(lease_seconds as f64)
        .fetch_optional(&self.pool)
        .await
        .context("claiming due source")?;

        Ok(row.map(SourceJob::from))
    }

    /// Record a fetch/parse failure without touching any offer state.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_source_failure(
        &self,
        source_id: i64,
        health: &str,
        error_kind: &str,
        summary: &str,
        next_check_at: DateTime<Utc>,
        now: DateTime<Utc>,
        alert_admin_chat_ids: &[i64],
        alert_after_consecutive_failures: u32,
    ) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("starting source failure transaction")?;
        let source = sqlx::query_as::<_, (i32, Option<DateTime<Utc>>, String, String, String)>(
            r#"
            SELECT
                s.consecutive_failures,
                s.last_success_at,
                m.name,
                s.label,
                s.health
            FROM sources s
            JOIN merchants m ON m.id = s.merchant_id
            WHERE s.id = $1
            FOR UPDATE OF s
            "#,
        )
        .bind(source_id)
        .fetch_optional(&mut *tx)
        .await
        .context("locking source for failure update")?
        .ok_or_else(|| anyhow!("source {source_id} not found while recording failure"))?;
        let (previous_failures, last_success_at, merchant_name, label, previous_health) = source;
        let consecutive_failures = previous_failures.saturating_add(1);

        sqlx::query(
            r#"
            UPDATE sources
            SET health = $2,
                last_error_kind = $3,
                last_error_at = $4,
                consecutive_failures = $7,
                last_check_summary = $5,
                next_check_at = $6,
                locked_until = NULL,
                updated_at = $4
            WHERE id = $1
            "#,
        )
        .bind(source_id)
        .bind(health)
        .bind(error_kind)
        .bind(now)
        .bind(summary)
        .bind(next_check_at)
        .bind(consecutive_failures)
        .execute(&mut *tx)
        .await
        .context("recording source failure")?;

        let blocked_transition = health == "blocked" && previous_health != "blocked";
        let threshold_reached = alert_after_consecutive_failures > 0
            && consecutive_failures == alert_after_consecutive_failures as i32;
        if alert_after_consecutive_failures > 0 && (blocked_transition || threshold_reached) {
            // One alert per continuous failure streak. The last success
            // timestamp does not change while failures continue, so it is a
            // stable dedupe key even when health alternates between
            // degraded and blocked. A later success starts a new streak.
            let dedupe_key = format!(
                "source_failure:{source_id}:{}",
                last_success_at
                    .map(|time| time.to_rfc3339())
                    .unwrap_or_else(|| "never".to_owned())
            );
            let message = format!(
                "数据源连续失败\n商家：{merchant_name}\n数据源：#{source_id} {label}\n健康：{health}\n错误：{error_kind}\n连续失败：{consecutive_failures} 次\n最近成功：{}\n\n系统会继续按退避重试。使用 /admin sources 查看数据源状态。",
                last_success_at
                    .map(format_utc)
                    .unwrap_or_else(|| "从未成功".to_owned())
            );
            insert_admin_alerts_tx(
                &mut tx,
                alert_admin_chat_ids,
                "source_failure",
                Some(&dedupe_key),
                &message,
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Persist normalized observations, apply state transitions, create
    /// restock events + delivery intents in one transaction, and finish the
    /// source schedule. No HTTP I/O happens under this transaction.
    pub async fn record_source_success(
        &self,
        job: &SourceJob,
        output: &AdapterOutput,
        now: DateTime<Utc>,
        next_check_at: DateTime<Utc>,
        alert_admin_chat_ids: &[i64],
    ) -> Result<ApplyOutcome> {
        if output.offers.is_empty() {
            return Err(anyhow!(
                "adapter returned no offers; a successful source must contain data"
            ));
        }

        let mut tx = self
            .pool
            .begin()
            .await
            .context("starting observation transaction")?;
        let previous_health: String =
            sqlx::query_scalar("SELECT health FROM sources WHERE id = $1 FOR UPDATE")
                .bind(job.source_id)
                .fetch_one(&mut *tx)
                .await
                .context("locking source for health transition")?;
        let mut events_created = 0usize;
        let mut seen_offer_ids = Vec::with_capacity(output.offers.len());

        for observation in &output.offers {
            let previous_attributes: Option<Value> = sqlx::query_scalar(
                "SELECT attributes FROM offers WHERE merchant_id = $1 AND external_id = $2",
            )
            .bind(job.merchant_id)
            .bind(&observation.external_id)
            .fetch_optional(&mut *tx)
            .await
            .context("reading previous offer attributes for history")?;
            let previous_price = previous_attributes
                .as_ref()
                .and_then(|attributes| attributes.get("price_text"))
                .and_then(Value::as_str);
            let new_price = observation
                .attributes
                .get("price_text")
                .and_then(Value::as_str);
            let offer_row = sqlx::query_as::<_, OfferUpsertRow>(
                r#"
                INSERT INTO offers (
                    merchant_id, external_id, authoritative_source_id,
                    canonical_url, name, attributes, first_seen_at,
                    last_seen_at, updated_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $7)
                ON CONFLICT (merchant_id, external_id)
                DO UPDATE SET
                    canonical_url = EXCLUDED.canonical_url,
                    name = EXCLUDED.name,
                    attributes = EXCLUDED.attributes,
                    last_seen_at = EXCLUDED.last_seen_at,
                    updated_at = EXCLUDED.updated_at
                RETURNING id, authoritative_source_id, active
                "#,
            )
            .bind(job.merchant_id)
            .bind(&observation.external_id)
            .bind(job.source_id)
            .bind(observation.url.as_str())
            .bind(&observation.name)
            .bind(Json(&observation.attributes))
            .bind(now)
            .fetch_one(&mut *tx)
            .await
            .with_context(|| {
                format!(
                    "upserting offer {} for source {}",
                    observation.external_id, job.source_id
                )
            })?;

            seen_offer_ids.push(offer_row.id);
            sqlx::query(
                r#"
                INSERT INTO offer_state (offer_id, updated_at)
                VALUES ($1, $2)
                ON CONFLICT (offer_id) DO NOTHING
                "#,
            )
            .bind(offer_row.id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .context("creating missing offer state")?;

            sqlx::query(
                r#"
                INSERT INTO source_offers (
                    source_id, offer_id, merchant_id, visible, last_seen_at
                )
                VALUES ($1, $2, $3, TRUE, $4)
                ON CONFLICT (source_id, offer_id)
                DO UPDATE SET visible = TRUE, last_seen_at = EXCLUDED.last_seen_at
                "#,
            )
            .bind(job.source_id)
            .bind(offer_row.id)
            .bind(job.merchant_id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .context("upserting source/offer association")?;

            // Only the authoritative source may drive inventory state.
            if offer_row.authoritative_source_id == job.source_id && offer_row.active {
                let state_row = sqlx::query_as::<_, SourceStateRow>(
                    r#"
                    SELECT
                        stock_state,
                        stock_quantity,
                        state_version,
                        pending_confirmation_state,
                        pending_confirmation_count,
                        last_restock_event_at
                    FROM offer_state
                    WHERE offer_id = $1
                    FOR UPDATE
                    "#,
                )
                .bind(offer_row.id)
                .fetch_one(&mut *tx)
                .await
                .context("locking offer state")?;

                let snapshot = state_row.snapshot()?;
                let decision = decide_detection(
                    &snapshot,
                    observation.stock_state,
                    &DetectionPolicy {
                        confirmations_required: job.confirmations_required,
                        restock_cooldown_seconds: job.restock_cooldown_seconds,
                    },
                    now,
                );

                match decision {
                    DetectionDecision::Ignored => {
                        sqlx::query(
                            r#"
                            UPDATE offer_state
                            SET last_observed_at = $2, updated_at = $2
                            WHERE offer_id = $1
                            "#,
                        )
                        .bind(offer_row.id)
                        .bind(now)
                        .execute(&mut *tx)
                        .await
                        .context("recording unknown observation")?;
                    }
                    DetectionDecision::NoTransition {
                        pending_state,
                        pending_count,
                    } => {
                        let same_state = observation.stock_state == snapshot.stock_state;
                        sqlx::query(
                            r#"
                            UPDATE offer_state
                            SET stock_quantity = CASE WHEN $3 THEN $4 ELSE stock_quantity END,
                                last_observed_at = $2,
                                last_verified_at = CASE WHEN $3 THEN $2 ELSE last_verified_at END,
                                pending_confirmation_state = $5,
                                pending_confirmation_count = $6,
                                updated_at = $2
                            WHERE offer_id = $1
                            "#,
                        )
                        .bind(offer_row.id)
                        .bind(now)
                        .bind(same_state)
                        .bind(observation.stock_quantity)
                        .bind(
                            pending_state
                                .filter(|state| state.is_explicit())
                                .map(StockState::as_str),
                        )
                        .bind(pending_count)
                        .execute(&mut *tx)
                        .await
                        .context("recording pending stock confirmation")?;
                    }
                    DetectionDecision::Transition {
                        new_state,
                        new_version,
                        emit_restock,
                    } => {
                        let restock_time = if emit_restock { Some(now) } else { None };
                        sqlx::query(
                            r#"
                            UPDATE offer_state
                            SET stock_state = $2,
                                stock_quantity = $3,
                                state_version = $4,
                                state_changed_at = $5,
                                last_observed_at = $5,
                                last_verified_at = $5,
                                pending_confirmation_state = NULL,
                                pending_confirmation_count = 0,
                                last_restock_event_at = COALESCE($6, last_restock_event_at),
                                updated_at = $5
                            WHERE offer_id = $1
                            "#,
                        )
                        .bind(offer_row.id)
                        .bind(new_state.as_str())
                        .bind(observation.stock_quantity)
                        .bind(new_version)
                        .bind(now)
                        .bind(restock_time)
                        .execute(&mut *tx)
                        .await
                        .context("applying stock transition")?;

                        if emit_restock {
                            let event_id: i64 = sqlx::query_scalar(
                                r#"
                                INSERT INTO events (
                                    offer_id, kind, from_state, to_state,
                                    transition_version, occurred_at
                                )
                                VALUES (
                                    $1, 'restock', 'out_of_stock', 'in_stock',
                                    $2, $3
                                )
                                RETURNING id
                                "#,
                            )
                            .bind(offer_row.id)
                            .bind(new_version)
                            .bind(now)
                            .fetch_one(&mut *tx)
                            .await
                            .context("inserting restock event")?;

                            sqlx::query(
                                r#"
                                INSERT INTO deliveries (
                                    event_id, destination_kind, destination_chat_id
                                )
                                SELECT DISTINCT
                                    $1, 'user_dm', u.dm_chat_id
                                FROM users u
                                JOIN subscriptions s
                                  ON s.user_id = u.telegram_user_id
                                JOIN offers o ON o.id = $2
                                JOIN merchants m ON m.id = o.merchant_id
                                WHERE s.enabled
                                  AND u.dm_reachable
                                  AND m.enabled
                                  AND o.active
                                  AND (
                                      s.merchant_id = o.merchant_id
                                      OR s.offer_id = o.id
                                      OR (
                                          s.source_id IS NOT NULL
                                          AND EXISTS (
                                              SELECT 1
                                              FROM source_offers so
                                              JOIN sources src ON src.id = so.source_id
                                              WHERE so.source_id = s.source_id
                                                AND so.offer_id = o.id
                                                AND so.visible
                                                AND src.enabled
                                                AND src.merchant_id = o.merchant_id
                                          )
                                      )
                                  )
                                ON CONFLICT (event_id, destination_kind, destination_chat_id)
                                DO NOTHING
                                "#,
                            )
                            .bind(event_id)
                            .bind(offer_row.id)
                            .execute(&mut *tx)
                            .await
                            .context("fanning out restock deliveries")?;

                            sqlx::query(
                                r#"
                                INSERT INTO deliveries (
                                    event_id, destination_kind, destination_chat_id
                                )
                                SELECT DISTINCT
                                    $1, 'channel', c.telegram_chat_id
                                FROM channel_subscriptions cs
                                JOIN channels c
                                  ON c.telegram_chat_id = cs.channel_chat_id
                                JOIN offers o ON o.id = $2
                                JOIN merchants m ON m.id = o.merchant_id
                                WHERE cs.enabled
                                  AND c.enabled
                                  AND c.permission_ok
                                  AND m.enabled
                                  AND o.active
                                  AND (
                                      cs.merchant_id = o.merchant_id
                                      OR cs.offer_id = o.id
                                      OR (
                                          cs.source_id IS NOT NULL
                                          AND EXISTS (
                                              SELECT 1
                                              FROM source_offers so
                                              JOIN sources src ON src.id = so.source_id
                                              WHERE so.source_id = cs.source_id
                                                AND so.offer_id = o.id
                                                AND so.visible
                                                AND src.enabled
                                                AND src.merchant_id = o.merchant_id
                                          )
                                      )
                                  )
                                ON CONFLICT (event_id, destination_kind, destination_chat_id)
                                DO NOTHING
                                "#,
                            )
                            .bind(event_id)
                            .bind(offer_row.id)
                            .execute(&mut *tx)
                            .await
                            .context("fanning out channel restock deliveries")?;

                            // A newer restock for the same offer supersedes older
                            // pending copies for the same destination. This keeps a
                            // delayed queue from delivering obsolete stock notices.
                            sqlx::query(
                                r#"
                                UPDATE deliveries old
                                SET status = 'canceled',
                                    locked_until = NULL,
                                    last_error_kind = 'superseded',
                                    last_error_at = $3
                                FROM events old_e, deliveries newer
                                JOIN events newer_e
                                  ON newer_e.id = newer.event_id
                                WHERE old.event_id = old_e.id
                                  AND old_e.offer_id = $2
                                  AND newer_e.offer_id = $2
                                  AND newer.event_id = $1
                                  AND old.destination_kind = newer.destination_kind
                                  AND old.destination_chat_id = newer.destination_chat_id
                                  AND old.id <> newer.id
                                  AND old.status = 'pending'
                                "#,
                            )
                            .bind(event_id)
                            .bind(offer_row.id)
                            .bind(now)
                            .execute(&mut *tx)
                            .await
                            .context("superseding older pending restock deliveries")?;

                            events_created += 1;
                        }
                    }
                }

                let (effective_state, effective_quantity) = match decision {
                    DetectionDecision::Ignored => (snapshot.stock_state, state_row.stock_quantity),
                    DetectionDecision::NoTransition { .. } => {
                        if observation.stock_state == snapshot.stock_state {
                            (snapshot.stock_state, observation.stock_quantity)
                        } else {
                            (snapshot.stock_state, state_row.stock_quantity)
                        }
                    }
                    DetectionDecision::Transition { new_state, .. } => {
                        (new_state, observation.stock_quantity)
                    }
                };
                if effective_state != snapshot.stock_state || new_price != previous_price {
                    sqlx::query(
                        r#"
                        INSERT INTO offer_history (
                            offer_id, observed_at, stock_state,
                            stock_quantity, price_text
                        )
                        VALUES ($1, $2, $3, $4, $5)
                        "#,
                    )
                    .bind(offer_row.id)
                    .bind(now)
                    .bind(effective_state.as_str())
                    .bind(effective_quantity)
                    .bind(new_price)
                    .execute(&mut *tx)
                    .await
                    .context("recording offer history")?;
                }
            }
        }

        // When the page parsed cleanly, associations absent from this poll
        // become non-visible. A partial/degraded parse never hides offers.
        if !output.is_degraded() {
            sqlx::query(
                r#"
                UPDATE source_offers
                SET visible = FALSE
                WHERE source_id = $1
                  AND NOT (offer_id = ANY($2))
                "#,
            )
            .bind(job.source_id)
            .bind(&seen_offer_ids)
            .execute(&mut *tx)
            .await
            .context("hiding offers no longer seen on a clean source poll")?;
        }

        let degraded = output.is_degraded();
        let error_kind = if output.has_unknown_stock() {
            Some("unknown_stock")
        } else if degraded {
            Some("partial_parse")
        } else {
            None
        };
        let summary = format!(
            "offers={}, warnings={}, restock_events={}",
            output.offers.len(),
            output.warnings.len(),
            events_created
        );
        let health = if degraded { "degraded" } else { "healthy" };

        sqlx::query(
            r#"
            UPDATE sources
            SET health = $2,
                last_success_at = $3,
                consecutive_failures = 0,
                last_error_kind = $4,
                last_error_at = CASE WHEN $4::text IS NULL THEN NULL ELSE $3 END,
                last_check_summary = $5,
                next_check_at = $6,
                locked_until = NULL,
                updated_at = $3
            WHERE id = $1
            "#,
        )
        .bind(job.source_id)
        .bind(health)
        .bind(now)
        .bind(error_kind)
        .bind(&summary)
        .bind(next_check_at)
        .execute(&mut *tx)
        .await
        .context("finishing successful source poll")?;

        if degraded && previous_health != "degraded" {
            let problem = error_kind.unwrap_or("partial_parse");
            let message = format!(
                "数据源解析不完整\n商家：{}\n数据源：#{} {}\n健康：degraded\n问题：{problem}\n本次检查：商品 {} 个，警告 {} 条\n\n已保留上一次确认的库存状态，不会用未知值生成补货。请检查适配器或页面结构；恢复健康前不会重复提醒。",
                job.merchant_name,
                job.source_id,
                job.label,
                output.offers.len(),
                output.warnings.len()
            );
            insert_admin_alerts_tx(
                &mut tx,
                alert_admin_chat_ids,
                "source_degraded",
                None,
                &message,
                now,
            )
            .await?;
        }

        tx.commit()
            .await
            .context("committing observations and restock events")?;

        Ok(ApplyOutcome {
            offers_seen: output.offers.len(),
            events_created,
            degraded,
        })
    }
}

// ---------------------------------------------------------------------------
// Users and subscriptions
// ---------------------------------------------------------------------------

impl Store {
    pub async fn ensure_user(
        &self,
        telegram_user_id: i64,
        dm_chat_id: i64,
        username: Option<&str>,
        language_code: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO users (
                telegram_user_id, dm_chat_id, username, language_code,
                dm_reachable, created_at, last_seen_at
            )
            VALUES ($1, $2, $3, $4, TRUE, $5, $5)
            ON CONFLICT (telegram_user_id)
            DO UPDATE SET
                dm_chat_id = EXCLUDED.dm_chat_id,
                username = EXCLUDED.username,
                language_code = EXCLUDED.language_code,
                dm_reachable = TRUE,
                last_seen_at = EXCLUDED.last_seen_at
            "#,
        )
        .bind(telegram_user_id)
        .bind(dm_chat_id)
        .bind(username)
        .bind(language_code)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("registering or refreshing user")?;
        Ok(())
    }

    /// Check PostgreSQL connectivity for a readiness probe.
    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .context("checking PostgreSQL readiness")?;
        Ok(())
    }

    /// Check whether a Telegram user has registered through `/start`.
    ///
    /// Read-only: the Mini App must not mark a blocked bot as reachable again
    /// or update profile fields that only a direct Bot interaction should own.
    pub async fn is_registered(&self, telegram_user_id: i64) -> Result<bool> {
        let registered: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE telegram_user_id = $1)")
                .bind(telegram_user_id)
                .fetch_one(&self.pool)
                .await
                .context("checking user registration")?;
        Ok(registered)
    }

    /// Refresh an already registered user after a Telegram interaction without
    /// recreating a profile that the user deleted. Returns `false` when no
    /// profile exists; only `/start` uses `ensure_user` to create one.
    pub async fn touch_user(
        &self,
        telegram_user_id: i64,
        dm_chat_id: i64,
        username: Option<&str>,
        language_code: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE users
            SET dm_chat_id = $2,
                username = $3,
                language_code = $4,
                dm_reachable = TRUE,
                last_seen_at = $5
            WHERE telegram_user_id = $1
            "#,
        )
        .bind(telegram_user_id)
        .bind(dm_chat_id)
        .bind(username)
        .bind(language_code)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("refreshing existing user")?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn delete_user(&self, telegram_user_id: i64) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let chat_id: Option<i64> = sqlx::query_scalar(
            "SELECT dm_chat_id FROM users WHERE telegram_user_id = $1 FOR UPDATE",
        )
        .bind(telegram_user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(chat_id) = chat_id else {
            tx.rollback().await?;
            return Ok(false);
        };

        // Remove the destination's delivery history as part of the user's data
        // deletion request. Events themselves contain no personal data.
        sqlx::query("DELETE FROM deliveries WHERE destination_chat_id = $1")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM admin_alerts WHERE recipient_chat_id = $1")
            .bind(chat_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM users WHERE telegram_user_id = $1")
            .bind(telegram_user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn target_available(
        &self,
        target: crate::domain::SubscriptionTarget,
    ) -> Result<bool> {
        let available = match target {
            crate::domain::SubscriptionTarget::Merchant(id) => {
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM merchants WHERE id = $1 AND enabled)",
                )
                .bind(id)
                .fetch_one(&self.pool)
                .await?
            }
            crate::domain::SubscriptionTarget::Source(id) => {
                sqlx::query_scalar(
                    r#"
                    SELECT EXISTS(
                        SELECT 1
                        FROM sources s
                        JOIN merchants m ON m.id = s.merchant_id
                        WHERE s.id = $1 AND s.enabled AND m.enabled
                    )
                    "#,
                )
                .bind(id)
                .fetch_one(&self.pool)
                .await?
            }
            crate::domain::SubscriptionTarget::Offer(id) => {
                sqlx::query_scalar(
                    r#"
                    SELECT EXISTS(
                        SELECT 1
                        FROM offers o
                        JOIN merchants m ON m.id = o.merchant_id
                        WHERE o.id = $1 AND o.active AND m.enabled
                    )
                    "#,
                )
                .bind(id)
                .fetch_one(&self.pool)
                .await?
            }
        };
        Ok(available)
    }

    /// Insert or resume a subscription. Reuses an existing disabled row rather
    /// than duplicating the target.
    pub async fn add_subscription(
        &self,
        telegram_user_id: i64,
        target: crate::domain::SubscriptionTarget,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let id = match target {
            crate::domain::SubscriptionTarget::Merchant(merchant_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO subscriptions (
                        user_id, merchant_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (user_id, merchant_id)
                        WHERE merchant_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(telegram_user_id)
                .bind(merchant_id)
                .bind(now)
                .fetch_one(&self.pool)
                .await
            }
            crate::domain::SubscriptionTarget::Source(source_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO subscriptions (
                        user_id, source_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (user_id, source_id)
                        WHERE source_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(telegram_user_id)
                .bind(source_id)
                .bind(now)
                .fetch_one(&self.pool)
                .await
            }
            crate::domain::SubscriptionTarget::Offer(offer_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO subscriptions (
                        user_id, offer_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (user_id, offer_id)
                        WHERE offer_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(telegram_user_id)
                .bind(offer_id)
                .bind(now)
                .fetch_one(&self.pool)
                .await
            }
        }
        .context("adding subscription")?;
        Ok(id)
    }

    pub async fn set_subscription_enabled(
        &self,
        telegram_user_id: i64,
        subscription_id: i64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"
            UPDATE subscriptions
            SET enabled = $3, updated_at = $4
            WHERE id = $1 AND user_id = $2
            "#,
        )
        .bind(subscription_id)
        .bind(telegram_user_id)
        .bind(enabled)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("updating subscription")?;
        if result.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        let chat_id: i64 =
            sqlx::query_scalar("SELECT dm_chat_id FROM users WHERE telegram_user_id = $1")
                .bind(telegram_user_id)
                .fetch_one(&mut *tx)
                .await
                .context("reading subscription owner private chat")?;
        cancel_unwanted_user_deliveries(&mut tx, chat_id, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn delete_subscription(
        &self,
        telegram_user_id: i64,
        subscription_id: i64,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query("DELETE FROM subscriptions WHERE id = $1 AND user_id = $2")
            .bind(subscription_id)
            .bind(telegram_user_id)
            .execute(&mut *tx)
            .await
            .context("deleting subscription")?;
        if result.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        let chat_id: i64 =
            sqlx::query_scalar("SELECT dm_chat_id FROM users WHERE telegram_user_id = $1")
                .bind(telegram_user_id)
                .fetch_one(&mut *tx)
                .await
                .context("reading subscription owner private chat")?;
        cancel_unwanted_user_deliveries(&mut tx, chat_id, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn list_subscriptions(&self, telegram_user_id: i64) -> Result<Vec<SubscriptionItem>> {
        let rows = sqlx::query_as::<_, SubscriptionItemRow>(
            r#"
            SELECT
                s.id,
                s.enabled,
                s.merchant_id,
                s.source_id,
                s.offer_id,
                COALESCE(m.name, src.label, o.name) AS target_title,
                CASE
                    WHEN s.merchant_id IS NOT NULL THEN m.enabled
                    WHEN s.source_id IS NOT NULL THEN src.enabled AND m_src.enabled
                    WHEN s.offer_id IS NOT NULL THEN o.active AND m_offer.enabled
                    ELSE FALSE
                END AS available
            FROM subscriptions s
            LEFT JOIN merchants m ON m.id = s.merchant_id
            LEFT JOIN sources src ON src.id = s.source_id
            LEFT JOIN merchants m_src ON m_src.id = src.merchant_id
            LEFT JOIN offers o ON o.id = s.offer_id
            LEFT JOIN merchants m_offer ON m_offer.id = o.merchant_id
            WHERE s.user_id = $1
            ORDER BY s.id
            "#,
        )
        .bind(telegram_user_id)
        .fetch_all(&self.pool)
        .await
        .context("listing subscriptions")?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let (target_kind, target_id) = if let Some(id) = row.merchant_id {
                    ("merchant".to_owned(), id)
                } else if let Some(id) = row.source_id {
                    ("source".to_owned(), id)
                } else {
                    ("offer".to_owned(), row.offer_id.unwrap_or_default())
                };
                SubscriptionItem {
                    id: row.id,
                    enabled: row.enabled,
                    target_kind,
                    target_id,
                    target_title: row.target_title.unwrap_or_else(|| {
                        format!(
                            "target({},{},{})",
                            row.merchant_id.unwrap_or_default(),
                            row.source_id.unwrap_or_default(),
                            row.offer_id.unwrap_or_default()
                        )
                    }),
                    available: row.available.unwrap_or(false),
                }
            })
            .collect())
    }

    pub async fn list_enabled_merchants(&self) -> Result<Vec<MerchantOption>> {
        let rows = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT id, slug, name FROM merchants WHERE enabled ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await
        .context("listing enabled merchants")?;
        Ok(rows
            .into_iter()
            .map(|(id, slug, name)| MerchantOption { id, slug, name })
            .collect())
    }

    pub async fn list_enabled_merchants_page(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<MerchantOption>> {
        let rows = sqlx::query_as::<_, (i64, String, String)>(
            r#"
            SELECT id, slug, name
            FROM merchants
            WHERE enabled
              AND (
                  $1 = ''
                  OR name ILIKE '%' || $1 || '%'
                  OR slug ILIKE '%' || $1 || '%'
              )
            ORDER BY name ASC, id ASC
            LIMIT $2 OFFSET $3
            "#,
        )
        .bind(query)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .context("listing filtered merchants")?;
        Ok(rows
            .into_iter()
            .map(|(id, slug, name)| MerchantOption { id, slug, name })
            .collect())
    }

    pub async fn list_enabled_sources(&self, merchant_id: i64) -> Result<Vec<SourceOption>> {
        let rows = sqlx::query_as::<_, (i64, String)>(
            r#"
            SELECT s.id, s.label
            FROM sources s
            JOIN merchants m ON m.id = s.merchant_id
            WHERE s.merchant_id = $1 AND s.enabled AND m.enabled
            ORDER BY s.id
            "#,
        )
        .bind(merchant_id)
        .fetch_all(&self.pool)
        .await
        .context("listing enabled sources")?;
        Ok(rows
            .into_iter()
            .map(|(id, label)| SourceOption { id, label })
            .collect())
    }

    pub async fn enabled_source_detail(&self, source_id: i64) -> Result<Option<SourceDetail>> {
        sqlx::query_as::<_, SourceDetail>(
            r#"
            SELECT
                s.id, s.merchant_id, m.name AS merchant_name, s.label,
                s.health, s.last_success_at
            FROM sources s
            JOIN merchants m ON m.id = s.merchant_id
            WHERE s.id = $1 AND s.enabled AND m.enabled
            "#,
        )
        .bind(source_id)
        .fetch_optional(&self.pool)
        .await
        .context("reading enabled source detail")
    }

    pub async fn list_offers_for_source(&self, source_id: i64) -> Result<Vec<OfferOption>> {
        sqlx::query_as::<_, OfferOption>(
            r#"
            SELECT
                o.id,
                o.external_id,
                o.name,
                o.canonical_url,
                o.active,
                os.stock_state,
                os.stock_quantity,
                os.last_verified_at,
                o.attributes->>'price_text' AS price_text
            FROM offers o
            JOIN source_offers so ON so.offer_id = o.id
            JOIN offer_state os ON os.offer_id = o.id
            WHERE so.source_id = $1 AND so.visible
            ORDER BY o.id
            "#,
        )
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("listing offers for source")
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn list_offers_for_source_page(
        &self,
        source_id: i64,
        query: &str,
        status: &str,
        sort: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<OfferOption>> {
        let order_by = match sort {
            "name" => "o.name ASC, o.id ASC",
            "name_desc" => "o.name DESC, o.id DESC",
            "stock" => {
                "CASE os.stock_state WHEN 'in_stock' THEN 0 WHEN 'unknown' THEN 1 ELSE 2 END, o.id ASC"
            }
            "quantity" => "os.stock_quantity DESC NULLS LAST, o.id ASC",
            "recent" => "os.last_verified_at DESC NULLS LAST, o.id ASC",
            _ => "o.id ASC",
        };
        let status_filter = match status {
            "in_stock" => "AND os.stock_state = 'in_stock'",
            "out_of_stock" => "AND os.stock_state = 'out_of_stock'",
            "unknown" => "AND os.stock_state = 'unknown'",
            _ => "",
        };
        let sql = format!(
            r#"
            SELECT
                o.id,
                o.external_id,
                o.name,
                o.canonical_url,
                o.active,
                os.stock_state,
                os.stock_quantity,
                os.last_verified_at,
                o.attributes->>'price_text' AS price_text
            FROM offers o
            JOIN source_offers so ON so.offer_id = o.id
            JOIN offer_state os ON os.offer_id = o.id
            WHERE so.source_id = $1
              AND so.visible
              AND o.active
              {status_filter}
              AND (
                  $2 = ''
                  OR o.name ILIKE '%' || $2 || '%'
                  OR o.external_id ILIKE '%' || $2 || '%'
              )
            ORDER BY {order_by}
            LIMIT $3 OFFSET $4
            "#
        );
        sqlx::query_as::<_, OfferOption>(&sql)
            .bind(source_id)
            .bind(query)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
            .context("listing filtered offers for source")
    }

    pub async fn offer_detail_with_history(
        &self,
        offer_id: i64,
        history_limit: i64,
    ) -> Result<Option<(OfferOption, Vec<OfferHistoryItem>)>> {
        let offer = sqlx::query_as::<_, OfferOption>(
            r#"
            SELECT
                o.id,
                o.external_id,
                o.name,
                o.canonical_url,
                o.active,
                os.stock_state,
                os.stock_quantity,
                os.last_verified_at,
                o.attributes->>'price_text' AS price_text
            FROM offers o
            JOIN offer_state os ON os.offer_id = o.id
            WHERE o.id = $1
              AND o.active
              AND EXISTS (
                  SELECT 1
                  FROM source_offers so
                  JOIN sources src ON src.id = so.source_id
                  JOIN merchants m ON m.id = src.merchant_id
                  WHERE so.offer_id = o.id
                    AND so.visible
                    AND src.enabled
                    AND m.enabled
              )
            "#,
        )
        .bind(offer_id)
        .fetch_optional(&self.pool)
        .await
        .context("reading visible offer detail")?;
        let Some(offer) = offer else {
            return Ok(None);
        };
        let history = sqlx::query_as::<_, OfferHistoryItem>(
            r#"
            SELECT observed_at, stock_state, stock_quantity, price_text
            FROM offer_history
            WHERE offer_id = $1
            ORDER BY observed_at DESC, id DESC
            LIMIT $2
            "#,
        )
        .bind(offer_id)
        .bind(history_limit)
        .fetch_all(&self.pool)
        .await
        .context("reading offer history")?;
        Ok(Some((offer, history)))
    }
}

// ---------------------------------------------------------------------------
// Administrator queries and writes
// ---------------------------------------------------------------------------

impl Store {
    pub async fn merchant_exists(&self, slug: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merchants WHERE slug = $1)")
            .bind(slug)
            .fetch_one(&self.pool)
            .await
            .context("checking merchant slug")
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn admin_add_whmcs_merchant(
        &self,
        admin_user_id: i64,
        slug: &str,
        name: &str,
        url: &str,
        label: &str,
        defaults: &SourceDefaults,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let merchant_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO merchants (slug, name, adapter_key, enabled, created_at, updated_at)
            VALUES ($1, $2, 'whmcs', TRUE, $3, $3)
            RETURNING id
            "#,
        )
        .bind(slug)
        .bind(name)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .with_context(|| format!("inserting merchant {slug}"))?;

        sqlx::query(
            r#"
            INSERT INTO sources (
                merchant_id, kind, url, label, enabled, interval_seconds,
                jitter_seconds, confirmations_required,
                restock_cooldown_seconds, next_check_at, created_at, updated_at
            )
            VALUES ($1, 'listing', $2, $3, TRUE, $4, $5, $6, $7, $8, $8, $8)
            "#,
        )
        .bind(merchant_id)
        .bind(url)
        .bind(label)
        .bind(defaults.interval_seconds)
        .bind(defaults.jitter_seconds)
        .bind(defaults.confirmations_required)
        .bind(defaults.restock_cooldown_seconds)
        .bind(now)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("inserting initial source for merchant {slug}"))?;

        write_admin_audit(
            &mut tx,
            admin_user_id,
            "merchant.add",
            "merchant",
            slug,
            json!({"adapter": "whmcs", "url": url, "label": label}),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(merchant_id)
    }

    pub async fn admin_set_merchant_enabled(
        &self,
        admin_user_id: i64,
        slug: &str,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let merchant_id: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE merchants
            SET enabled = $2, updated_at = $3
            WHERE slug = $1
            RETURNING id
            "#,
        )
        .bind(slug)
        .bind(enabled)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(id) = merchant_id {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                if enabled {
                    "merchant.enable"
                } else {
                    "merchant.disable"
                },
                "merchant",
                slug,
                json!({"merchant_id": id, "enabled": enabled}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(merchant_id)
    }

    pub async fn list_merchants_for_admin(&self) -> Result<Vec<MerchantSummary>> {
        sqlx::query_as::<_, MerchantSummary>(
            r#"
            SELECT
                m.id, m.slug, m.name, m.adapter_key, m.enabled,
                (SELECT count(*) FROM sources s WHERE s.merchant_id = m.id) AS source_count
            FROM merchants m
            ORDER BY m.id
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("listing merchants for admin")
    }

    pub async fn list_source_health(&self) -> Result<Vec<SourceSummary>> {
        sqlx::query_as::<_, SourceSummary>(
            r#"
            SELECT
                s.id, s.merchant_id, m.name AS merchant_name, s.url, s.label,
                s.interval_seconds, s.jitter_seconds,
                s.health, s.enabled, s.last_attempt_at, s.last_success_at,
                s.consecutive_failures, s.last_error_kind
            FROM sources s
            JOIN merchants m ON m.id = s.merchant_id
            ORDER BY m.id, s.id
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("listing source health")
    }

    pub async fn merchant_id_by_slug(&self, slug: &str) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT id FROM merchants WHERE slug = $1")
            .bind(slug)
            .fetch_optional(&self.pool)
            .await
            .context("looking up merchant by slug")
    }

    pub async fn source_url_exists(&self, merchant_id: i64, url: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sources WHERE merchant_id = $1 AND url = $2)",
        )
        .bind(merchant_id)
        .bind(url)
        .fetch_one(&self.pool)
        .await
        .context("checking duplicate source URL")
    }

    pub async fn source_url_conflicts(&self, source_id: i64, url: &str) -> Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM sources other
                JOIN sources current ON current.id = $1
                WHERE other.merchant_id = current.merchant_id
                  AND other.url = $2
                  AND other.id <> current.id
            )
            "#,
        )
        .bind(source_id)
        .bind(url)
        .fetch_one(&self.pool)
        .await
        .context("checking conflicting source URL")
    }

    pub async fn source_has_active_lease(
        &self,
        source_id: i64,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sources WHERE id = $1 AND locked_until IS NOT NULL AND locked_until > $2)",
        )
        .bind(source_id)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .context("checking source lease")
    }

    pub async fn merchant_has_active_source_lease(
        &self,
        slug: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM merchants m
                JOIN sources s ON s.merchant_id = m.id
                WHERE m.slug = $1
                  AND s.locked_until IS NOT NULL
                  AND s.locked_until > $2
            )
            "#,
        )
        .bind(slug)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .context("checking merchant source lease")
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn admin_add_source(
        &self,
        admin_user_id: i64,
        merchant_id: i64,
        merchant_slug: &str,
        url: &str,
        label: &str,
        defaults: &SourceDefaults,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let source_id: i64 = sqlx::query_scalar(
            r#"
            INSERT INTO sources (
                merchant_id, kind, url, label, enabled, interval_seconds,
                jitter_seconds, confirmations_required,
                restock_cooldown_seconds, next_check_at, created_at, updated_at
            )
            VALUES ($1, 'listing', $2, $3, TRUE, $4, $5, $6, $7, $8, $8, $8)
            RETURNING id
            "#,
        )
        .bind(merchant_id)
        .bind(url)
        .bind(label)
        .bind(defaults.interval_seconds)
        .bind(defaults.jitter_seconds)
        .bind(defaults.confirmations_required)
        .bind(defaults.restock_cooldown_seconds)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .with_context(|| format!("inserting source for merchant {merchant_slug}"))?;
        write_admin_audit(
            &mut tx,
            admin_user_id,
            "source.add",
            "source",
            &source_id.to_string(),
            json!({
                "merchant_id": merchant_id,
                "merchant_slug": merchant_slug,
                "url": url,
                "label": label,
            }),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(source_id)
    }

    pub async fn admin_set_source_enabled(
        &self,
        admin_user_id: i64,
        source_id: i64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let updated: Option<i64> = sqlx::query_scalar(
            "UPDATE sources SET enabled = $2, updated_at = $3 WHERE id = $1 RETURNING id",
        )
        .bind(source_id)
        .bind(enabled)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .context("updating source enabled state")?;
        if let Some(id) = updated {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                if enabled {
                    "source.enable"
                } else {
                    "source.disable"
                },
                "source",
                &id.to_string(),
                json!({"enabled": enabled}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn admin_set_source_interval(
        &self,
        admin_user_id: i64,
        source_id: i64,
        interval_seconds: i32,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let updated: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE sources
            SET interval_seconds = $2,
                jitter_seconds = LEAST(jitter_seconds, $2),
                next_check_at = $3 + make_interval(secs => $2),
                updated_at = $3
            WHERE id = $1
            RETURNING id
            "#,
        )
        .bind(source_id)
        .bind(interval_seconds)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .context("updating source interval")?;
        if let Some(id) = updated {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "source.interval",
                "source",
                &id.to_string(),
                json!({"interval_seconds": interval_seconds}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn admin_set_source_url(
        &self,
        admin_user_id: i64,
        source_id: i64,
        url: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let updated: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE sources
            SET url = $2,
                health = 'unknown',
                last_error_kind = NULL,
                last_error_at = NULL,
                consecutive_failures = 0,
                last_check_summary = NULL,
                next_check_at = $3,
                updated_at = $3
            WHERE id = $1
            RETURNING id
            "#,
        )
        .bind(source_id)
        .bind(url)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .context("updating source URL")?;
        if let Some(id) = updated {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "source.url",
                "source",
                &id.to_string(),
                json!({"url": url}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn admin_delete_source(
        &self,
        admin_user_id: i64,
        source_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let deleted: Option<i64> =
            sqlx::query_scalar("DELETE FROM sources WHERE id = $1 RETURNING id")
                .bind(source_id)
                .fetch_optional(&mut *tx)
                .await
                .context("deleting source")?;
        if let Some(id) = deleted {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "source.remove",
                "source",
                &id.to_string(),
                json!({"cascade": true}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn admin_delete_merchant(
        &self,
        admin_user_id: i64,
        slug: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let deleted: Option<i64> =
            sqlx::query_scalar("DELETE FROM merchants WHERE slug = $1 RETURNING id")
                .bind(slug)
                .fetch_optional(&mut *tx)
                .await
                .context("deleting merchant")?;
        if let Some(id) = deleted {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "merchant.remove",
                "merchant",
                slug,
                json!({"merchant_id": id, "cascade": true}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    /// Insert or re-enable a channel binding after the Bot layer has verified
    /// the channel type and post permission through Telegram.
    pub async fn upsert_channel_binding(
        &self,
        admin_user_id: i64,
        channel_chat_id: i64,
        title: &str,
        target: SubscriptionTarget,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO channels (
                telegram_chat_id, title, enabled, permission_ok,
                last_verified_at, created_at, updated_at
            )
            VALUES ($1, $2, TRUE, TRUE, $3, $3, $3)
            ON CONFLICT (telegram_chat_id)
            DO UPDATE SET
                title = EXCLUDED.title,
                enabled = TRUE,
                permission_ok = TRUE,
                last_verified_at = EXCLUDED.last_verified_at,
                last_error_kind = NULL,
                last_error_at = NULL,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(channel_chat_id)
        .bind(title)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("upserting verified channel")?;

        let binding_id: i64 = match target {
            SubscriptionTarget::Merchant(merchant_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO channel_subscriptions (
                        channel_chat_id, merchant_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (channel_chat_id, merchant_id)
                        WHERE merchant_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(channel_chat_id)
                .bind(merchant_id)
                .bind(now)
                .fetch_one(&mut *tx)
                .await
            }
            SubscriptionTarget::Source(source_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO channel_subscriptions (
                        channel_chat_id, source_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (channel_chat_id, source_id)
                        WHERE source_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(channel_chat_id)
                .bind(source_id)
                .bind(now)
                .fetch_one(&mut *tx)
                .await
            }
            SubscriptionTarget::Offer(offer_id) => {
                sqlx::query_scalar(
                    r#"
                    INSERT INTO channel_subscriptions (
                        channel_chat_id, offer_id, enabled, created_at, updated_at
                    )
                    VALUES ($1, $2, TRUE, $3, $3)
                    ON CONFLICT (channel_chat_id, offer_id)
                        WHERE offer_id IS NOT NULL
                    DO UPDATE SET enabled = TRUE, updated_at = EXCLUDED.updated_at
                    RETURNING id
                    "#,
                )
                .bind(channel_chat_id)
                .bind(offer_id)
                .bind(now)
                .fetch_one(&mut *tx)
                .await
            }
        }
        .context("upserting channel subscription")?;

        write_admin_audit(
            &mut tx,
            admin_user_id,
            "channel.bind",
            "channel",
            &channel_chat_id.to_string(),
            json!({
                "binding_id": binding_id,
                "title": title,
                "target_kind": target.kind(),
                "target_id": target.id()
            }),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(binding_id)
    }

    pub async fn admin_unbind_channel(
        &self,
        admin_user_id: i64,
        binding_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        let channel_chat_id: Option<i64> = sqlx::query_scalar(
            "DELETE FROM channel_subscriptions WHERE id = $1 RETURNING channel_chat_id",
        )
        .bind(binding_id)
        .fetch_optional(&mut *tx)
        .await
        .context("deleting channel subscription")?;
        let Some(channel_chat_id) = channel_chat_id else {
            tx.rollback().await?;
            return Ok(None);
        };
        cancel_unwanted_channel_deliveries(&mut tx, channel_chat_id, now).await?;
        write_admin_audit(
            &mut tx,
            admin_user_id,
            "channel.unbind",
            "channel_binding",
            &binding_id.to_string(),
            json!({"channel_chat_id": channel_chat_id}),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(Some(channel_chat_id))
    }

    pub async fn admin_enable_channel(
        &self,
        admin_user_id: i64,
        channel_chat_id: i64,
        title: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let updated: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE channels
            SET title = $2,
                enabled = TRUE,
                permission_ok = TRUE,
                last_verified_at = $3,
                last_error_kind = NULL,
                last_error_at = NULL,
                updated_at = $3
            WHERE telegram_chat_id = $1
            RETURNING telegram_chat_id
            "#,
        )
        .bind(channel_chat_id)
        .bind(title)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .context("re-enabling verified channel")?;
        if updated.is_some() {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "channel.enable",
                "channel",
                &channel_chat_id.to_string(),
                json!({"title": title}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(updated.is_some())
    }

    /// Administratively pause a channel without claiming a Telegram permission
    /// failure. Pending channel deliveries are canceled because the channel is
    /// no longer enabled; re-enabling still requires Telegram verification.
    pub async fn admin_disable_channel(
        &self,
        admin_user_id: i64,
        channel_chat_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        let mut tx = self.pool.begin().await?;
        let title: Option<String> =
            sqlx::query_scalar("SELECT title FROM channels WHERE telegram_chat_id = $1 FOR UPDATE")
                .bind(channel_chat_id)
                .fetch_optional(&mut *tx)
                .await
                .context("locking channel for administrative disable")?;
        let Some(title) = title else {
            tx.rollback().await?;
            return Ok(None);
        };
        sqlx::query(
            "UPDATE channels SET enabled = FALSE, updated_at = $2 WHERE telegram_chat_id = $1",
        )
        .bind(channel_chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("administratively disabling channel")?;
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = 'channel_disabled',
                last_error_at = $2
            WHERE destination_kind = 'channel'
              AND destination_chat_id = $1
              AND status = 'pending'
            "#,
        )
        .bind(channel_chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("canceling pending deliveries for a disabled channel")?;
        write_admin_audit(
            &mut tx,
            admin_user_id,
            "channel.disable",
            "channel",
            &channel_chat_id.to_string(),
            json!({"title": title}),
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(Some(title))
    }

    pub async fn list_channel_bindings(&self) -> Result<Vec<ChannelBindingSummary>> {
        sqlx::query_as::<_, ChannelBindingSummary>(
            r#"
            SELECT
                cs.id AS binding_id,
                c.telegram_chat_id AS channel_chat_id,
                c.title,
                c.enabled AS channel_enabled,
                c.permission_ok,
                CASE
                    WHEN cs.merchant_id IS NOT NULL THEN 'merchant'
                    WHEN cs.source_id IS NOT NULL THEN 'source'
                    ELSE 'offer'
                END AS target_kind,
                COALESCE(m.name, src.label, o.name) AS target_title
            FROM channel_subscriptions cs
            JOIN channels c ON c.telegram_chat_id = cs.channel_chat_id
            LEFT JOIN merchants m ON m.id = cs.merchant_id
            LEFT JOIN sources src ON src.id = cs.source_id
            LEFT JOIN offers o ON o.id = cs.offer_id
            WHERE cs.enabled
            ORDER BY c.telegram_chat_id, cs.id
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("listing channel bindings")
    }

    pub async fn queue_stats(&self) -> Result<QueueStats> {
        sqlx::query_as::<_, QueueStats>(
            r#"
            SELECT
                count(*) FILTER (WHERE status = 'pending') AS pending,
                count(*) FILTER (WHERE status = 'sending') AS sending,
                count(*) FILTER (WHERE status = 'dead') AS dead,
                count(*) FILTER (WHERE status = 'canceled') AS canceled,
                (
                    SELECT count(*) FROM admin_alerts
                    WHERE status = 'pending'
                ) AS admin_alerts_pending,
                (
                    SELECT count(*) FROM admin_alerts
                    WHERE status = 'sending'
                ) AS admin_alerts_sending,
                (
                    SELECT count(*) FROM admin_alerts
                    WHERE status = 'dead'
                ) AS admin_alerts_dead,
                min(next_attempt_at) FILTER (WHERE status = 'pending') AS oldest_pending_at
            FROM deliveries
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .context("reading delivery queue stats")
    }

    async fn prune_expired_admin_auth(&self, now: DateTime<Utc>) -> Result<()> {
        sqlx::query("DELETE FROM admin_login_tokens WHERE expires_at <= $1 OR used_at IS NOT NULL")
            .bind(now)
            .execute(&self.pool)
            .await
            .context("pruning expired admin login tokens")?;
        sqlx::query("DELETE FROM admin_sessions WHERE expires_at <= $1")
            .bind(now)
            .execute(&self.pool)
            .await
            .context("pruning expired admin sessions")?;
        Ok(())
    }

    pub async fn create_admin_login_token(
        &self,
        admin_user_id: i64,
        token_hash: &[u8],
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        self.prune_expired_admin_auth(now).await?;
        sqlx::query(
            r#"
            INSERT INTO admin_login_tokens (
                admin_user_id, token_hash, created_at, expires_at
            )
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(admin_user_id)
        .bind(token_hash)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await
        .context("creating admin login token")?;
        Ok(())
    }

    /// Atomically consume a login token. A token that is expired, already used,
    /// or unknown returns `None`.
    pub async fn consume_admin_login_token(
        &self,
        token_hash: &[u8],
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        sqlx::query_scalar::<_, i64>(
            r#"
            UPDATE admin_login_tokens
            SET used_at = $2
            WHERE token_hash = $1
              AND used_at IS NULL
              AND expires_at > $2
            RETURNING admin_user_id
            "#,
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .context("consuming admin login token")
    }

    pub async fn create_admin_session(
        &self,
        admin_user_id: i64,
        session_hash: &[u8],
        csrf_token: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        max_sessions: i64,
    ) -> Result<i64> {
        self.prune_expired_admin_auth(now).await?;
        let mut tx = self.pool.begin().await?;
        let id = sqlx::query_scalar::<_, i64>(
            r#"
            INSERT INTO admin_sessions (
                admin_user_id, session_hash, csrf_token, created_at, expires_at
            )
            VALUES ($1, $2, $3, $4, $5)
            RETURNING id
            "#,
        )
        .bind(admin_user_id)
        .bind(session_hash)
        .bind(csrf_token)
        .bind(now)
        .bind(expires_at)
        .fetch_one(&mut *tx)
        .await
        .context("creating admin session")?;
        sqlx::query(
            r#"
            DELETE FROM admin_sessions
            WHERE admin_user_id = $1
              AND id NOT IN (
                  SELECT id
                  FROM admin_sessions
                  WHERE admin_user_id = $1
                  ORDER BY created_at DESC, id DESC
                  LIMIT $2
              )
            "#,
        )
        .bind(admin_user_id)
        .bind(max_sessions)
        .execute(&mut *tx)
        .await
        .context("enforcing admin session limit")?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn admin_session_by_hash(
        &self,
        session_hash: &[u8],
        now: DateTime<Utc>,
    ) -> Result<Option<AdminSession>> {
        sqlx::query_as::<_, AdminSession>(
            r#"
            SELECT id, admin_user_id, csrf_token, expires_at
            FROM admin_sessions
            WHERE session_hash = $1
              AND expires_at > $2
            "#,
        )
        .bind(session_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .context("reading admin session")
    }

    pub async fn delete_admin_session(&self, session_hash: &[u8]) -> Result<bool> {
        let deleted = sqlx::query("DELETE FROM admin_sessions WHERE session_hash = $1")
            .bind(session_hash)
            .execute(&self.pool)
            .await
            .context("revoking admin session")?
            .rows_affected();
        Ok(deleted > 0)
    }

    pub async fn delete_admin_sessions_for_admin(
        &self,
        admin_user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let deleted = sqlx::query("DELETE FROM admin_sessions WHERE admin_user_id = $1")
            .bind(admin_user_id)
            .execute(&mut *tx)
            .await
            .context("revoking all admin sessions")?
            .rows_affected();
        if deleted > 0 {
            write_admin_audit(
                &mut tx,
                admin_user_id,
                "admin.sessions.revoke_all",
                "admin_user",
                &admin_user_id.to_string(),
                json!({"sessions_revoked": deleted}),
                now,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(deleted)
    }

    pub async fn recent_admin_audit(&self, limit: i64) -> Result<Vec<AdminAuditEntry>> {
        sqlx::query_as::<_, AdminAuditEntry>(
            r#"
            SELECT id, admin_user_id, action, target_type, target_id, details, created_at
            FROM admin_audit
            ORDER BY created_at DESC, id DESC
            LIMIT $1
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("reading recent admin audit")
    }

    /// Remove terminal delivery/alert history and old administrator audit rows
    /// older than the retention window. Pending/sending work, users,
    /// subscriptions, channels, offers, state, and events are never deleted.
    pub async fn prune_terminal_records(
        &self,
        now: DateTime<Utc>,
        retention_days: u64,
    ) -> Result<PruneReport> {
        if !(1..=36_500).contains(&retention_days) {
            return Err(anyhow!("retention_days must be between 1 and 36500"));
        }
        let cutoff = now - chrono::Duration::days(retention_days as i64);
        let mut tx = self.pool.begin().await?;
        let deliveries_deleted = sqlx::query(
            r#"
            DELETE FROM deliveries
            WHERE status IN ('sent', 'canceled', 'dead')
              AND COALESCE(sent_at, last_error_at, created_at) < $1
            "#,
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .context("pruning terminal deliveries")?
        .rows_affected();
        let admin_alerts_deleted = sqlx::query(
            r#"
            DELETE FROM admin_alerts
            WHERE status IN ('sent', 'canceled', 'dead')
              AND COALESCE(sent_at, last_error_at, created_at) < $1
            "#,
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await
        .context("pruning terminal administrator alerts")?
        .rows_affected();
        let admin_audit_deleted = sqlx::query("DELETE FROM admin_audit WHERE created_at < $1")
            .bind(cutoff)
            .execute(&mut *tx)
            .await
            .context("pruning old administrator audit rows")?
            .rows_affected();
        tx.commit().await?;
        Ok(PruneReport {
            cutoff,
            deliveries_deleted,
            admin_alerts_deleted,
            admin_audit_deleted,
        })
    }
}

async fn write_admin_audit(
    tx: &mut Transaction<'_, Postgres>,
    admin_user_id: i64,
    action: &str,
    target_type: &str,
    target_id: &str,
    details: Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO admin_audit (
            admin_user_id, action, target_type, target_id, details, created_at
        )
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(admin_user_id)
    .bind(action)
    .bind(target_type)
    .bind(target_id)
    .bind(Json(details))
    .bind(now)
    .execute(&mut **tx)
    .await
    .context("writing admin audit")?;
    Ok(())
}

async fn insert_admin_alerts_tx(
    tx: &mut Transaction<'_, Postgres>,
    recipient_chat_ids: &[i64],
    kind: &str,
    dedupe_key: Option<&str>,
    message: &str,
    now: DateTime<Utc>,
) -> Result<usize> {
    let mut seen = HashSet::new();
    let mut inserted = 0usize;
    for recipient_chat_id in recipient_chat_ids {
        if !seen.insert(*recipient_chat_id) {
            continue;
        }
        // Only reachable, registered administrator chats can receive alerts.
        // This also makes /delete_me stop future administrator alerts and
        // avoids queuing messages Telegram cannot deliver.
        let reachable: Option<bool> =
            sqlx::query_scalar("SELECT dm_reachable FROM users WHERE dm_chat_id = $1")
                .bind(recipient_chat_id)
                .fetch_optional(&mut **tx)
                .await
                .context("checking administrator alert recipient")?;
        if reachable != Some(true) {
            continue;
        }
        if let Some(dedupe_key) = dedupe_key {
            let already_exists: bool = sqlx::query_scalar(
                r#"
                SELECT EXISTS(
                    SELECT 1
                    FROM admin_alerts
                    WHERE recipient_chat_id = $1 AND dedupe_key = $2
                )
                "#,
            )
            .bind(recipient_chat_id)
            .bind(dedupe_key)
            .fetch_one(&mut **tx)
            .await
            .context("checking administrator alert dedupe key")?;
            if already_exists {
                continue;
            }
        }
        sqlx::query(
            r#"
            INSERT INTO admin_alerts (
                recipient_chat_id, kind, dedupe_key, message, created_at
            )
            VALUES ($1, $2, $3, $4, $5)
            "#,
        )
        .bind(recipient_chat_id)
        .bind(kind)
        .bind(dedupe_key)
        .bind(message)
        .bind(now)
        .execute(&mut **tx)
        .await
        .context("inserting administrator alert")?;
        inserted += 1;
    }
    Ok(inserted)
}

/// Cancel pending private-chat deliveries that no longer match any enabled
/// subscription of the destination user. This runs in the same transaction as
/// the subscription mutation, so a later re-subscribe cannot revive an event
/// that was already canceled. The union of all enabled subscriptions is
/// preserved: a delivery stays pending while at least one subscription still
/// covers it (for example, a paused offer subscription while a merchant
/// subscription remains active).
async fn cancel_unwanted_user_deliveries(
    tx: &mut Transaction<'_, Postgres>,
    chat_id: i64,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE deliveries d
        SET status = 'canceled',
            locked_until = NULL,
            last_error_kind = 'subscription_inactive',
            last_error_at = $2
        FROM events e, offers o, merchants m
        WHERE d.event_id = e.id
          AND e.offer_id = o.id
          AND o.merchant_id = m.id
          AND d.status = 'pending'
          AND d.destination_kind = 'user_dm'
          AND d.destination_chat_id = $1
          AND NOT (
              m.enabled
              AND o.active
              AND EXISTS (
                  SELECT 1
                  FROM users u
                  WHERE u.dm_chat_id = d.destination_chat_id
                    AND u.dm_reachable
                    AND EXISTS (
                        SELECT 1
                        FROM subscriptions s
                        WHERE s.user_id = u.telegram_user_id
                          AND s.enabled
                          AND (
                              s.merchant_id = o.merchant_id
                              OR s.offer_id = o.id
                              OR (
                                  s.source_id IS NOT NULL
                                  AND EXISTS (
                                      SELECT 1
                                      FROM source_offers so
                                      JOIN sources src ON src.id = so.source_id
                                      WHERE so.source_id = s.source_id
                                        AND so.offer_id = o.id
                                        AND so.visible
                                        AND src.enabled
                                        AND src.merchant_id = o.merchant_id
                                  )
                              )
                          )
                    )
              )
          )
        "#,
    )
    .bind(chat_id)
    .bind(now)
    .execute(&mut **tx)
    .await
    .context("canceling deliveries whose subscriptions became inactive")?;
    Ok(())
}

/// Cancel pending channel deliveries that no longer match an enabled binding
/// for the channel. Called when a binding is removed, before commit, so that
/// rebinding the channel cannot revive an old restock event.
async fn cancel_unwanted_channel_deliveries(
    tx: &mut Transaction<'_, Postgres>,
    channel_chat_id: i64,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE deliveries d
        SET status = 'canceled',
            locked_until = NULL,
            last_error_kind = 'subscription_inactive',
            last_error_at = $2
        FROM events e, offers o, merchants m
        WHERE d.event_id = e.id
          AND e.offer_id = o.id
          AND o.merchant_id = m.id
          AND d.status = 'pending'
          AND d.destination_kind = 'channel'
          AND d.destination_chat_id = $1
          AND NOT (
              m.enabled
              AND o.active
              AND EXISTS (
                  SELECT 1
                  FROM channels c
                  WHERE c.telegram_chat_id = d.destination_chat_id
                    AND c.enabled
                    AND c.permission_ok
                    AND EXISTS (
                        SELECT 1
                        FROM channel_subscriptions cs
                        WHERE cs.channel_chat_id = c.telegram_chat_id
                          AND cs.enabled
                          AND (
                              cs.merchant_id = o.merchant_id
                              OR cs.offer_id = o.id
                              OR (
                                  cs.source_id IS NOT NULL
                                  AND EXISTS (
                                      SELECT 1
                                      FROM source_offers so
                                      JOIN sources src ON src.id = so.source_id
                                      WHERE so.source_id = cs.source_id
                                        AND so.offer_id = o.id
                                        AND so.visible
                                        AND src.enabled
                                        AND src.merchant_id = o.merchant_id
                                  )
                              )
                          )
                    )
              )
          )
        "#,
    )
    .bind(channel_chat_id)
    .bind(now)
    .execute(&mut **tx)
    .await
    .context("canceling deliveries whose channel binding became inactive")?;
    Ok(())
}

fn format_utc(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%d %H:%M UTC").to_string()
}

// ---------------------------------------------------------------------------
// Delivery queue
// ---------------------------------------------------------------------------

impl Store {
    pub async fn claim_due_delivery(
        &self,
        now: DateTime<Utc>,
        lease_seconds: u64,
    ) -> Result<Option<DeliveryJob>> {
        sqlx::query_as::<_, DeliveryJob>(
            r#"
            WITH candidate AS (
                SELECT d.id
                FROM deliveries d
                WHERE (
                    d.status = 'pending' AND d.next_attempt_at <= $1
                ) OR (
                    d.status = 'sending'
                    AND d.locked_until IS NOT NULL
                    AND d.locked_until <= $1
                )
                ORDER BY d.next_attempt_at ASC, d.id ASC
                FOR UPDATE SKIP LOCKED
                LIMIT 1
            )
            UPDATE deliveries d
            SET status = 'sending',
                locked_until = $1 + make_interval(secs => $2::double precision)
            FROM candidate c, events e, offers o, merchants m
            WHERE d.id = c.id
              AND e.id = d.event_id
              AND o.id = e.offer_id
              AND m.id = o.merchant_id
            RETURNING
                d.id AS delivery_id,
                d.event_id,
                d.destination_chat_id AS chat_id,
                d.destination_kind,
                d.attempts,
                e.offer_id,
                o.name AS offer_name,
                o.canonical_url AS offer_url,
                o.attributes,
                m.name AS merchant_name,
                e.occurred_at
            "#,
        )
        .bind(now)
        .bind(lease_seconds as f64)
        .fetch_optional(&self.pool)
        .await
        .context("claiming due delivery")
    }

    /// Recheck the destination and subscriptions immediately before sending.
    /// This is what makes delayed notifications safe after unsubscribe, pause,
    /// merchant disable, or subscription deletion.
    pub async fn delivery_still_wanted(&self, delivery_id: i64) -> Result<bool> {
        let wanted: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM deliveries d
                JOIN events e ON e.id = d.event_id
                JOIN offers o ON o.id = e.offer_id
                JOIN merchants m ON m.id = o.merchant_id
                WHERE d.id = $1
                  AND m.enabled
                  AND o.active
                  AND (
                      (
                          d.destination_kind = 'user_dm'
                          AND EXISTS (
                              SELECT 1
                              FROM users u
                              WHERE u.dm_chat_id = d.destination_chat_id
                                AND u.dm_reachable
                                AND EXISTS (
                                    SELECT 1
                                    FROM subscriptions s
                                    WHERE s.user_id = u.telegram_user_id
                                      AND s.enabled
                                      AND (
                                          s.merchant_id = o.merchant_id
                                          OR s.offer_id = o.id
                                          OR (
                                              s.source_id IS NOT NULL
                                              AND EXISTS (
                                                  SELECT 1
                                                  FROM source_offers so
                                                  JOIN sources src ON src.id = so.source_id
                                                  WHERE so.source_id = s.source_id
                                                    AND so.offer_id = o.id
                                                    AND so.visible
                                                    AND src.enabled
                                                    AND src.merchant_id = o.merchant_id
                                              )
                                          )
                                      )
                                )
                          )
                      )
                      OR (
                          d.destination_kind = 'channel'
                          AND EXISTS (
                              SELECT 1
                              FROM channels c
                              WHERE c.telegram_chat_id = d.destination_chat_id
                                AND c.enabled
                                AND c.permission_ok
                                AND EXISTS (
                                    SELECT 1
                                    FROM channel_subscriptions cs
                                    WHERE cs.channel_chat_id = c.telegram_chat_id
                                      AND cs.enabled
                                      AND (
                                          cs.merchant_id = o.merchant_id
                                          OR cs.offer_id = o.id
                                          OR (
                                              cs.source_id IS NOT NULL
                                              AND EXISTS (
                                                  SELECT 1
                                                  FROM source_offers so
                                                  JOIN sources src ON src.id = so.source_id
                                                  WHERE so.source_id = cs.source_id
                                                    AND so.offer_id = o.id
                                                    AND so.visible
                                                    AND src.enabled
                                                    AND src.merchant_id = o.merchant_id
                                              )
                                          )
                                      )
                                )
                          )
                      )
                  )
            )
            "#,
        )
        .bind(delivery_id)
        .fetch_one(&self.pool)
        .await
        .context("rechecking delivery interest")?;
        Ok(wanted)
    }

    pub async fn mark_delivery_sent(
        &self,
        delivery_id: i64,
        telegram_message_id: i64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'sent',
                attempts = attempts + 1,
                locked_until = NULL,
                sent_at = $2,
                telegram_message_id = $3,
                last_error_kind = NULL,
                last_error_at = NULL,
                next_attempt_at = $2
            WHERE id = $1
            "#,
        )
        .bind(delivery_id)
        .bind(now)
        .bind(telegram_message_id)
        .execute(&self.pool)
        .await
        .context("marking delivery sent")?;
        Ok(())
    }

    pub async fn mark_delivery_retry(
        &self,
        delivery_id: i64,
        error_kind: &str,
        next_attempt_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'pending',
                attempts = attempts + 1,
                next_attempt_at = $2,
                locked_until = NULL,
                last_error_kind = $3,
                last_error_at = $4
            WHERE id = $1
            "#,
        )
        .bind(delivery_id)
        .bind(next_attempt_at)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("scheduling delivery retry")?;
        Ok(())
    }

    pub async fn mark_delivery_dead(
        &self,
        delivery_id: i64,
        error_kind: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'dead',
                attempts = attempts + 1,
                locked_until = NULL,
                last_error_kind = $2,
                last_error_at = $3
            WHERE id = $1
            "#,
        )
        .bind(delivery_id)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("marking delivery dead")?;
        Ok(())
    }

    pub async fn mark_delivery_canceled(
        &self,
        delivery_id: i64,
        error_kind: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = $2,
                last_error_at = $3
            WHERE id = $1
            "#,
        )
        .bind(delivery_id)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("canceling delivery")?;
        Ok(())
    }

    /// Mark the user's private-chat destination unreachable and cancel other
    /// pending messages for that chat. Existing subscriptions are retained so
    /// a later `/start` can resume delivery without rebuilding them.
    pub async fn mark_user_unreachable(&self, chat_id: i64, now: DateTime<Utc>) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE users SET dm_reachable = FALSE WHERE dm_chat_id = $1")
            .bind(chat_id)
            .execute(&mut *tx)
            .await
            .context("marking user unreachable")?;
        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = 'destination_unreachable',
                last_error_at = $2
            WHERE destination_chat_id = $1
              AND status = 'pending'
            "#,
        )
        .bind(chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("canceling other pending deliveries for unreachable destination")?;
        sqlx::query(
            r#"
            UPDATE admin_alerts
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = 'destination_unreachable',
                last_error_at = $2
            WHERE recipient_chat_id = $1
              AND status = 'pending'
            "#,
        )
        .bind(chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("canceling pending administrator alerts for unreachable destination")?;
        tx.commit().await?;
        Ok(())
    }

    /// Pause a channel after Telegram rejects posting, cancel its unsent
    /// deliveries, and enqueue exactly one alert for the incident.
    pub async fn mark_channel_unavailable(
        &self,
        channel_chat_id: i64,
        error_kind: &str,
        now: DateTime<Utc>,
        alert_admin_chat_ids: &[i64],
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let channel: Option<(String, bool, bool)> = sqlx::query_as(
            r#"
            SELECT title, enabled, permission_ok
            FROM channels
            WHERE telegram_chat_id = $1
            FOR UPDATE
            "#,
        )
        .bind(channel_chat_id)
        .fetch_optional(&mut *tx)
        .await
        .context("locking channel for unavailable transition")?;
        let Some((title, was_enabled, was_permitted)) = channel else {
            tx.rollback().await?;
            return Ok(false);
        };

        sqlx::query(
            r#"
            UPDATE channels
            SET enabled = FALSE,
                permission_ok = FALSE,
                last_error_kind = $2,
                last_error_at = $3,
                updated_at = $3
            WHERE telegram_chat_id = $1
            "#,
        )
        .bind(channel_chat_id)
        .bind(error_kind)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("marking channel unavailable")?;

        sqlx::query(
            r#"
            UPDATE deliveries
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = 'channel_unavailable',
                last_error_at = $2
            WHERE destination_kind = 'channel'
              AND destination_chat_id = $1
              AND status = 'pending'
            "#,
        )
        .bind(channel_chat_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("canceling pending channel deliveries")?;

        if was_enabled || was_permitted {
            let message = format!(
                "频道发布不可用\n频道：{title}（{channel_chat_id}）\n错误：{error_kind}\n\n该频道已暂停，尚未发送的频道通知已取消。请确认 Bot 仍是频道管理员且有发帖权限，然后由管理员发送 /admin enable_channel {channel_chat_id} 恢复。"
            );
            insert_admin_alerts_tx(
                &mut tx,
                alert_admin_chat_ids,
                "channel_unavailable",
                None,
                &message,
                now,
            )
            .await?;
        }

        tx.commit().await?;
        Ok(true)
    }

    pub async fn enqueue_admin_alert(
        &self,
        recipient_chat_ids: &[i64],
        kind: &str,
        dedupe_key: Option<&str>,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        let inserted =
            insert_admin_alerts_tx(&mut tx, recipient_chat_ids, kind, dedupe_key, message, now)
                .await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// Dead-delivery alerts are aggregated per error class and destination
    /// kind in five-minute buckets to avoid an alert storm during an outage.
    pub async fn enqueue_dead_delivery_alert(
        &self,
        job: &DeliveryJob,
        error_kind: &str,
        alert_admin_chat_ids: &[i64],
        now: DateTime<Utc>,
    ) -> Result<usize> {
        if alert_admin_chat_ids.is_empty() {
            return Ok(0);
        }
        let bucket = now.timestamp().div_euclid(300);
        let dedupe_key = format!("dead:{}:{}:{bucket}", job.destination_kind, error_kind);
        let destination = if job.destination_kind == "channel" {
            "频道"
        } else {
            "私聊"
        };
        let message = format!(
            "投递进入死信\n类型：{destination}\n错误：{error_kind}\n商品：{} / {}\n目的地：{}\n投递 ID：{}\n事件 ID：{}\n\n同一类型和错误在 5 分钟内只会提醒一次。使用 /admin queue 查看队列统计。",
            job.merchant_name, job.offer_name, job.chat_id, job.delivery_id, job.event_id
        );
        let mut tx = self.pool.begin().await?;
        let inserted = insert_admin_alerts_tx(
            &mut tx,
            alert_admin_chat_ids,
            "delivery_dead",
            Some(&dedupe_key),
            &message,
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(inserted)
    }

    pub async fn claim_due_admin_alert(
        &self,
        now: DateTime<Utc>,
        lease_seconds: u64,
    ) -> Result<Option<AdminAlertJob>> {
        sqlx::query_as::<_, AdminAlertJob>(
            r#"
            WITH candidate AS (
                SELECT a.id
                FROM admin_alerts a
                WHERE (
                    a.status = 'pending' AND a.next_attempt_at <= $1
                ) OR (
                    a.status = 'sending'
                    AND a.locked_until IS NOT NULL
                    AND a.locked_until <= $1
                )
                ORDER BY a.next_attempt_at ASC, a.id ASC
                FOR UPDATE SKIP LOCKED
                LIMIT 1
            )
            UPDATE admin_alerts a
            SET status = 'sending',
                locked_until = $1 + make_interval(secs => $2::double precision)
            FROM candidate c
            WHERE a.id = c.id
            RETURNING
                a.id AS alert_id,
                a.recipient_chat_id,
                a.message,
                a.attempts
            "#,
        )
        .bind(now)
        .bind(lease_seconds as f64)
        .fetch_optional(&self.pool)
        .await
        .context("claiming due administrator alert")
    }

    pub async fn mark_admin_alert_sent(
        &self,
        alert_id: i64,
        telegram_message_id: i64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE admin_alerts
            SET status = 'sent',
                attempts = attempts + 1,
                locked_until = NULL,
                sent_at = $2,
                telegram_message_id = $3,
                last_error_kind = NULL,
                last_error_at = NULL
            WHERE id = $1
            "#,
        )
        .bind(alert_id)
        .bind(now)
        .bind(telegram_message_id)
        .execute(&self.pool)
        .await
        .context("marking administrator alert sent")?;
        Ok(())
    }

    pub async fn mark_admin_alert_retry(
        &self,
        alert_id: i64,
        error_kind: &str,
        next_attempt_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE admin_alerts
            SET status = 'pending',
                attempts = attempts + 1,
                next_attempt_at = $2,
                locked_until = NULL,
                last_error_kind = $3,
                last_error_at = $4
            WHERE id = $1
            "#,
        )
        .bind(alert_id)
        .bind(next_attempt_at)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("scheduling administrator alert retry")?;
        Ok(())
    }

    pub async fn mark_admin_alert_dead(
        &self,
        alert_id: i64,
        error_kind: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE admin_alerts
            SET status = 'dead',
                attempts = attempts + 1,
                locked_until = NULL,
                last_error_kind = $2,
                last_error_at = $3
            WHERE id = $1
            "#,
        )
        .bind(alert_id)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("marking administrator alert dead")?;
        Ok(())
    }

    /// An alert recipient is eligible only while that private chat still
    /// belongs to a reachable user who is present in the configured numeric
    /// administrator IDs. Queued alerts are rechecked before every send.
    pub async fn admin_alert_recipient_allowed(
        &self,
        recipient_chat_id: i64,
        admin_user_ids: &[i64],
    ) -> Result<bool> {
        let allowed: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM users u
                WHERE u.dm_chat_id = $1
                  AND u.dm_reachable
                  AND u.telegram_user_id = ANY($2)
            )
            "#,
        )
        .bind(recipient_chat_id)
        .bind(admin_user_ids)
        .fetch_one(&self.pool)
        .await
        .context("rechecking administrator alert recipient")?;
        Ok(allowed)
    }

    pub async fn cancel_admin_alert(
        &self,
        alert_id: i64,
        error_kind: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE admin_alerts
            SET status = 'canceled',
                locked_until = NULL,
                last_error_kind = $2,
                last_error_at = $3
            WHERE id = $1
            "#,
        )
        .bind(alert_id)
        .bind(error_kind)
        .bind(now)
        .execute(&self.pool)
        .await
        .context("canceling administrator alert")?;
        Ok(())
    }
}

/// Classify a fetch failure for storage. Access-control failures are marked
/// blocked, while transient and parse-adjacent failures are degraded.
pub fn fetch_error_health(error: &FetchError) -> &'static str {
    if error.is_access_blocked() {
        "blocked"
    } else {
        "degraded"
    }
}
