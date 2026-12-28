use std::{sync::Arc, time::Duration};

use anyhow::Context;
use chrono::Utc;
use teloxide::prelude::*;
use tgmo_core::{
    adapters::AdapterRegistry,
    config::Config,
    http::HttpFetcher,
    monitor::{Monitor, ProcessOutcome},
    notify::{AlertOutcome, DeliveryOutcome, DeliveryWorker},
    store::Store,
};
use tokio::time::sleep;
use tracing::{error, info};

use crate::sender::TeloxideSender;

const WORKER_INSTANCE_LOCK: i64 = 0x5447_4d4f_0000_0001;

/// Run the default single monitor loop and single notification sender inside
/// one `worker` process. The database provides the persistent queue and leases.
pub async fn run(store: Store, config: Config) -> anyhow::Result<()> {
    let instance_lock = store
        .try_acquire_advisory_lock(WORKER_INSTANCE_LOCK)
        .await?
        .ok_or_else(|| anyhow::anyhow!("another tgmo worker instance is already running"))?;
    let token = std::env::var("TELEGRAM_BOT_TOKEN")
        .map_err(|_| anyhow::anyhow!("TELEGRAM_BOT_TOKEN is required for the worker process"))?;
    if token.trim().is_empty() {
        return Err(anyhow::anyhow!("TELEGRAM_BOT_TOKEN must not be empty"));
    }
    let admin_user_ids: Vec<i64> = config.admin_user_ids.iter().copied().collect();

    let fetcher = Arc::new(HttpFetcher::new(config.fetch.clone())?);
    let monitor = Monitor::new(
        store.clone(),
        fetcher,
        AdapterRegistry::builtin(),
        config.worker.clone(),
        admin_user_ids.clone(),
    );
    let bot = Bot::new(token);
    bot.get_me()
        .await
        .context("validating Telegram Bot token for the worker")?;
    let sender = Arc::new(TeloxideSender::new(bot));
    let mut notifier = DeliveryWorker::new(store, sender, config.notifier.clone(), admin_user_ids);

    let monitor_idle = Duration::from_millis(config.worker.idle_poll_ms.max(1));
    let notifier_idle = Duration::from_millis(config.notifier.idle_poll_ms.max(1));

    info!("worker started: single monitor loop and single delivery loop");
    tokio::select! {
        _ = async move {
            loop {
                match monitor.process_one(Utc::now()).await {
                    Ok(ProcessOutcome::Idle) => sleep(monitor_idle).await,
                    Ok(ProcessOutcome::Polled {
                        source_id,
                        offers_seen,
                        events_created,
                        degraded,
                    }) => {
                        info!(source_id, offers_seen, events_created, degraded, "source polled");
                    }
                    Ok(ProcessOutcome::Failed {
                        source_id,
                        error_kind,
                        health,
                    }) => {
                        error!(source_id, error_kind, health, "source poll failed");
                    }
                    Err(error) => {
                        error!(error = %error, "monitor iteration failed");
                        sleep(monitor_idle).await;
                    }
                }
            }
        } => {}
        _ = async move {
            loop {
                match notifier.process_admin_alert(Utc::now()).await {
                    Ok(AlertOutcome::Idle) => {}
                    Ok(AlertOutcome::Canceled { alert_id, reason }) => {
                        info!(alert_id, reason, "admin alert canceled");
                        continue;
                    }
                    Ok(AlertOutcome::Sent { alert_id, message_id }) => {
                        info!(alert_id, message_id, "admin alert sent");
                        continue;
                    }
                    Ok(AlertOutcome::RetryScheduled {
                        alert_id,
                        error_kind,
                        next_attempt_at,
                    }) => {
                        info!(alert_id, error_kind, %next_attempt_at, "admin alert retry scheduled");
                        continue;
                    }
                    Ok(AlertOutcome::Dead { alert_id, error_kind }) => {
                        error!(alert_id, error_kind, "admin alert dead");
                        continue;
                    }
                    Err(error) => {
                        error!(error = %error, "admin alert iteration failed");
                        sleep(notifier_idle).await;
                        continue;
                    }
                }
                match notifier.process_one(Utc::now()).await {
                    Ok(DeliveryOutcome::Idle) => sleep(notifier_idle).await,
                    Ok(DeliveryOutcome::Sent { delivery_id, message_id }) => {
                        info!(delivery_id, message_id, "delivery sent");
                    }
                    Ok(DeliveryOutcome::Canceled { delivery_id, reason }) => {
                        info!(delivery_id, reason, "delivery canceled");
                    }
                    Ok(DeliveryOutcome::RetryScheduled {
                        delivery_id,
                        error_kind,
                        next_attempt_at,
                    }) => {
                        info!(delivery_id, error_kind, %next_attempt_at, "delivery retry scheduled");
                    }
                    Ok(DeliveryOutcome::Dead { delivery_id, error_kind }) => {
                        error!(delivery_id, error_kind, "delivery dead");
                    }
                    Err(error) => {
                        error!(error = %error, "delivery iteration failed");
                        sleep(notifier_idle).await;
                    }
                }
            }
        } => {}
        _ = tokio::signal::ctrl_c() => {
            info!("shutdown requested");
        }
    }
    instance_lock.release().await?;
    Ok(())
}
