//! Authorization and operator-facing account/subscription operations.

use std::{collections::HashSet, sync::Arc};

use chrono::{DateTime, Duration, Utc};
use thiserror::Error;
use url::Url;

use crate::{
    adapters::AdapterRegistry,
    admin_auth,
    channels::{ChannelVerifier, UnavailableChannelVerifier},
    config::Config,
    domain::SubscriptionTarget,
    http::validate_source_url,
    store::{
        AdminAuditEntry, AdminSession, ChannelBindingSummary, MerchantSummary, QueueStats,
        SourceSummary, Store, SubscriptionItem,
    },
};

#[derive(Clone)]
pub struct AccountsService {
    store: Store,
    adapters: AdapterRegistry,
    admin_user_ids: HashSet<i64>,
    allow_private_hosts: bool,
    source_defaults: crate::config::SourceDefaults,
    channel_verifier: Arc<dyn ChannelVerifier>,
}

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("administrator permission required")]
    Unauthorized,
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

#[derive(Debug, Clone)]
pub struct AdminWebSession {
    pub admin_user_id: i64,
    pub session_token: String,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
}

impl AccountsService {
    pub fn new(store: Store, config: &Config) -> Self {
        Self {
            store,
            adapters: AdapterRegistry::builtin(),
            admin_user_ids: config.admin_user_ids.clone(),
            allow_private_hosts: config.fetch.allow_private_hosts,
            source_defaults: config.source_defaults.clone(),
            channel_verifier: Arc::new(UnavailableChannelVerifier),
        }
    }

    pub fn with_channel_verifier(mut self, verifier: Arc<dyn ChannelVerifier>) -> Self {
        self.channel_verifier = verifier;
        self
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn adapters(&self) -> &AdapterRegistry {
        &self.adapters
    }

    pub fn is_admin(&self, telegram_user_id: i64) -> bool {
        self.admin_user_ids.contains(&telegram_user_id)
    }

    pub fn ensure_admin(&self, telegram_user_id: i64) -> Result<(), ServiceError> {
        if self.is_admin(telegram_user_id) {
            Ok(())
        } else {
            Err(ServiceError::Unauthorized)
        }
    }

    pub async fn list_subscriptions(
        &self,
        telegram_user_id: i64,
    ) -> Result<Vec<SubscriptionItem>, ServiceError> {
        self.store
            .list_subscriptions(telegram_user_id)
            .await
            .map_err(Into::into)
    }

    pub async fn subscribe(
        &self,
        telegram_user_id: i64,
        target: SubscriptionTarget,
        now: DateTime<Utc>,
    ) -> Result<i64, ServiceError> {
        if !self
            .store
            .target_available(target)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::NotFound(
                "subscription target is missing or disabled".to_owned(),
            ));
        }
        self.store
            .add_subscription(telegram_user_id, target, now)
            .await
            .map_err(Into::into)
    }

    pub async fn set_subscription_enabled(
        &self,
        telegram_user_id: i64,
        subscription_id: i64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        let updated = self
            .store
            .set_subscription_enabled(telegram_user_id, subscription_id, enabled, now)
            .await
            .map_err(ServiceError::Internal)?;
        if updated {
            Ok(())
        } else {
            Err(ServiceError::NotFound(
                "subscription was not found for this user".to_owned(),
            ))
        }
    }

    pub async fn delete_subscription(
        &self,
        telegram_user_id: i64,
        subscription_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        let deleted = self
            .store
            .delete_subscription(telegram_user_id, subscription_id, now)
            .await
            .map_err(ServiceError::Internal)?;
        if deleted {
            Ok(())
        } else {
            Err(ServiceError::NotFound(
                "subscription was not found for this user".to_owned(),
            ))
        }
    }

    pub async fn delete_user(&self, telegram_user_id: i64) -> Result<bool, ServiceError> {
        self.store
            .delete_user(telegram_user_id)
            .await
            .map_err(Into::into)
    }

    pub async fn admin_add_whmcs(
        &self,
        actor_user_id: i64,
        slug: &str,
        name: &str,
        url: &str,
        label: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64, ServiceError> {
        self.ensure_admin(actor_user_id)?;

        let slug = slug.trim().to_ascii_lowercase();
        validate_slug(&slug)?;
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 200 {
            return Err(ServiceError::InvalidInput(
                "merchant name must be between 1 and 200 characters".to_owned(),
            ));
        }
        let label = label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or("主商品列表");
        if label.chars().count() > 200 {
            return Err(ServiceError::InvalidInput(
                "source label must be at most 200 characters".to_owned(),
            ));
        }
        if !self.adapters.is_supported("whmcs") {
            return Err(ServiceError::Internal(anyhow::anyhow!(
                "whmcs adapter is not registered"
            )));
        }

        let url = self.validated_source_url(url).await?;

        if self
            .store
            .merchant_exists(&slug)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::AlreadyExists(format!(
                "merchant slug already exists: {slug}"
            )));
        }

        let merchant_id = self
            .store
            .admin_add_whmcs_merchant(
                actor_user_id,
                &slug,
                name,
                url.as_str(),
                label,
                &self.source_defaults,
                now,
            )
            .await
            .map_err(ServiceError::Internal)?;
        Ok(merchant_id)
    }

    async fn validated_source_url(&self, raw: &str) -> Result<Url, ServiceError> {
        let mut url = Url::parse(raw.trim())
            .map_err(|err| ServiceError::InvalidInput(format!("invalid source URL: {err}")))?;
        url.set_fragment(None);
        validate_source_url(&url, self.allow_private_hosts)
            .await
            .map_err(|err| ServiceError::InvalidInput(err.to_string()))?;
        Ok(url)
    }

    pub async fn admin_add_source(
        &self,
        actor_user_id: i64,
        merchant_slug: &str,
        url: &str,
        label: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        let merchant_slug = merchant_slug.trim().to_ascii_lowercase();
        validate_slug(&merchant_slug)?;
        let label = label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or("主商品列表");
        if label.chars().count() > 200 {
            return Err(ServiceError::InvalidInput(
                "source label must be at most 200 characters".to_owned(),
            ));
        }
        let url = self.validated_source_url(url).await?;
        let merchant_id = self
            .store
            .merchant_id_by_slug(&merchant_slug)
            .await
            .map_err(ServiceError::Internal)?
            .ok_or_else(|| {
                ServiceError::NotFound(format!("merchant not found: {merchant_slug}"))
            })?;
        if self
            .store
            .source_url_exists(merchant_id, url.as_str())
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::AlreadyExists(
                "source URL already exists for this merchant".to_owned(),
            ));
        }
        self.store
            .admin_add_source(
                actor_user_id,
                merchant_id,
                &merchant_slug,
                url.as_str(),
                label,
                &self.source_defaults,
                now,
            )
            .await
            .map_err(ServiceError::Internal)
    }

    pub async fn admin_set_source_enabled(
        &self,
        actor_user_id: i64,
        source_id: i64,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if source_id <= 0 {
            return Err(ServiceError::InvalidInput(
                "source ID must be positive".to_owned(),
            ));
        }
        let updated = self
            .store
            .admin_set_source_enabled(actor_user_id, source_id, enabled, now)
            .await
            .map_err(ServiceError::Internal)?;
        if updated.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "source not found: {source_id}"
            )))
        }
    }

    pub async fn admin_set_source_interval(
        &self,
        actor_user_id: i64,
        source_id: i64,
        interval_seconds: i32,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if source_id <= 0 {
            return Err(ServiceError::InvalidInput(
                "source ID must be positive".to_owned(),
            ));
        }
        if !(1..=86_400).contains(&interval_seconds) {
            return Err(ServiceError::InvalidInput(
                "source interval must be between 1 and 86400 seconds".to_owned(),
            ));
        }
        let updated = self
            .store
            .admin_set_source_interval(actor_user_id, source_id, interval_seconds, now)
            .await
            .map_err(ServiceError::Internal)?;
        if updated.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "source not found: {source_id}"
            )))
        }
    }

    pub async fn admin_set_source_url(
        &self,
        actor_user_id: i64,
        source_id: i64,
        url: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if source_id <= 0 {
            return Err(ServiceError::InvalidInput(
                "source ID must be positive".to_owned(),
            ));
        }
        let url = self.validated_source_url(url).await?;
        if self
            .store
            .source_has_active_lease(source_id, now)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::InvalidInput(
                "source is currently being checked; retry after its lease expires".to_owned(),
            ));
        }
        if self
            .store
            .source_url_conflicts(source_id, url.as_str())
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::AlreadyExists(
                "another source of this merchant already uses this URL".to_owned(),
            ));
        }
        let updated = self
            .store
            .admin_set_source_url(actor_user_id, source_id, url.as_str(), now)
            .await
            .map_err(ServiceError::Internal)?;
        if updated.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "source not found: {source_id}"
            )))
        }
    }

    pub async fn admin_delete_source(
        &self,
        actor_user_id: i64,
        source_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if source_id <= 0 {
            return Err(ServiceError::InvalidInput(
                "source ID must be positive".to_owned(),
            ));
        }
        if self
            .store
            .source_has_active_lease(source_id, now)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::InvalidInput(
                "source is currently being checked; retry after its lease expires".to_owned(),
            ));
        }
        let deleted = self
            .store
            .admin_delete_source(actor_user_id, source_id, now)
            .await
            .map_err(ServiceError::Internal)?;
        if deleted.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "source not found: {source_id}"
            )))
        }
    }

    pub async fn admin_delete_merchant(
        &self,
        actor_user_id: i64,
        slug: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        let slug = slug.trim().to_ascii_lowercase();
        validate_slug(&slug)?;
        if self
            .store
            .merchant_has_active_source_lease(&slug, now)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::InvalidInput(
                "a source of this merchant is currently being checked; retry after its lease expires"
                    .to_owned(),
            ));
        }
        let deleted = self
            .store
            .admin_delete_merchant(actor_user_id, &slug, now)
            .await
            .map_err(ServiceError::Internal)?;
        if deleted.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "merchant not found: {slug}"
            )))
        }
    }

    pub async fn admin_set_merchant_enabled(
        &self,
        actor_user_id: i64,
        slug: &str,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        let slug = slug.trim().to_ascii_lowercase();
        validate_slug(&slug)?;
        let updated = self
            .store
            .admin_set_merchant_enabled(actor_user_id, &slug, enabled, now)
            .await
            .map_err(ServiceError::Internal)?;
        if updated.is_some() {
            Ok(())
        } else {
            Err(ServiceError::NotFound(format!(
                "merchant not found: {slug}"
            )))
        }
    }

    pub async fn admin_list_merchants(
        &self,
        actor_user_id: i64,
    ) -> Result<Vec<MerchantSummary>, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        self.store
            .list_merchants_for_admin()
            .await
            .map_err(Into::into)
    }

    pub async fn admin_source_health(
        &self,
        actor_user_id: i64,
    ) -> Result<Vec<SourceSummary>, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        self.store.list_source_health().await.map_err(Into::into)
    }

    pub async fn admin_bind_channel(
        &self,
        actor_user_id: i64,
        channel_chat_id: i64,
        target: SubscriptionTarget,
        now: DateTime<Utc>,
    ) -> Result<i64, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if channel_chat_id >= 0 {
            return Err(ServiceError::InvalidInput(
                "channel chat ID must be the negative numeric Telegram channel ID".to_owned(),
            ));
        }
        if !self
            .store
            .target_available(target)
            .await
            .map_err(ServiceError::Internal)?
        {
            return Err(ServiceError::NotFound(
                "channel subscription target is missing or disabled".to_owned(),
            ));
        }

        let verified = self
            .channel_verifier
            .verify(channel_chat_id)
            .await
            .map_err(|error| {
                ServiceError::InvalidInput(format!("channel verification failed: {error}"))
            })?;
        if verified.chat_id != channel_chat_id {
            return Err(ServiceError::InvalidInput(
                "Telegram returned a different channel ID".to_owned(),
            ));
        }
        self.store
            .upsert_channel_binding(
                actor_user_id,
                verified.chat_id,
                &verified.title,
                target,
                now,
            )
            .await
            .map_err(Into::into)
    }

    pub async fn admin_unbind_channel(
        &self,
        actor_user_id: i64,
        binding_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if binding_id <= 0 {
            return Err(ServiceError::InvalidInput(
                "binding ID must be positive".to_owned(),
            ));
        }
        let removed = self
            .store
            .admin_unbind_channel(actor_user_id, binding_id, now)
            .await
            .map_err(ServiceError::Internal)?;
        if removed.is_none() {
            return Err(ServiceError::NotFound(format!(
                "channel binding not found: {binding_id}"
            )));
        }
        Ok(())
    }

    pub async fn admin_enable_channel(
        &self,
        actor_user_id: i64,
        channel_chat_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if channel_chat_id >= 0 {
            return Err(ServiceError::InvalidInput(
                "channel chat ID must be the negative numeric Telegram channel ID".to_owned(),
            ));
        }
        let verified = self
            .channel_verifier
            .verify(channel_chat_id)
            .await
            .map_err(|error| {
                ServiceError::InvalidInput(format!("channel verification failed: {error}"))
            })?;
        if verified.chat_id != channel_chat_id {
            return Err(ServiceError::InvalidInput(
                "Telegram returned a different channel ID".to_owned(),
            ));
        }
        let updated = self
            .store
            .admin_enable_channel(actor_user_id, verified.chat_id, &verified.title, now)
            .await
            .map_err(ServiceError::Internal)?;
        if !updated {
            return Err(ServiceError::NotFound(format!(
                "channel not found: {channel_chat_id}; bind it first"
            )));
        }
        Ok(())
    }

    pub async fn admin_disable_channel(
        &self,
        actor_user_id: i64,
        channel_chat_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if channel_chat_id >= 0 {
            return Err(ServiceError::InvalidInput(
                "channel chat ID must be the negative numeric Telegram channel ID".to_owned(),
            ));
        }
        let removed = self
            .store
            .admin_disable_channel(actor_user_id, channel_chat_id, now)
            .await
            .map_err(ServiceError::Internal)?;
        if removed.is_none() {
            return Err(ServiceError::NotFound(format!(
                "channel not found: {channel_chat_id}; bind it first"
            )));
        }
        Ok(())
    }

    pub async fn admin_list_channels(
        &self,
        actor_user_id: i64,
    ) -> Result<Vec<ChannelBindingSummary>, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        self.store.list_channel_bindings().await.map_err(Into::into)
    }

    pub async fn admin_queue_stats(&self, actor_user_id: i64) -> Result<QueueStats, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        self.store.queue_stats().await.map_err(Into::into)
    }

    pub async fn admin_create_web_login(
        &self,
        actor_user_id: i64,
        ttl_seconds: u64,
        now: DateTime<Utc>,
    ) -> Result<String, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if !(60..=3_600).contains(&ttl_seconds) {
            return Err(ServiceError::InvalidInput(
                "admin login token TTL must be between 60 and 3600 seconds".to_owned(),
            ));
        }
        let ttl_seconds = i64::try_from(ttl_seconds).map_err(|_| {
            ServiceError::InvalidInput("admin login token TTL is out of range".to_owned())
        })?;
        let token = admin_auth::generate_admin_token();
        self.store
            .create_admin_login_token(
                actor_user_id,
                &admin_auth::hash_admin_token(&token),
                now,
                now + Duration::seconds(ttl_seconds),
            )
            .await
            .map_err(ServiceError::Internal)?;
        Ok(token)
    }

    pub async fn admin_exchange_web_login(
        &self,
        raw_token: &str,
        session_ttl_seconds: u64,
        max_sessions: u64,
        now: DateTime<Utc>,
    ) -> Result<Option<AdminWebSession>, ServiceError> {
        if !admin_auth::token_has_expected_shape(raw_token) {
            return Ok(None);
        }
        if !(300..=604_800).contains(&session_ttl_seconds) {
            return Err(ServiceError::InvalidInput(
                "admin session TTL must be between 300 and 604800 seconds".to_owned(),
            ));
        }
        if !(1..=50).contains(&max_sessions) {
            return Err(ServiceError::InvalidInput(
                "admin session limit must be between 1 and 50".to_owned(),
            ));
        }
        let session_ttl_seconds = i64::try_from(session_ttl_seconds).map_err(|_| {
            ServiceError::InvalidInput("admin session TTL is out of range".to_owned())
        })?;
        let max_sessions = i64::try_from(max_sessions).map_err(|_| {
            ServiceError::InvalidInput("admin session limit is out of range".to_owned())
        })?;
        let Some(admin_user_id) = self
            .store
            .consume_admin_login_token(&admin_auth::hash_admin_token(raw_token), now)
            .await
            .map_err(ServiceError::Internal)?
        else {
            return Ok(None);
        };
        if !self.is_admin(admin_user_id) {
            return Ok(None);
        }
        let session_token = admin_auth::generate_admin_token();
        let csrf_token = admin_auth::generate_admin_token();
        let expires_at = now + Duration::seconds(session_ttl_seconds);
        self.store
            .create_admin_session(
                admin_user_id,
                &admin_auth::hash_admin_token(&session_token),
                &csrf_token,
                now,
                expires_at,
                max_sessions,
            )
            .await
            .map_err(ServiceError::Internal)?;
        Ok(Some(AdminWebSession {
            admin_user_id,
            session_token,
            csrf_token,
            expires_at,
        }))
    }

    pub async fn admin_restore_web_session(
        &self,
        raw_session_token: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<AdminSession>, ServiceError> {
        if !admin_auth::token_has_expected_shape(raw_session_token) {
            return Ok(None);
        }
        let session_hash = admin_auth::hash_admin_token(raw_session_token);
        let Some(session) = self
            .store
            .admin_session_by_hash(&session_hash, now)
            .await
            .map_err(ServiceError::Internal)?
        else {
            return Ok(None);
        };
        if !self.is_admin(session.admin_user_id) {
            self.store
                .delete_admin_session(&session_hash)
                .await
                .map_err(ServiceError::Internal)?;
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub async fn admin_revoke_web_session(
        &self,
        raw_session_token: &str,
    ) -> Result<(), ServiceError> {
        if admin_auth::token_has_expected_shape(raw_session_token) {
            self.store
                .delete_admin_session(&admin_auth::hash_admin_token(raw_session_token))
                .await
                .map_err(ServiceError::Internal)?;
        }
        Ok(())
    }

    pub async fn admin_revoke_all_web_sessions(
        &self,
        actor_user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<u64, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        self.store
            .delete_admin_sessions_for_admin(actor_user_id, now)
            .await
            .map_err(Into::into)
    }

    pub async fn admin_recent_audit(
        &self,
        actor_user_id: i64,
        limit: i64,
    ) -> Result<Vec<AdminAuditEntry>, ServiceError> {
        self.ensure_admin(actor_user_id)?;
        if !(1..=200).contains(&limit) {
            return Err(ServiceError::InvalidInput(
                "admin audit limit must be between 1 and 200".to_owned(),
            ));
        }
        self.store
            .recent_admin_audit(limit)
            .await
            .map_err(Into::into)
    }
}

fn validate_slug(slug: &str) -> Result<(), ServiceError> {
    let valid_length = (1..=63).contains(&slug.len());
    let mut characters = slug.chars();
    let valid_start = characters
        .next()
        .map(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
        .unwrap_or(false);
    let valid_rest = characters.all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    });
    if valid_length && valid_start && valid_rest {
        Ok(())
    } else {
        Err(ServiceError::InvalidInput(
            "slug must be 1-63 lowercase letters, digits, or hyphens and start with a letter or digit"
                .to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::validate_slug;

    #[test]
    fn slugs_are_restricted() {
        assert!(validate_slug("boil").is_ok());
        assert!(validate_slug("merchant-2").is_ok());
        assert!(validate_slug("Bad").is_err());
        assert!(validate_slug("-bad").is_err());
        assert!(validate_slug("has space").is_err());
    }
}
