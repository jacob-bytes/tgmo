mod admin_web;
mod bot;
mod doctor;
mod metrics;
mod sender;
mod verifier;
mod web;
mod worker;

use anyhow::Context;
use chrono::Utc;
use clap::{Parser, Subcommand};
use sqlx::postgres::PgPoolOptions;
use tgmo_core::{accounts::AccountsService, config::Config, store::Store};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "tgmo",
    version,
    about = "IDC inventory monitor and Telegram notifier"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Apply embedded PostgreSQL migrations.
    Migrate,
    /// Run the Telegram Bot command/control process.
    Bot,
    /// Run the shared monitor and private-message delivery process.
    Worker,
    /// Remove terminal delivery/alert/audit rows older than TGMO_RETENTION_DAYS.
    Prune,
    /// Run the optional Telegram Mini App web UI and JSON API.
    Web,
    /// Run the optional desktop Admin Web UI and JSON API.
    AdminWeb,
    /// Check database, migrations, Telegram token, channels, web/Admin Web config, and env permissions.
    Doctor,
    /// Print Prometheus metrics for the delivery queue, sources, and channels.
    Metrics,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    init_tracing();

    let cli = Cli::parse();
    let config = Config::from_env()?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&config.database_url)
        .await
        .context("connecting to PostgreSQL")?;
    let store = Store::new(pool);

    match cli.command {
        Command::Migrate => {
            store.migrate().await?;
            tracing::info!("migrations applied");
        }
        Command::Bot => {
            let accounts = AccountsService::new(store, &config);
            if config.admin_user_ids.is_empty() {
                tracing::warn!("TGMO_ADMIN_IDS is empty; no administrator can use /admin");
            }
            bot::run(accounts, &config.notifier, &config.fetch).await?;
        }
        Command::Worker => {
            worker::run(store, config).await?;
        }
        Command::Prune => {
            let report = store
                .prune_terminal_records(Utc::now(), config.retention_days)
                .await?;
            tracing::info!(
                cutoff = %report.cutoff,
                deliveries_deleted = report.deliveries_deleted,
                admin_alerts_deleted = report.admin_alerts_deleted,
                admin_audit_deleted = report.admin_audit_deleted,
                "retention prune complete"
            );
        }
        Command::Web => {
            web::run(store, config).await?;
        }
        Command::AdminWeb => {
            admin_web::run(store, config).await?;
        }
        Command::Doctor => {
            doctor::run(&store, &config).await?;
        }
        Command::Metrics => {
            metrics::run(&store).await?;
        }
    }
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("tgmo=info,tgmo_core=info,teloxide=warn,sqlx=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .init();
}
