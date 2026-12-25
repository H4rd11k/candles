use std::collections::HashSet;
use std::env;
use std::fmt;

pub const DEFAULT_QUANTPULSE_URL: &str = "http://127.0.0.1:8787";
pub const DEFAULT_ALERT_POLL_SECS: u64 = 5;
pub const MIN_ALERT_POLL_SECS: u64 = 2;
pub const MAX_ALERT_POLL_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Runtime configuration for `quant-bot` with custom `Debug` redacting secrets.
#[derive(Clone)]
pub struct BotConfig {
    pub telegram_bot_token: String,
    pub allowed_chat_ids: HashSet<i64>,
    pub quantpulse_url: String,
    pub alert_poll_secs: u64,
    pub signal_push_default: bool,
    pub quantpulse_cookie: Option<String>,
}

impl fmt::Debug for BotConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotConfig")
            .field("telegram_bot_token", &"***")
            .field("allowed_chat_ids", &self.allowed_chat_ids)
            .field("quantpulse_url", &self.quantpulse_url)
            .field("alert_poll_secs", &self.alert_poll_secs)
            .field("signal_push_default", &self.signal_push_default)
            .field(
                "quantpulse_cookie",
                &self.quantpulse_cookie.as_ref().map(|_| "***"),
            )
            .finish()
    }
}

impl BotConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let telegram_bot_token = lookup("TELEGRAM_BOT_TOKEN")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                ConfigError(
                    "TELEGRAM_BOT_TOKEN is required and must be non-empty. \
                     Obtain a token from @BotFather and export TELEGRAM_BOT_TOKEN."
                        .to_string(),
                )
            })?;

        let raw_allowlist = lookup("TELEGRAM_ALLOWED_CHAT_IDS")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                ConfigError(
                    "TELEGRAM_ALLOWED_CHAT_IDS is required (comma-separated numeric chat IDs, \
                     e.g. 123456789,987654321). Refusing to start without an explicit allowlist."
                        .to_string(),
                )
            })?;

        let allowed_chat_ids = parse_allowed_chat_ids(&raw_allowlist)?;

        let quantpulse_url = lookup("QUANTPULSE_URL")
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_QUANTPULSE_URL.to_string());

        let alert_poll_secs = match lookup("QUANTPULSE_ALERT_POLL_SECS") {
            Some(raw) if !raw.trim().is_empty() => {
                let parsed = raw.trim().parse::<u64>().map_err(|_| {
                    ConfigError(format!(
                        "QUANTPULSE_ALERT_POLL_SECS must be an integer, got '{raw}'"
                    ))
                })?;
                parsed.clamp(MIN_ALERT_POLL_SECS, MAX_ALERT_POLL_SECS)
            }
            _ => DEFAULT_ALERT_POLL_SECS,
        };

        let signal_push_default = match lookup("QUANTPULSE_SIGNAL_PUSH") {
            Some(raw) if !raw.trim().is_empty() => parse_bool_strict(&raw).ok_or_else(|| {
                ConfigError(format!(
                    "QUANTPULSE_SIGNAL_PUSH must be 'true' or 'false', got '{raw}'"
                ))
            })?,
            _ => true,
        };

        let quantpulse_cookie = lookup("QUANTPULSE_COOKIE")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        Ok(Self {
            telegram_bot_token,
            allowed_chat_ids,
            quantpulse_url,
            alert_poll_secs,
            signal_push_default,
            quantpulse_cookie,
        })
    }

    #[inline]
    pub fn is_chat_allowed(&self, chat_id: i64) -> bool {
        self.allowed_chat_ids.contains(&chat_id)
    }

    #[allow(dead_code)]
    pub fn redact(&self, text: &str) -> String {
        redact_telegram_token(text, &self.telegram_bot_token)
    }
}

pub fn parse_allowed_chat_ids(raw: &str) -> Result<HashSet<i64>, ConfigError> {
    let mut ids = HashSet::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let id = trimmed.parse::<i64>().map_err(|_| {
            ConfigError(format!(
                "Invalid chat_id '{trimmed}' in TELEGRAM_ALLOWED_CHAT_IDS (expected signed integer)"
            ))
        })?;
        ids.insert(id);
    }

    if ids.is_empty() {
        return Err(ConfigError(
            "TELEGRAM_ALLOWED_CHAT_IDS contains no valid chat IDs. Refusing to start.".to_string(),
        ));
    }

    Ok(ids)
}

fn parse_bool_strict(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn redact_telegram_token(text: &str, token: &str) -> String {
    let mut out = if !token.is_empty() {
        text.replace(token, "***")
    } else {
        text.to_string()
    };

    const MARKER: &str = "api.telegram.org/bot";
    let mut search_from = 0usize;
    while let Some(rel) = out[search_from..].find(MARKER) {
        let token_start = search_from + rel + MARKER.len();
        let rest = &out[token_start..];
        let token_end_rel = rest
            .find(|c: char| {
                c == '/' || c == '?' || c.is_whitespace() || c == ')' || c == '"' || c == '\''
            })
            .unwrap_or(rest.len());
        let token_end = token_start + token_end_rel;
        if &out[token_start..token_end] != "***" {
            out.replace_range(token_start..token_end, "***");
            search_from = token_start + 3;
        } else {
            search_from = token_end;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn test_parse_valid_config_and_allowlist() {
        let cfg = BotConfig::from_lookup(env_map(&[
            ("TELEGRAM_BOT_TOKEN", "123456:ABC-DEF_secret"),
            ("TELEGRAM_ALLOWED_CHAT_IDS", "111222, -100999888, 111222 "),
            ("QUANTPULSE_URL", "http://127.0.0.1:8787///"),
            ("QUANTPULSE_ALERT_POLL_SECS", "120"),
            ("QUANTPULSE_SIGNAL_PUSH", "false"),
            ("QUANTPULSE_COOKIE", "qp_session=xyz"),
        ]))
        .expect("config should parse");

        assert_eq!(cfg.allowed_chat_ids.len(), 2);
        assert!(cfg.is_chat_allowed(111222));
        assert!(cfg.is_chat_allowed(-100999888));
        assert!(!cfg.is_chat_allowed(777777));
        assert_eq!(cfg.quantpulse_url, "http://127.0.0.1:8787");
        assert_eq!(cfg.alert_poll_secs, MAX_ALERT_POLL_SECS);
        assert!(!cfg.signal_push_default);
        assert_eq!(cfg.quantpulse_cookie.as_deref(), Some("qp_session=xyz"));

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("123456:ABC-DEF_secret"));
        assert!(!dbg.contains("qp_session=xyz"));
        assert!(dbg.contains("***"));
    }

    #[test]
    fn test_rejects_missing_or_empty_token() {
        let err_missing =
            BotConfig::from_lookup(env_map(&[("TELEGRAM_ALLOWED_CHAT_IDS", "12345")]))
                .unwrap_err();
        assert!(err_missing.to_string().contains("TELEGRAM_BOT_TOKEN"));

        let err_blank = BotConfig::from_lookup(env_map(&[
            ("TELEGRAM_BOT_TOKEN", "   "),
            ("TELEGRAM_ALLOWED_CHAT_IDS", "12345"),
        ]))
        .unwrap_err();
        assert!(err_blank.to_string().contains("TELEGRAM_BOT_TOKEN"));
    }

    #[test]
    fn test_rejects_missing_or_empty_allowlist() {
        let err_missing =
            BotConfig::from_lookup(env_map(&[("TELEGRAM_BOT_TOKEN", "123:ABC")])).unwrap_err();
        assert!(err_missing.to_string().contains("TELEGRAM_ALLOWED_CHAT_IDS"));

        let err_commas = BotConfig::from_lookup(env_map(&[
            ("TELEGRAM_BOT_TOKEN", "123:ABC"),
            ("TELEGRAM_ALLOWED_CHAT_IDS", " , , "),
        ]))
        .unwrap_err();
        assert!(err_commas.to_string().contains("TELEGRAM_ALLOWED_CHAT_IDS"));

        let err_bad_id = BotConfig::from_lookup(env_map(&[
            ("TELEGRAM_BOT_TOKEN", "123:ABC"),
            ("TELEGRAM_ALLOWED_CHAT_IDS", "123,not_a_number"),
        ]))
        .unwrap_err();
        assert!(err_bad_id.to_string().contains("not_a_number"));
    }

    #[test]
    fn test_poll_secs_clamping_and_defaults() {
        let cfg_low = BotConfig::from_lookup(env_map(&[
            ("TELEGRAM_BOT_TOKEN", "123:ABC"),
            ("TELEGRAM_ALLOWED_CHAT_IDS", "42"),
            ("QUANTPULSE_ALERT_POLL_SECS", "1"),
        ]))
        .unwrap();
        assert_eq!(cfg_low.alert_poll_secs, MIN_ALERT_POLL_SECS);
        assert_eq!(cfg_low.quantpulse_url, DEFAULT_QUANTPULSE_URL);
        assert!(cfg_low.signal_push_default);
    }

    #[test]
    fn test_token_redaction_in_urls_and_messages() {
        let token = "987654321:AAH_super_secret_token_xyz";
        let raw_err = format!(
            "error sending request for url (https://api.telegram.org/bot{token}/getUpdates?timeout=25): connection reset"
        );
        let scrubbed = redact_telegram_token(&raw_err, token);
        assert!(!scrubbed.contains(token));
        assert!(scrubbed.contains("https://api.telegram.org/bot***/getUpdates?timeout=25"));

        let other = "GET https://api.telegram.org/bot1111:OTHER_SECRET/sendMessage failed";
        let scrubbed_other = redact_telegram_token(other, token);
        assert!(!scrubbed_other.contains("1111:OTHER_SECRET"));
        assert!(scrubbed_other.contains("api.telegram.org/bot***/sendMessage"));
    }
}
