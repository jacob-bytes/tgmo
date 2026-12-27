//! Runtime configuration for the monitoring and delivery services.

use std::{collections::HashSet, env, str::FromStr};

use anyhow::{Context, Result, anyhow};

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub admin_user_ids: HashSet<i64>,
    pub retention_days: u64,
    pub fetch: FetchConfig,
    pub notifier: NotifierConfig,
    pub worker: WorkerConfig,
    pub source_defaults: SourceDefaults,
}

#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub timeout_seconds: u64,
    pub max_response_bytes: usize,
    pub allow_private_hosts: bool,
    pub domain_interval_ms: u64,
    pub respect_robots: bool,
    pub robots_ttl_seconds: u64,
    pub user_agent: String,
    pub robots_agent: String,
}

#[derive(Debug, Clone)]
pub struct NotifierConfig {
    pub min_interval_ms: u64,
    pub per_chat_interval_ms: u64,
    pub lease_seconds: u64,
    pub max_attempts: u32,
    /// Cancel notifications older than this age before sending. Zero disables
    /// the age check.
    pub max_delivery_age_seconds: u64,
    pub retry_base_seconds: u64,
    pub idle_poll_ms: u64,
}

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub source_lease_seconds: u64,
    pub idle_poll_ms: u64,
    /// Alert administrators after this many consecutive source failures. Zero
    /// disables source failure alerts.
    pub source_failure_alert_threshold: u32,
}

#[derive(Debug, Clone)]
pub struct SourceDefaults {
    pub interval_seconds: i32,
    pub jitter_seconds: i32,
    pub confirmations_required: i16,
    pub restock_cooldown_seconds: i32,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            timeout_seconds: 25,
            max_response_bytes: 2 * 1024 * 1024,
            allow_private_hosts: false,
            domain_interval_ms: 1_000,
            respect_robots: true,
            robots_ttl_seconds: 3_600,
            user_agent: format!(
                "tgmo/{} (self-hosted inventory monitor)",
                env!("CARGO_PKG_VERSION")
            ),
            robots_agent: "tgmo".to_owned(),
        }
    }
}

impl Default for NotifierConfig {
    fn default() -> Self {
        Self {
            min_interval_ms: 40,
            per_chat_interval_ms: 1_100,
            lease_seconds: 120,
            max_attempts: 6,
            max_delivery_age_seconds: 1_800,
            retry_base_seconds: 2,
            idle_poll_ms: 500,
        }
    }
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            source_lease_seconds: 300,
            idle_poll_ms: 1_000,
            source_failure_alert_threshold: 3,
        }
    }
}

impl Default for SourceDefaults {
    fn default() -> Self {
        Self {
            interval_seconds: 60,
            jitter_seconds: 15,
            confirmations_required: 1,
            restock_cooldown_seconds: 300,
        }
    }
}

impl Config {
    /// Load configuration from the process environment.
    ///
    /// `DATABASE_URL` is required. Administrative permission must be granted by
    /// explicit numeric Telegram user IDs in `TGMO_ADMIN_IDS`; an empty list
    /// starts a usable read-only subscriber service with no admins.
    pub fn from_env() -> Result<Self> {
        let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
        if database_url.trim().is_empty() {
            return Err(anyhow!("DATABASE_URL must not be empty"));
        }

        let admin_user_ids = parse_admin_ids(&env::var("TGMO_ADMIN_IDS").unwrap_or_default())?;
        let retention_days = env_parse("TGMO_RETENTION_DAYS", 90)?;
        if !(1..=36_500).contains(&retention_days) {
            return Err(anyhow!("TGMO_RETENTION_DAYS must be between 1 and 36500"));
        }

        let defaults = FetchConfig::default();
        let fetch = FetchConfig {
            timeout_seconds: env_parse("TGMO_FETCH_TIMEOUT_SECONDS", defaults.timeout_seconds)?,
            max_response_bytes: env_parse("TGMO_MAX_RESPONSE_BYTES", defaults.max_response_bytes)?,
            allow_private_hosts: env_bool(
                "TGMO_ALLOW_PRIVATE_FETCH_HOSTS",
                defaults.allow_private_hosts,
            )?,
            domain_interval_ms: env_parse(
                "TGMO_FETCH_DOMAIN_INTERVAL_MS",
                defaults.domain_interval_ms,
            )?,
            respect_robots: env_bool("TGMO_RESPECT_ROBOTS", defaults.respect_robots)?,
            robots_ttl_seconds: env_parse("TGMO_ROBOTS_TTL_SECONDS", defaults.robots_ttl_seconds)?,
            user_agent: env::var("TGMO_USER_AGENT").unwrap_or(defaults.user_agent),
            robots_agent: env::var("TGMO_ROBOTS_AGENT").unwrap_or(defaults.robots_agent),
        };

        let notifier_defaults = NotifierConfig::default();
        let notifier = NotifierConfig {
            min_interval_ms: env_parse(
                "TGMO_NOTIFIER_MIN_INTERVAL_MS",
                notifier_defaults.min_interval_ms,
            )?,
            per_chat_interval_ms: env_parse(
                "TGMO_NOTIFIER_PER_CHAT_INTERVAL_MS",
                notifier_defaults.per_chat_interval_ms,
            )?,
            lease_seconds: env_parse(
                "TGMO_NOTIFIER_LEASE_SECONDS",
                notifier_defaults.lease_seconds,
            )?,
            max_attempts: env_parse("TGMO_NOTIFIER_MAX_ATTEMPTS", notifier_defaults.max_attempts)?,
            max_delivery_age_seconds: env_parse(
                "TGMO_NOTIFIER_MAX_AGE_SECONDS",
                notifier_defaults.max_delivery_age_seconds,
            )?,
            retry_base_seconds: env_parse(
                "TGMO_RETRY_BASE_SECONDS",
                notifier_defaults.retry_base_seconds,
            )?,
            idle_poll_ms: env_parse("TGMO_NOTIFIER_IDLE_MS", notifier_defaults.idle_poll_ms)?,
        };

        let worker_defaults = WorkerConfig::default();
        let worker = WorkerConfig {
            source_lease_seconds: env_parse(
                "TGMO_SOURCE_LEASE_SECONDS",
                worker_defaults.source_lease_seconds,
            )?,
            idle_poll_ms: env_parse("TGMO_WORKER_IDLE_MS", worker_defaults.idle_poll_ms)?,
            source_failure_alert_threshold: env_parse(
                "TGMO_SOURCE_FAILURE_ALERT_THRESHOLD",
                worker_defaults.source_failure_alert_threshold,
            )?,
        };

        let source_defaults = SourceDefaults {
            interval_seconds: env_parse("TGMO_DEFAULT_INTERVAL_SECONDS", 60)?,
            jitter_seconds: env_parse("TGMO_DEFAULT_JITTER_SECONDS", 15)?,
            confirmations_required: env_parse("TGMO_DEFAULT_CONFIRMATIONS", 1)?,
            restock_cooldown_seconds: env_parse("TGMO_DEFAULT_COOLDOWN_SECONDS", 300)?,
        };

        if source_defaults.jitter_seconds > source_defaults.interval_seconds {
            return Err(anyhow!(
                "TGMO_DEFAULT_JITTER_SECONDS must not exceed TGMO_DEFAULT_INTERVAL_SECONDS"
            ));
        }
        if !(1..=5).contains(&source_defaults.confirmations_required) {
            return Err(anyhow!(
                "TGMO_DEFAULT_CONFIRMATIONS must be between 1 and 5"
            ));
        }

        Ok(Self {
            database_url,
            admin_user_ids,
            retention_days,
            fetch,
            notifier,
            worker,
            source_defaults,
        })
    }

    /// A self-contained configuration base for tests and embedders. Callers
    /// choose the database URL and adjust fields explicitly.
    pub fn for_tests(database_url: impl Into<String>) -> Self {
        Self {
            database_url: database_url.into(),
            admin_user_ids: HashSet::new(),
            retention_days: 90,
            fetch: FetchConfig::default(),
            notifier: NotifierConfig::default(),
            worker: WorkerConfig::default(),
            source_defaults: SourceDefaults::default(),
        }
    }
}

pub fn parse_admin_ids(raw: &str) -> Result<HashSet<i64>> {
    let mut ids = HashSet::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let id = part
            .parse::<i64>()
            .with_context(|| format!("invalid Telegram user ID in TGMO_ADMIN_IDS: {part}"))?;
        if id <= 0 {
            return Err(anyhow!("Telegram user IDs must be positive: {part}"));
        }
        ids.insert(id);
    }
    Ok(ids)
}

fn env_parse<T>(name: &str, default: T) -> Result<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<T>()
            .map_err(|err| anyhow!("invalid {name}: {err}")),
        _ => Ok(default),
    }
}

fn env_bool(name: &str, default: bool) -> Result<bool> {
    match env::var(name) {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(anyhow!("invalid {name}: expected true/false")),
        },
        Err(_) => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_admin_ids;

    #[test]
    fn admin_ids_are_numeric_and_ignore_empty_items() {
        let ids = parse_admin_ids(" 1001, ,2002 ").unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&1001));
        assert!(ids.contains(&2002));
        assert!(parse_admin_ids("1001,@someone").is_err());
        assert!(parse_admin_ids("-5").is_err());
    }
}
