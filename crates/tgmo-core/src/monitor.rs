//! Monitor orchestration: claim one due source, load it through its adapter,
//! then commit either normalized observations or an explicit source failure.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use rand::Rng;
use thiserror::Error;
use url::Url;

use crate::{
    adapters::{AdapterError, AdapterRegistry},
    config::WorkerConfig,
    http::{FetchError, PageFetcher},
    store::{SourceJob, Store, fetch_error_health},
};

#[derive(Clone)]
pub struct Monitor {
    store: Store,
    fetcher: Arc<dyn PageFetcher>,
    adapters: AdapterRegistry,
    config: WorkerConfig,
    admin_user_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOutcome {
    Idle,
    Polled {
        source_id: i64,
        offers_seen: usize,
        events_created: usize,
        degraded: bool,
    },
    Failed {
        source_id: i64,
        error_kind: &'static str,
        health: &'static str,
    },
}

#[derive(Debug, Error)]
pub enum MonitorError {
    #[error("database operation failed: {0}")]
    Database(#[from] anyhow::Error),
}

impl Monitor {
    pub fn new(
        store: Store,
        fetcher: Arc<dyn PageFetcher>,
        adapters: AdapterRegistry,
        config: WorkerConfig,
        admin_user_ids: Vec<i64>,
    ) -> Self {
        Self {
            store,
            fetcher,
            adapters,
            config,
            admin_user_ids,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Claim and process at most one source. Fetch I/O occurs outside the
    /// database transaction held by the eventual state update.
    pub async fn process_one(&self, now: DateTime<Utc>) -> Result<ProcessOutcome, MonitorError> {
        let Some(job) = self
            .store
            .claim_due_source(now, self.config.source_lease_seconds)
            .await
            .map_err(MonitorError::Database)?
        else {
            return Ok(ProcessOutcome::Idle);
        };

        let url = match Url::parse(&job.url) {
            Ok(url) => url,
            Err(_) => {
                let error_kind = "invalid_source_url";
                let next = self.failure_schedule(&job, now, None, None);
                return self
                    .record_failure(
                        &job,
                        "degraded",
                        error_kind,
                        "source URL could not be parsed",
                        next,
                        now,
                    )
                    .await;
            }
        };

        let Some(adapter) = self.adapters.get(&job.adapter_key) else {
            let error_kind = "unsupported_adapter";
            let next = self.failure_schedule(&job, now, None, None);
            return self
                .record_failure(
                    &job,
                    "degraded",
                    error_kind,
                    &format!("no adapter registered for {}", job.adapter_key),
                    next,
                    now,
                )
                .await;
        };

        match adapter.load(&url, self.fetcher.as_ref()).await {
            Ok(output) if output.offers.is_empty() => {
                let error_kind = "parse_error";
                let next = self.failure_schedule(&job, now, None, None);
                let summary = "adapter returned no offers; treating as parse failure";
                self.record_failure(&job, "degraded", error_kind, summary, next, now)
                    .await
            }
            Ok(output) => {
                let next = self.success_schedule(&job, now);
                let outcome = self
                    .store
                    .record_source_success(&job, &output, now, next, &self.admin_user_ids)
                    .await
                    .map_err(MonitorError::Database)?;
                Ok(ProcessOutcome::Polled {
                    source_id: job.source_id,
                    offers_seen: outcome.offers_seen,
                    events_created: outcome.events_created,
                    degraded: outcome.degraded,
                })
            }
            Err(AdapterError::Fetch(fetch_error)) => {
                let health = fetch_error_health(&fetch_error);
                let error_kind = fetch_error.kind();
                let next =
                    self.failure_schedule(&job, now, Some(error_kind), retry_after(&fetch_error));
                // Avoid persisting URL-bearing error text (URLs may contain
                // configured query values); the error kind is enough for diagnosis.
                let summary = format!("fetch failed: {error_kind}");
                self.record_failure(&job, health, error_kind, &summary, next, now)
                    .await
            }
            Err(AdapterError::Parse(message)) => {
                let error_kind = "parse_error";
                let next = self.failure_schedule(&job, now, None, None);
                let summary = truncate_summary(&message);
                self.record_failure(&job, "degraded", error_kind, &summary, next, now)
                    .await
            }
        }
    }

    async fn record_failure(
        &self,
        job: &SourceJob,
        health: &'static str,
        error_kind: &'static str,
        summary: &str,
        next_check_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<ProcessOutcome, MonitorError> {
        self.store
            .record_source_failure(
                job.source_id,
                health,
                error_kind,
                summary,
                next_check_at,
                now,
                &self.admin_user_ids,
                self.config.source_failure_alert_threshold,
            )
            .await
            .map_err(MonitorError::Database)?;
        Ok(ProcessOutcome::Failed {
            source_id: job.source_id,
            error_kind,
            health,
        })
    }

    fn success_schedule(&self, job: &SourceJob, now: DateTime<Utc>) -> DateTime<Utc> {
        now + Duration::seconds(i64::from(job.interval_seconds) + jitter(job.jitter_seconds))
    }

    fn failure_schedule(
        &self,
        job: &SourceJob,
        now: DateTime<Utc>,
        _error_kind: Option<&str>,
        retry_after_seconds: Option<u64>,
    ) -> DateTime<Utc> {
        let exponent = u32::try_from(job.consecutive_failures.clamp(0, 6)).unwrap_or(0);
        let mut delay = i64::from(job.interval_seconds.max(1))
            .saturating_mul(1i64 << exponent)
            .min(3_600);
        if let Some(retry_after) = retry_after_seconds {
            delay = delay.max(retry_after.min(86_400) as i64);
        }
        now + Duration::seconds(delay + jitter(job.jitter_seconds))
    }
}

fn retry_after(error: &FetchError) -> Option<u64> {
    if let FetchError::RateLimited {
        retry_after_seconds,
    } = error
    {
        *retry_after_seconds
    } else {
        None
    }
}

fn jitter(max_seconds: i32) -> i64 {
    if max_seconds <= 0 {
        0
    } else {
        rand::rng().random_range(0..=i64::from(max_seconds))
    }
}

fn truncate_summary(value: &str) -> String {
    value.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(interval_seconds: i32, jitter_seconds: i32, consecutive_failures: i32) -> SourceJob {
        SourceJob {
            source_id: 1,
            merchant_id: 1,
            merchant_name: "Merchant".to_owned(),
            adapter_key: "whmcs".to_owned(),
            url: "https://merchant.example/store".to_owned(),
            label: "Store".to_owned(),
            interval_seconds,
            jitter_seconds,
            consecutive_failures,
            confirmations_required: 1,
            restock_cooldown_seconds: 60,
        }
    }

    #[tokio::test]
    async fn backoff_grows_and_is_capped() {
        let store = Store::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://postgres@127.0.0.1:1/test")
                .unwrap(),
        );
        let monitor = Monitor::new(
            store,
            Arc::new(FakeFetcher),
            AdapterRegistry::builtin(),
            WorkerConfig::default(),
            vec![],
        );
        let now = Utc::now();
        let next = monitor.failure_schedule(&job(60, 0, 0), now, None, None);
        assert_eq!(next - now, Duration::seconds(60));
        let next = monitor.failure_schedule(&job(60, 0, 2), now, None, None);
        assert_eq!(next - now, Duration::seconds(240));
        let next = monitor.failure_schedule(&job(60, 0, 6), now, None, None);
        assert_eq!(next - now, Duration::seconds(3_600));
        let next = monitor.failure_schedule(&job(60, 0, 0), now, None, Some(900));
        assert_eq!(next - now, Duration::seconds(900));
    }

    #[tokio::test]
    async fn success_schedule_uses_interval_and_jitter() {
        let store = Store::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://postgres@127.0.0.1:1/test")
                .unwrap(),
        );
        let monitor = Monitor::new(
            store,
            Arc::new(FakeFetcher),
            AdapterRegistry::builtin(),
            WorkerConfig::default(),
            vec![],
        );
        let now = Utc::now();
        let next = monitor.success_schedule(&job(60, 0, 0), now);
        assert_eq!(next - now, Duration::seconds(60));
    }

    struct FakeFetcher;

    #[async_trait::async_trait]
    impl PageFetcher for FakeFetcher {
        async fn fetch(&self, _url: &Url) -> Result<crate::http::FetchedPage, FetchError> {
            Err(FetchError::HttpStatus(500))
        }
    }
}
