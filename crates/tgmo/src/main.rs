mod bot;
mod sender;
mod worker;

use anyhow::Context;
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
            bot::run(accounts).await?;
        }
        Command::Worker => {
            worker::run(store, config).await?;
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
