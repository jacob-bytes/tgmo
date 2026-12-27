use async_trait::async_trait;
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{ChatFullInfoKind, ChatId, UserId},
};
use tgmo_core::channels::{ChannelVerificationError, ChannelVerifier, VerifiedChannel};

/// Verifies channel type and posting rights through the Telegram Bot API.
/// This is called only from administrator commands, never from subscriber
/// callbacks.
pub struct TeloxideChannelVerifier {
    bot: Bot,
    bot_user_id: UserId,
}

impl TeloxideChannelVerifier {
    pub fn new(bot: Bot, bot_user_id: UserId) -> Self {
        Self { bot, bot_user_id }
    }
}

#[async_trait]
impl ChannelVerifier for TeloxideChannelVerifier {
    async fn verify(&self, chat_id: i64) -> Result<VerifiedChannel, ChannelVerificationError> {
        if chat_id >= 0 {
            return Err(ChannelVerificationError::NotChannel);
        }

        let chat = self
            .bot
            .get_chat(ChatId(chat_id))
            .await
            .map_err(map_verification_error)?;
        if !chat.is_channel() {
            return Err(ChannelVerificationError::NotChannel);
        }

        let member = self
            .bot
            .get_chat_member(ChatId(chat_id), self.bot_user_id)
            .await
            .map_err(map_verification_error)?;
        if !member.kind.can_post_messages() {
            return Err(ChannelVerificationError::MissingPostRights);
        }

        let title = match chat.kind {
            ChatFullInfoKind::Public(public) => public.title,
            ChatFullInfoKind::Private(_) => None,
        }
        .unwrap_or_else(|| format!("Channel {chat_id}"));

        Ok(VerifiedChannel { chat_id, title })
    }
}

fn map_verification_error(error: RequestError) -> ChannelVerificationError {
    match error {
        RequestError::Api(ApiError::ChatNotFound) => ChannelVerificationError::NotFound,
        RequestError::Api(ApiError::NotEnoughRightsToPostMessages) => {
            ChannelVerificationError::MissingPostRights
        }
        other => ChannelVerificationError::Api(other.to_string()),
    }
}
