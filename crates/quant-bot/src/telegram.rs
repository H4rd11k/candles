use std::fmt;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

use crate::config::redact_telegram_token;
use crate::format::{truncate_telegram_html, TELEGRAM_MAX_MESSAGE_LEN};

const TELEGRAM_API_BASE: &str = "https://api.telegram.org";
const API_TIMEOUT_SECS: u64 = 10;
const POLL_HTTP_EXTRA_SECS: u64 = 12;
pub const MAX_BACKOFF_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub enum TelegramError {
    Network(String),
    RateLimited { retry_after_secs: u64 },
    Api { status: u16, description: String },
    Parse(String),
}

impl fmt::Display for TelegramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TelegramError::Network(msg) => write!(f, "Telegram network error: {msg}"),
            TelegramError::RateLimited { retry_after_secs } => {
                write!(f, "Telegram rate limited (429), retry after {retry_after_secs}s")
            }
            TelegramError::Api { status, description } => {
                write!(f, "Telegram API error ({status}): {description}")
            }
            TelegramError::Parse(msg) => write!(f, "Telegram response parse error: {msg}"),
        }
    }
}

impl std::error::Error for TelegramError {}

pub fn next_backoff_secs(current: u64) -> u64 {
    if current == 0 {
        1
    } else {
        current.saturating_mul(2).min(MAX_BACKOFF_SECS)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgUpdate {
    pub update_id: i64,
    pub message: Option<TgMessage>,
    pub callback_query: Option<TgCallbackQuery>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgMessage {
    pub message_id: i64,
    pub chat: TgChat,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgChat {
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgCallbackQuery {
    pub id: String,
    pub message: Option<TgMessage>,
    pub data: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    pub callback_data: String,
}

impl InlineKeyboardButton {
    pub fn callback(text: impl Into<String>, callback_data: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            callback_data: callback_data.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BotCommandDef {
    pub command: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Deserialize)]
struct TgEnvelope<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
    parameters: Option<TgResponseParameters>,
}

#[derive(Debug, Deserialize)]
struct TgResponseParameters {
    retry_after: Option<u64>,
}

#[derive(Serialize)]
struct GetUpdatesPayload<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<i64>,
    timeout: u64,
    allowed_updates: &'a [&'a str],
}

#[derive(Serialize)]
struct SendMessagePayload<'a> {
    chat_id: i64,
    text: &'a str,
    parse_mode: &'static str,
    disable_web_page_preview: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<&'a InlineKeyboardMarkup>,
}

#[derive(Serialize)]
struct EditMessageTextPayload<'a> {
    chat_id: i64,
    message_id: i64,
    text: &'a str,
    parse_mode: &'static str,
    disable_web_page_preview: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<&'a InlineKeyboardMarkup>,
}

#[derive(Serialize)]
struct AnswerCallbackPayload<'a> {
    callback_query_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    show_alert: bool,
}

#[derive(Serialize)]
struct SetMyCommandsPayload<'a> {
    commands: &'a [BotCommandDef],
}

#[derive(Clone)]
pub struct TelegramClient {
    api_http: Client,
    poll_http: Client,
    token: String,
}

impl TelegramClient {
    pub fn new(token: String, poll_timeout_secs: u64) -> Result<Self, TelegramError> {
        let api_http = Client::builder()
            .timeout(Duration::from_secs(API_TIMEOUT_SECS))
            .build()
            .map_err(|e| TelegramError::Network(redact_telegram_token(&e.to_string(), &token)))?;

        let poll_http = Client::builder()
            .timeout(Duration::from_secs(
                poll_timeout_secs.saturating_add(POLL_HTTP_EXTRA_SECS),
            ))
            .build()
            .map_err(|e| TelegramError::Network(redact_telegram_token(&e.to_string(), &token)))?;

        Ok(Self {
            api_http,
            poll_http,
            token,
        })
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{TELEGRAM_API_BASE}/bot{}/{method}", self.token)
    }

    fn scrub(&self, msg: &str) -> String {
        redact_telegram_token(msg, &self.token)
    }

    async fn call<P, R>(
        &self,
        client: &Client,
        method: &str,
        payload: &P,
    ) -> Result<R, TelegramError>
    where
        P: Serialize + ?Sized,
        R: for<'de> Deserialize<'de>,
    {
        let url = self.endpoint(method);
        let resp = client
            .post(&url)
            .json(payload)
            .send()
            .await
            .map_err(|e| TelegramError::Network(self.scrub(&e.to_string())))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| TelegramError::Network(self.scrub(&e.to_string())))?;

        let parsed: TgEnvelope<R> = serde_json::from_str(&body)
            .map_err(|e| TelegramError::Parse(self.scrub(&e.to_string())))?;

        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = parsed
                .parameters
                .and_then(|p| p.retry_after)
                .unwrap_or(5)
                .clamp(1, 120);
            return Err(TelegramError::RateLimited {
                retry_after_secs: retry_after,
            });
        }

        if !status.is_success() || !parsed.ok {
            let desc = parsed
                .description
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(TelegramError::Api {
                status: status.as_u16(),
                description: self.scrub(&desc),
            });
        }

        parsed.result.ok_or_else(|| {
            TelegramError::Parse(format!("Telegram '{method}' returned ok=true with null result"))
        })
    }

    pub async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<TgUpdate>, TelegramError> {
        let payload = GetUpdatesPayload {
            offset,
            timeout: timeout_secs,
            allowed_updates: &["message", "callback_query"],
        };
        self.call(&self.poll_http, "getUpdates", &payload).await
    }

    pub async fn send_message(
        &self,
        chat_id: i64,
        html_text: &str,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<(), TelegramError> {
        let safe_text = truncate_telegram_html(html_text, TELEGRAM_MAX_MESSAGE_LEN);
        let payload = SendMessagePayload {
            chat_id,
            text: &safe_text,
            parse_mode: "HTML",
            disable_web_page_preview: true,
            reply_markup,
        };
        let _: serde_json::Value = self.call(&self.api_http, "sendMessage", &payload).await?;
        Ok(())
    }

    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        html_text: &str,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<(), TelegramError> {
        let safe_text = truncate_telegram_html(html_text, TELEGRAM_MAX_MESSAGE_LEN);
        let payload = EditMessageTextPayload {
            chat_id,
            message_id,
            text: &safe_text,
            parse_mode: "HTML",
            disable_web_page_preview: true,
            reply_markup,
        };
        match self
            .call::<_, serde_json::Value>(&self.api_http, "editMessageText", &payload)
            .await
        {
            Ok(_) => Ok(()),
            Err(TelegramError::Api { description, .. })
                if description.to_ascii_lowercase().contains("message is not modified") =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), TelegramError> {
        let payload = AnswerCallbackPayload {
            callback_query_id,
            text,
            show_alert,
        };
        let _: bool = self
            .call(&self.api_http, "answerCallbackQuery", &payload)
            .await?;
        Ok(())
    }

    pub async fn set_my_commands(&self, commands: &[BotCommandDef]) -> Result<(), TelegramError> {
        let payload = SetMyCommandsPayload { commands };
        let _: bool = self.call(&self.api_http, "setMyCommands", &payload).await?;
        Ok(())
    }
}
