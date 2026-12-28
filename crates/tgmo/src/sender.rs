use async_trait::async_trait;
use teloxide::{ApiError, RequestError};
use teloxide::{
    payloads::SendMessageSetters,
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup, ParseMode},
};
use tgmo_core::notify::{DeliveryButton, MessageSender, SendError};
use url::Url;

/// Sends the durable DM stream through the Telegram Bot API. Discovery/polling
/// is a separate role, so this sender never consumes updates.
pub struct TeloxideSender {
    bot: Bot,
}

impl TeloxideSender {
    pub fn new(bot: Bot) -> Self {
        Self { bot }
    }

    async fn send(
        &self,
        chat_id: i64,
        html: &str,
        button: Option<DeliveryButton>,
    ) -> Result<i64, SendError> {
        let mut request = self
            .bot
            .send_message(ChatId(chat_id), html.to_owned())
            .parse_mode(ParseMode::Html);
        if let Some(button) = button {
            if let Ok(url) = Url::parse(&button.url) {
                if matches!(url.scheme(), "http" | "https") {
                    request = request.reply_markup(InlineKeyboardMarkup::new(vec![vec![
                        InlineKeyboardButton::url(button.label, url),
                    ]]));
                }
            }
        }
        let message = request.await.map_err(map_request_error)?;
        Ok(i64::from(message.id.0))
    }
}

#[async_trait]
impl MessageSender for TeloxideSender {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError> {
        self.send(chat_id, html, None).await
    }

    async fn send_delivery(
        &self,
        chat_id: i64,
        html: &str,
        button: Option<DeliveryButton>,
    ) -> Result<i64, SendError> {
        self.send(chat_id, html, button).await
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
            ApiError::InvalidToken => SendError::Auth(api_error.to_string()),
            ApiError::MessageIsTooLong
            | ApiError::MessageTextIsEmpty
            | ApiError::MessageCantBeEdited
            | ApiError::MessageIdInvalid => SendError::Permanent(api_error.to_string()),
            ApiError::Unknown(message) if is_destination_permission_error(&message) => {
                SendError::Blocked(message)
            }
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

/// teloxide-core 0.13 does not yet have typed variants for every Telegram
/// error a channel can return when posting rights are lost. Keep these cases
/// classified with BotBlocked so the worker pauses the destination instead of
/// exhaustively retrying a condition that requires administrator action.
fn is_destination_permission_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "chat_write_forbidden",
        "chat_admin_required",
        "not enough rights to send",
        "not enough rights to post",
        "need administrator rights",
        "not a member of the channel",
        "not a participant of the chat",
        "can't send messages to channels",
        "can't send messages to the channel",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_api_error(error: ApiError) -> SendError {
        map_request_error(RequestError::Api(error))
    }

    #[test]
    fn invalid_token_is_reported_as_auth_not_permanent() {
        assert!(matches!(
            map_api_error(ApiError::InvalidToken),
            SendError::Auth(_)
        ));
    }

    #[test]
    fn channel_permission_errors_are_blocked() {
        for message in [
            "Bad Request: CHAT_WRITE_FORBIDDEN",
            "Bad Request: not enough rights to send text messages to the chat",
            "Bad Request: CHAT_ADMIN_REQUIRED",
            "Forbidden: bot is not a member of the channel chat",
            "Forbidden: bot can't send messages to channels",
        ] {
            assert!(
                matches!(
                    map_api_error(ApiError::Unknown(message.to_owned())),
                    SendError::Blocked(_)
                ),
                "expected Blocked for {message}"
            );
        }
    }

    #[test]
    fn ordinary_unknown_errors_are_retryable() {
        assert!(matches!(
            map_api_error(ApiError::Unknown("Internal Server Error".to_owned())),
            SendError::Retryable(_)
        ));
        assert!(matches!(
            map_api_error(ApiError::MessageIsTooLong),
            SendError::Permanent(_)
        ));
    }
}
