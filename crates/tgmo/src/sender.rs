use async_trait::async_trait;
use teloxide::{ApiError, RequestError};
use teloxide::{payloads::SendMessageSetters, prelude::*, types::ParseMode};
use tgmo_core::notify::{MessageSender, SendError};

/// Sends the durable DM stream through the Telegram Bot API. Discovery/polling
/// is a separate role, so this sender never consumes updates.
pub struct TeloxideSender {
    bot: Bot,
}

impl TeloxideSender {
    pub fn new(bot: Bot) -> Self {
        Self { bot }
    }
}

#[async_trait]
impl MessageSender for TeloxideSender {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError> {
        let message = self
            .bot
            .send_message(ChatId(chat_id), html.to_owned())
            .parse_mode(ParseMode::Html)
            .await
            .map_err(map_request_error)?;
        Ok(i64::from(message.id.0))
    }
}

fn map_request_error(error: RequestError) -> SendError {
    match error {
        RequestError::RetryAfter(seconds) => SendError::RetryAfter {
            seconds: u64::from(seconds.seconds()),
        },
        RequestError::Api(api_error) => match api_error {
            ApiError::BotBlocked
            | ApiError::ChatNotFound
            | ApiError::UserDeactivated
            | ApiError::CantInitiateConversation
            | ApiError::BotKicked
            | ApiError::BotKickedFromSupergroup
            | ApiError::BotKickedFromChannel
            | ApiError::NotEnoughRightsToPostMessages
            | ApiError::GroupDeactivated => SendError::Blocked(api_error.to_string()),
            ApiError::InvalidToken
            | ApiError::MessageIsTooLong
            | ApiError::MessageTextIsEmpty
            | ApiError::MessageCantBeEdited
            | ApiError::MessageIdInvalid => SendError::Permanent(api_error.to_string()),
            ApiError::Unknown(_) => SendError::Retryable(api_error.to_string()),
            other => SendError::Permanent(other.to_string()),
        },
        RequestError::MigrateToChatId(_) => {
            SendError::Permanent("destination migrated to another chat".to_owned())
        }
        RequestError::Network(error) => SendError::Retryable(error.to_string()),
        RequestError::Io(error) => SendError::Retryable(error.to_string()),
        RequestError::InvalidJson { source, .. } => SendError::Retryable(source.to_string()),
    }
}
