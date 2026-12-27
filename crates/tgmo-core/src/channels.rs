//! Channel discovery/permission verification boundary. The real implementation
//! lives in the bot process and uses the Telegram Bot API; tests can provide a
//! deterministic verifier without network access.

use async_trait::async_trait;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedChannel {
    pub chat_id: i64,
    pub title: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ChannelVerificationError {
    #[error("channel was not found or the Bot cannot access it")]
    NotFound,
    #[error("the destination is not a Telegram channel")]
    NotChannel,
    #[error("the Bot is not a channel administrator with permission to post")]
    MissingPostRights,
    #[error("Telegram channel verification failed: {0}")]
    Api(String),
    #[error("channel verification is not configured")]
    Unavailable,
}

#[async_trait]
pub trait ChannelVerifier: Send + Sync {
    async fn verify(&self, chat_id: i64) -> Result<VerifiedChannel, ChannelVerificationError>;
}

#[derive(Debug, Default)]
pub struct UnavailableChannelVerifier;

#[async_trait]
impl ChannelVerifier for UnavailableChannelVerifier {
    async fn verify(&self, _chat_id: i64) -> Result<VerifiedChannel, ChannelVerificationError> {
        Err(ChannelVerificationError::Unavailable)
    }
}
