use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{watch, RwLock};
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::api::{
    PaperCloseResult, PaperOpenResult, ProfileSetResult, QuantApiClient, SignalAlert,
    SignalsPollResult,
};
use crate::config::BotConfig;
use crate::format::{
    escape_html, fmt_price, fmt_signed_pct, fmt_signed_usd, fmt_usd, render_coin_card,
    render_market, render_paper_card, render_search_results, render_signal_card,
    render_signals_list, render_start_help, render_status, short_symbol_name, venue_badge,
};
use crate::telegram::{
    next_backoff_secs, BotCommandDef, InlineKeyboardButton, InlineKeyboardMarkup, TelegramClient,
    TelegramError, TgCallbackQuery, TgMessage, TgUpdate,
};

pub const POLL_TIMEOUT_SECS: u64 = 25;
pub const MAX_CALLBACK_DATA_BYTES: usize = 64;

pub const EXECUTION_PROFILES: [&str; 6] = [
    "BybitPerp",
    "BybitPerpMaker",
    "OkxSwap",
    "OkxSwapMaker",
    "BinanceSpot",
    "TelegramWalletSpot",
];

pub fn menu_commands() -> Vec<BotCommandDef> {
    vec![
        BotCommandDef { command: "start", description: "Главная панель и справка" },
        BotCommandDef { command: "market", description: "Обзор рынка (BTC/ETH/SOL/BNB + Bybit/OKX)" },
        BotCommandDef { command: "coin", description: "Разбор монеты: /coin SUI [bybit|okx]" },
        BotCommandDef { command: "search", description: "Поиск инструмента по Bybit и OKX" },
        BotCommandDef { command: "signals", description: "Последние 5 валидных сигналов" },
        BotCommandDef { command: "paper", description: "Paper-портфель и открытые позиции" },
        BotCommandDef { command: "open", description: "Открыть Paper: /open SUI [bybit|okx] [usd]" },
        BotCommandDef { command: "close", description: "Закрыть Paper-позицию: /close <ID>" },
        BotCommandDef { command: "profile", description: "Выбрать профиль площадки исполнения" },
        BotCommandDef { command: "alerts", description: "Авто-пуш сигналов: /alerts on|off" },
        BotCommandDef { command: "status", description: "Статус quant-server и биржевых фидов" },
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub enum BotCommand {
    Start,
    Help,
    Status,
    Market,
    Coin {
        ticker: String,
        venue: Option<String>,
    },
    Search {
        query: String,
    },
    Signals,
    Paper,
    Open {
        ticker: String,
        venue: Option<String>,
        notional_usd: Option<f64>,
    },
    Close {
        id: String,
    },
    Profile,
    Alerts {
        enable: Option<bool>,
    },
    Unknown(String),
}

pub fn parse_venue_arg(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bybit" | "bybitlinear" | "b" => Some("BybitLinear"),
        "okx" | "okxswap" | "o" => Some("OkxSwap"),
        "binancespot" | "spot" | "s" => Some("BinanceSpot"),
        "binanceperp" | "binance" | "p" => Some("BinancePerp"),
        _ => None,
    }
}

pub fn venue_to_short(venue: &str) -> &'static str {
    match venue {
        "BybitLinear" | "BybitSpot" => "b",
        "OkxSwap" => "o",
        "BinanceSpot" => "s",
        "BinancePerp" => "p",
        _ => "b",
    }
}

pub fn short_to_venue(code: &str) -> Option<&'static str> {
    match code {
        "b" => Some("BybitLinear"),
        "o" => Some("OkxSwap"),
        "s" => Some("BinanceSpot"),
        "p" => Some("BinancePerp"),
        _ => None,
    }
}

pub fn normalize_symbol(raw: &str) -> String {
    let cleaned = raw.trim().to_ascii_uppercase();
    if cleaned.contains('-') {
        return cleaned;
    }
    for quote in ["USDT", "USDC", "USD"] {
        if let Some(base) = cleaned.strip_suffix(quote) {
            if !base.is_empty() {
                return format!("{base}-{quote}");
            }
        }
    }
    format!("{cleaned}-USDT")
}

pub fn parse_command(text: &str) -> Option<BotCommand> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let head = parts.next()?;
    let cmd_name = head
        .trim_start_matches('/')
        .split('@')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let args: Vec<&str> = parts.collect();

    let cmd = match cmd_name.as_str() {
        "start" => BotCommand::Start,
        "help" => BotCommand::Help,
        "status" => BotCommand::Status,
        "market" => BotCommand::Market,
        "signals" => BotCommand::Signals,
        "paper" => BotCommand::Paper,
        "profile" => BotCommand::Profile,
        "coin" => {
            let ticker = args.first().copied().unwrap_or("").trim().to_string();
            let venue = args.get(1).and_then(|v| parse_venue_arg(v)).map(str::to_string);
            BotCommand::Coin { ticker, venue }
        }
        "search" => BotCommand::Search {
            query: args.join(" ").trim().to_string(),
        },
        "open" => {
            let ticker = args.first().copied().unwrap_or("").trim().to_string();
            let mut venue: Option<String> = None;
            let mut notional_usd: Option<f64> = None;
            for arg in args.iter().skip(1) {
                if venue.is_none() {
                    if let Some(v) = parse_venue_arg(arg) {
                        venue = Some(v.to_string());
                        continue;
                    }
                }
                if notional_usd.is_none() {
                    if let Ok(n) = arg.replace('$', "").parse::<f64>() {
                        if n.is_finite() && n > 0.0 {
                            notional_usd = Some(n);
                        }
                    }
                }
            }
            BotCommand::Open {
                ticker,
                venue,
                notional_usd,
            }
        }
        "close" => BotCommand::Close {
            id: args.first().copied().unwrap_or("").trim().to_string(),
        },
        "alerts" => {
            let enable = args.first().and_then(|a| match a.to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "start" => Some(true),
                "off" | "0" | "false" | "stop" => Some(false),
                _ => None,
            });
            BotCommand::Alerts { enable }
        }
        other => BotCommand::Unknown(other.to_string()),
    };

    Some(cmd)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackAction {
    Market,
    Paper,
    Signals,
    ProfilesMenu,
    SetProfile(String),
    CoinAnalysis { venue: String, symbol: String },
    OpenPaper { venue: String, symbol: String },
    ClosePaper { id: String },
}

impl CallbackAction {
    pub fn encode(&self) -> Option<String> {
        let encoded = match self {
            CallbackAction::Market => "m".to_string(),
            CallbackAction::Paper => "p".to_string(),
            CallbackAction::Signals => "s".to_string(),
            CallbackAction::ProfilesMenu => "pf".to_string(),
            CallbackAction::SetProfile(profile) => format!("sp:{profile}"),
            CallbackAction::CoinAnalysis { venue, symbol } => {
                format!("ca:{}:{}", venue_to_short(venue), symbol)
            }
            CallbackAction::OpenPaper { venue, symbol } => {
                format!("op:{}:{}", venue_to_short(venue), symbol)
            }
            CallbackAction::ClosePaper { id } => format!("cl:{id}"),
        };
        if encoded.len() <= MAX_CALLBACK_DATA_BYTES {
            Some(encoded)
        } else {
            None
        }
    }

    pub fn decode(data: &str) -> Option<Self> {
        let s = data.trim();
        if s.is_empty() || s.len() > MAX_CALLBACK_DATA_BYTES {
            return None;
        }
        match s {
            "m" => return Some(CallbackAction::Market),
            "p" => return Some(CallbackAction::Paper),
            "s" => return Some(CallbackAction::Signals),
            "pf" => return Some(CallbackAction::ProfilesMenu),
            _ => {}
        }

        if let Some(prof) = s.strip_prefix("sp:") {
            if EXECUTION_PROFILES.contains(&prof) {
                return Some(CallbackAction::SetProfile(prof.to_string()));
            }
            return None;
        }
        if let Some(rest) = s.strip_prefix("ca:") {
            let (v, sym) = rest.split_once(':')?;
            let venue = short_to_venue(v)?.to_string();
            if sym.is_empty() {
                return None;
            }
            return Some(CallbackAction::CoinAnalysis {
                venue,
                symbol: sym.to_string(),
            });
        }
        if let Some(rest) = s.strip_prefix("op:") {
            let (v, sym) = rest.split_once(':')?;
            let venue = short_to_venue(v)?.to_string();
            if sym.is_empty() {
                return None;
            }
            return Some(CallbackAction::OpenPaper {
                venue,
                symbol: sym.to_string(),
            });
        }
        if let Some(id) = s.strip_prefix("cl:") {
            if !id.is_empty() {
                return Some(CallbackAction::ClosePaper { id: id.to_string() });
            }
        }
        None
    }
}

#[derive(Debug, Default)]
pub struct SignalDeduplicator {
    initialized: bool,
    last_seen_id: u64,
}

impl SignalDeduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ingest(&mut self, signals: &[SignalAlert]) -> Vec<SignalAlert> {
        let max_id = signals.iter().map(|s| s.id).max().unwrap_or(0);
        if !self.initialized {
            self.initialized = true;
            self.last_seen_id = max_id;
            return Vec::new();
        }

        let mut fresh: Vec<SignalAlert> = signals
            .iter()
            .filter(|s| s.id > self.last_seen_id)
            .cloned()
            .collect();
        fresh.sort_by_key(|s| s.id);

        if let Some(last) = fresh.last() {
            self.last_seen_id = last.id;
        }
        fresh
    }
}

fn main_menu_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![
            vec![
                InlineKeyboardButton::callback("📊 Обзор рынка", "m"),
                InlineKeyboardButton::callback("💼 Paper-портфель", "p"),
            ],
            vec![
                InlineKeyboardButton::callback("📡 Сигналы", "s"),
                InlineKeyboardButton::callback("⚙️ Профиль", "pf"),
            ],
        ],
    }
}

fn market_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![vec![
            InlineKeyboardButton::callback("🔄 Обновить", "m"),
            InlineKeyboardButton::callback("📡 Сигналы", "s"),
            InlineKeyboardButton::callback("💼 Paper", "p"),
        ]],
    }
}

fn profiles_keyboard() -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    for chunk in EXECUTION_PROFILES.chunks(2) {
        let mut row = Vec::new();
        for &prof in chunk {
            if let Some(cb) = CallbackAction::SetProfile(prof.to_string()).encode() {
                row.push(InlineKeyboardButton::callback(prof, cb));
            }
        }
        rows.push(row);
    }
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

fn coin_keyboard(venue: &str, symbol: &str, can_open_paper: bool) -> InlineKeyboardMarkup {
    let mut row1 = Vec::new();
    if can_open_paper {
        if let Some(cb) = (CallbackAction::OpenPaper {
            venue: venue.to_string(),
            symbol: symbol.to_string(),
        })
        .encode()
        {
            row1.push(InlineKeyboardButton::callback("📈 Открыть Paper", cb));
        }
    }
    if let Some(cb) = (CallbackAction::CoinAnalysis {
        venue: venue.to_string(),
        symbol: symbol.to_string(),
    })
    .encode()
    {
        row1.push(InlineKeyboardButton::callback("🔄 Обновить", cb));
    }

    let mut rows = Vec::new();
    if !row1.is_empty() {
        rows.push(row1);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("📊 Рынок", "m"),
        InlineKeyboardButton::callback("💼 Paper", "p"),
    ]);

    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

fn signal_keyboard(sig: &SignalAlert) -> InlineKeyboardMarkup {
    let is_actionable = !sig.action.eq_ignore_ascii_case("NoTrade") && !sig.action.is_empty();
    let mut row = Vec::new();
    if is_actionable {
        if let Some(cb) = (CallbackAction::OpenPaper {
            venue: sig.venue.clone(),
            symbol: sig.symbol.clone(),
        })
        .encode()
        {
            row.push(InlineKeyboardButton::callback("📈 Открыть Paper", cb));
        }
    }
    if let Some(cb) = (CallbackAction::CoinAnalysis {
        venue: sig.venue.clone(),
        symbol: sig.symbol.clone(),
    })
    .encode()
    {
        row.push(InlineKeyboardButton::callback("🔄 Обновить", cb.clone()));
        row.push(InlineKeyboardButton::callback("📊 Анализ", cb));
    }
    InlineKeyboardMarkup {
        inline_keyboard: vec![row],
    }
}

fn paper_keyboard(open_ids: &[String]) -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    for chunk in open_ids.chunks(2) {
        let mut row = Vec::new();
        for id in chunk {
            if let Some(cb) = (CallbackAction::ClosePaper { id: id.clone() }).encode() {
                row.push(InlineKeyboardButton::callback(format!("✖ Закрыть #{id}"), cb));
            }
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }
    rows.push(vec![
        InlineKeyboardButton::callback("🔄 Обновить", "p"),
        InlineKeyboardButton::callback("📊 Рынок", "m"),
    ]);
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

pub struct BotApp {
    config: Arc<BotConfig>,
    api: Arc<QuantApiClient>,
    tg: Arc<TelegramClient>,
    alert_prefs: Arc<RwLock<HashMap<i64, bool>>>,
    signals_available: Arc<AtomicBool>,
}

impl BotApp {
    pub fn new(config: Arc<BotConfig>, api: Arc<QuantApiClient>, tg: Arc<TelegramClient>) -> Self {
        let mut prefs = HashMap::new();
        for &chat_id in &config.allowed_chat_ids {
            prefs.insert(chat_id, config.signal_push_default);
        }
        Self {
            config,
            api,
            tg,
            alert_prefs: Arc::new(RwLock::new(prefs)),
            signals_available: Arc::new(AtomicBool::new(true)),
        }
    }

    pub async fn register_commands(&self) {
        let cmds = menu_commands();
        match self.tg.set_my_commands(&cmds).await {
            Ok(()) => info!("Registered {} Telegram bot commands", cmds.len()),
            Err(e) => warn!("Failed to register Telegram commands: {e}"),
        }
    }

    fn authorize_chat(&self, chat_id: i64, kind: &str) -> bool {
        if self.config.is_chat_allowed(chat_id) {
            true
        } else {
            warn!(chat_id, kind, "Ignoring Telegram update from unauthorized chat_id");
            false
        }
    }

    async fn is_alerts_enabled(&self, chat_id: i64) -> bool {
        let map = self.alert_prefs.read().await;
        map.get(&chat_id)
            .copied()
            .unwrap_or(self.config.signal_push_default)
    }

    async fn set_alerts_enabled(&self, chat_id: i64, enabled: bool) {
        let mut map = self.alert_prefs.write().await;
        map.insert(chat_id, enabled);
    }

    pub async fn run_polling_loop(self: Arc<Self>, mut shutdown_rx: watch::Receiver<bool>) {
        let mut offset: Option<i64> = None;
        let mut backoff_secs: u64 = 1;

        info!(
            allowed_chats = self.config.allowed_chat_ids.len(),
            quantpulse_url = %self.config.quantpulse_url,
            "Starting Telegram long-polling loop"
        );

        loop {
            if *shutdown_rx.borrow() {
                info!("Polling loop received shutdown signal");
                break;
            }

            let poll_res = tokio::select! {
                _ = shutdown_rx.changed() => {
                    info!("Polling loop interrupted by shutdown signal");
                    break;
                }
                res = self.tg.get_updates(offset, POLL_TIMEOUT_SECS) => res,
            };

            match poll_res {
                Ok(updates) => {
                    backoff_secs = 1;
                    for update in updates {
                        offset = Some(update.update_id.saturating_add(1));
                        self.handle_update(update).await;
                    }
                }
                Err(TelegramError::RateLimited { retry_after_secs }) => {
                    warn!(retry_after_secs, "Telegram getUpdates rate-limited; sleeping");
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = sleep(Duration::from_secs(retry_after_secs)) => {}
                    }
                }
                Err(e) => {
                    warn!(backoff_secs, error = %e, "Telegram getUpdates failed; backing off");
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = next_backoff_secs(backoff_secs);
                }
            }
        }
    }

    pub async fn run_alerts_loop(self: Arc<Self>, mut shutdown_rx: watch::Receiver<bool>) {
        let poll_interval = Duration::from_secs(self.config.alert_poll_secs);
        let mut dedup = SignalDeduplicator::new();
        let mut last_404_log: Option<Instant> = None;

        info!(
            poll_secs = self.config.alert_poll_secs,
            default_push = self.config.signal_push_default,
            "Starting background alerts poller"
        );

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            match self.api.get_signals(20).await {
                Ok(SignalsPollResult::NotAvailable) => {
                    self.signals_available.store(false, Ordering::Relaxed);
                    let should_log = last_404_log
                        .map(|t| t.elapsed() >= Duration::from_secs(60))
                        .unwrap_or(true);
                    if should_log {
                        debug!("GET /api/v1/alerts/signals returned 404; waiting silently");
                        last_404_log = Some(Instant::now());
                    }
                }
                Ok(SignalsPollResult::Available(signals)) => {
                    self.signals_available.store(true, Ordering::Relaxed);
                    let new_signals = dedup.ingest(&signals);
                    if !new_signals.is_empty() {
                        self.broadcast_signals(&new_signals).await;
                    }
                }
                Err(e) => {
                    debug!(error = %e, "Transient error polling /api/v1/alerts/signals");
                }
            }

            tokio::select! {
                _ = shutdown_rx.changed() => {
                    info!("Alerts loop received shutdown signal");
                    break;
                }
                _ = sleep(poll_interval) => {}
            }
        }
    }

    async fn broadcast_signals(&self, signals: &[SignalAlert]) {
        let targets: Vec<i64> = {
            let prefs = self.alert_prefs.read().await;
            self.config
                .allowed_chat_ids
                .iter()
                .copied()
                .filter(|id| prefs.get(id).copied().unwrap_or(self.config.signal_push_default))
                .collect()
        };

        if targets.is_empty() {
            return;
        }

        for sig in signals {
            let text = render_signal_card(sig);
            let kb = signal_keyboard(sig);
            for &chat_id in &targets {
                if let Err(e) = self.tg.send_message(chat_id, &text, Some(&kb)).await {
                    warn!(chat_id, signal_id = sig.id, error = %e, "Failed to push signal alert");
                }
            }
        }
    }

    pub async fn handle_update(&self, update: TgUpdate) {
        if let Some(msg) = update.message {
            if !self.authorize_chat(msg.chat.id, "message") {
                return;
            }
            self.handle_message(msg).await;
        } else if let Some(cb) = update.callback_query {
            let chat_id = match cb.message.as_ref() {
                Some(m) => m.chat.id,
                None => return,
            };
            if !self.authorize_chat(chat_id, "callback_query") {
                return;
            }
            self.handle_callback(cb).await;
        }
    }

    async fn handle_message(&self, msg: TgMessage) {
        let chat_id = msg.chat.id;
        let text = match msg.text.as_deref() {
            Some(t) => t,
            None => return,
        };

        let Some(cmd) = parse_command(text) else {
            return;
        };

        match cmd {
            BotCommand::Start | BotCommand::Help => {
                let kb = main_menu_keyboard();
                self.send_safe(chat_id, &render_start_help(), Some(&kb)).await;
            }
            BotCommand::Status => {
                let health = self.api.get_health().await.ok();
                let strip = self.api.get_watchlist_strip().await.ok();
                let enabled = self.is_alerts_enabled(chat_id).await;
                let sig_ok = self.signals_available.load(Ordering::Relaxed);
                let body = render_status(
                    health.as_ref(),
                    strip.as_ref(),
                    enabled,
                    self.config.alert_poll_secs,
                    sig_ok,
                );
                self.send_safe(chat_id, &body, None).await;
            }
            BotCommand::Market => {
                let (body, kb) = self.build_market_view().await;
                self.send_safe(chat_id, &body, Some(&kb)).await;
            }
            BotCommand::Coin { ticker, venue } => {
                if ticker.is_empty() {
                    self.send_safe(
                        chat_id,
                        "Использование: <code>/coin &lt;TICKER&gt; [bybit|okx]</code>\nПример: <code>/coin SUI</code> или <code>/coin NOT okx</code>",
                        None,
                    )
                    .await;
                    return;
                }
                self.handle_coin_command(chat_id, &ticker, venue.as_deref())
                    .await;
            }
            BotCommand::Search { query } => {
                if query.is_empty() {
                    self.send_safe(
                        chat_id,
                        "Использование: <code>/search &lt;QUERY&gt;</code>\nПример: <code>/search SUI</code>",
                        None,
                    )
                    .await;
                    return;
                }
                self.handle_search_command(chat_id, &query).await;
            }
            BotCommand::Signals => {
                let (body, kb) = self.build_signals_view().await;
                self.send_safe(chat_id, &body, Some(&kb)).await;
            }
            BotCommand::Paper => {
                let (body, kb) = self.build_paper_view().await;
                self.send_safe(chat_id, &body, kb.as_ref()).await;
            }
            BotCommand::Open {
                ticker,
                venue,
                notional_usd,
            } => {
                if ticker.is_empty() {
                    self.send_safe(
                        chat_id,
                        "Использование: <code>/open &lt;TICKER&gt; [bybit|okx] [notional]</code>\nПример: <code>/open SUI bybit 500</code>",
                        None,
                    )
                    .await;
                    return;
                }
                let sym = normalize_symbol(&ticker);
                let reply = self
                    .execute_open_paper(&sym, venue.as_deref(), notional_usd)
                    .await;
                self.send_safe(chat_id, &reply, None).await;
            }
            BotCommand::Close { id } => {
                if id.is_empty() {
                    self.send_safe(chat_id, "Использование: <code>/close &lt;ID&gt;</code>", None)
                        .await;
                    return;
                }
                let reply = self.execute_close_paper(&id).await;
                self.send_safe(chat_id, &reply, None).await;
            }
            BotCommand::Profile => {
                let kb = profiles_keyboard();
                self.send_safe(
                    chat_id,
                    "<b>⚙️ Профиль площадки исполнения</b>\nВыберите профиль для расчёта комиссий и горизонта:",
                    Some(&kb),
                )
                .await;
            }
            BotCommand::Alerts { enable } => match enable {
                Some(flag) => {
                    self.set_alerts_enabled(chat_id, flag).await;
                    let msg = if flag {
                        "🔔 Авто-рассылка новых сигналов <b>включена</b> для этого чата."
                    } else {
                        "🔕 Авто-рассылка новых сигналов <b>выключена</b> для этого чата."
                    };
                    self.send_safe(chat_id, msg, None).await;
                }
                None => {
                    let cur = if self.is_alerts_enabled(chat_id).await {
                        "ВКЛ"
                    } else {
                        "ВЫКЛ"
                    };
                    self.send_safe(
                        chat_id,
                        &format!(
                            "Текущий статус пуш-алертов: <b>{cur}</b>.\nИспользование: <code>/alerts on</code> или <code>/alerts off</code>"
                        ),
                        None,
                    )
                    .await;
                }
            },
            BotCommand::Unknown(other) => {
                self.send_safe(
                    chat_id,
                    &format!(
                        "Неизвестная команда <code>/{}</code>. Отправьте /help для списка команд.",
                        escape_html(&other)
                    ),
                    None,
                )
                .await;
            }
        }
    }

    async fn handle_callback(&self, cb: TgCallbackQuery) {
        let Some(msg) = cb.message else {
            return;
        };
        let chat_id = msg.chat.id;
        let message_id = msg.message_id;
        let Some(raw_data) = cb.data.as_deref() else {
            let _ = self.tg.answer_callback_query(&cb.id, None, false).await;
            return;
        };

        let Some(action) = CallbackAction::decode(raw_data) else {
            let _ = self
                .tg
                .answer_callback_query(&cb.id, Some("Устаревшая кнопка"), false)
                .await;
            return;
        };

        match action {
            CallbackAction::Market => {
                let (body, kb) = self.build_market_view().await;
                let _ = self.tg.answer_callback_query(&cb.id, Some("Обновлено"), false).await;
                self.edit_or_send(chat_id, message_id, &body, Some(&kb)).await;
            }
            CallbackAction::Paper => {
                let (body, kb) = self.build_paper_view().await;
                let _ = self
                    .tg
                    .answer_callback_query(&cb.id, Some("Портфель обновлён"), false)
                    .await;
                self.edit_or_send(chat_id, message_id, &body, kb.as_ref()).await;
            }
            CallbackAction::Signals => {
                let (body, kb) = self.build_signals_view().await;
                let _ = self.tg.answer_callback_query(&cb.id, Some("Сигналы"), false).await;
                self.edit_or_send(chat_id, message_id, &body, Some(&kb)).await;
            }
            CallbackAction::ProfilesMenu => {
                let kb = profiles_keyboard();
                let _ = self.tg.answer_callback_query(&cb.id, None, false).await;
                self.edit_or_send(
                    chat_id,
                    message_id,
                    "<b>⚙️ Профиль площадки исполнения</b>\nВыберите профиль:",
                    Some(&kb),
                )
                .await;
            }
            CallbackAction::SetProfile(profile) => {
                let (toast, body) = match self.api.set_profile(&profile).await {
                    Ok(ProfileSetResult::Updated { profile }) => (
                        format!("Профиль: {profile}"),
                        format!(
                            "✅ Профиль исполнения переключён на <b><code>{}</code></b>.",
                            escape_html(&profile)
                        ),
                    ),
                    Ok(ProfileSetResult::Rejected(err)) => (
                        "Отклонено".to_string(),
                        format!("⚠️ Сервер отклонил профиль: <code>{}</code>", escape_html(&err)),
                    ),
                    Ok(ProfileSetResult::Unauthorized(err)) => (
                        "Требуется авторизация".to_string(),
                        format!(
                            "🔒 Требуется cookie-сессия (<code>QUANTPULSE_COOKIE</code>): {}",
                            escape_html(&err)
                        ),
                    ),
                    Err(e) => (
                        "Ошибка API".to_string(),
                        format!(
                            "❌ Ошибка переключения профиля: <code>{}</code>",
                            escape_html(&e.to_string())
                        ),
                    ),
                };
                let _ = self.tg.answer_callback_query(&cb.id, Some(&toast), false).await;
                let kb = profiles_keyboard();
                self.edit_or_send(chat_id, message_id, &body, Some(&kb)).await;
            }
            CallbackAction::CoinAnalysis { venue, symbol } => {
                let _ = self
                    .tg
                    .answer_callback_query(&cb.id, Some("Загрузка анализа…"), false)
                    .await;
                match self.api.get_instrument(&venue, &symbol).await {
                    Ok(detail) => {
                        let can_open = detail
                            .decision
                            .as_ref()
                            .map(|d| {
                                !d.action.eq_ignore_ascii_case("NoTrade") && !d.action.is_empty()
                            })
                            .unwrap_or(false);
                        let body = render_coin_card(&detail);
                        let kb = coin_keyboard(&detail.venue, &detail.symbol, can_open);
                        self.edit_or_send(chat_id, message_id, &body, Some(&kb)).await;
                    }
                    Err(e) => {
                        let err_msg = format!(
                            "❌ Не удалось загрузить <code>{}</code> [{}]: <code>{}</code>",
                            escape_html(&symbol),
                            venue_badge(&venue),
                            escape_html(&e.to_string())
                        );
                        self.send_safe(chat_id, &err_msg, None).await;
                    }
                }
            }
            CallbackAction::OpenPaper { venue, symbol } => {
                let reply = self.execute_open_paper(&symbol, Some(&venue), None).await;
                let _ = self
                    .tg
                    .answer_callback_query(&cb.id, Some("Запрос отправлен"), false)
                    .await;
                self.send_safe(chat_id, &reply, None).await;
            }
            CallbackAction::ClosePaper { id } => {
                let reply = self.execute_close_paper(&id).await;
                let _ = self
                    .tg
                    .answer_callback_query(&cb.id, Some("Позиция обработана"), false)
                    .await;
                self.send_safe(chat_id, &reply, None).await;
                let (paper_body, paper_kb) = self.build_paper_view().await;
                self.edit_or_send(chat_id, message_id, &paper_body, paper_kb.as_ref())
                    .await;
            }
        }
    }

    async fn handle_coin_command(&self, chat_id: i64, ticker: &str, venue: Option<&str>) {
        if let Some(v) = venue {
            let sym = normalize_symbol(ticker);
            self.send_coin_detail(chat_id, v, &sym).await;
            return;
        }

        let target_norm = normalize_symbol(ticker);
        let target_short = short_symbol_name(&target_norm);

        if let Ok(results) = self.api.search_instruments(&target_short, None, 10).await {
            let mut exact: Vec<(String, String)> = Vec::new();
            let mut seen_venues = HashSet::new();
            for item in &results {
                let matches_sym = item.symbol.eq_ignore_ascii_case(&target_norm)
                    || short_symbol_name(&item.symbol).eq_ignore_ascii_case(&target_short);
                if matches_sym && !item.venue.is_empty() && seen_venues.insert(item.venue.clone()) {
                    exact.push((item.venue.clone(), item.symbol.clone()));
                }
            }

            if exact.len() >= 2 {
                let mut buttons = Vec::new();
                for (v, sym) in &exact {
                    if let Some(cb) = (CallbackAction::CoinAnalysis {
                        venue: v.clone(),
                        symbol: sym.clone(),
                    })
                    .encode()
                    {
                        buttons.push(InlineKeyboardButton::callback(
                            format!("{} · {}", venue_badge(v), short_symbol_name(sym)),
                            cb,
                        ));
                    }
                }
                let kb = InlineKeyboardMarkup {
                    inline_keyboard: vec![buttons],
                };
                self.send_safe(
                    chat_id,
                    &format!(
                        "<b>🔎 {}</b> найден на нескольких биржах. Выберите площадку:",
                        escape_html(&target_short)
                    ),
                    Some(&kb),
                )
                .await;
                return;
            }

            if let Some((v, sym)) = exact.first() {
                self.send_coin_detail(chat_id, v, sym).await;
                return;
            }
        }

        self.send_coin_detail(chat_id, "BybitLinear", &target_norm).await;
    }

    async fn send_coin_detail(&self, chat_id: i64, venue: &str, symbol: &str) {
        match self.api.get_instrument(venue, symbol).await {
            Ok(detail) => {
                let can_open = detail
                    .decision
                    .as_ref()
                    .map(|d| !d.action.eq_ignore_ascii_case("NoTrade") && !d.action.is_empty())
                    .unwrap_or(false);
                let body = render_coin_card(&detail);
                let kb = coin_keyboard(&detail.venue, &detail.symbol, can_open);
                self.send_safe(chat_id, &body, Some(&kb)).await;
            }
            Err(e) => {
                let msg = format!(
                    "❌ Не удалось получить карточку <code>{}</code> [{}]: <code>{}</code>",
                    escape_html(symbol),
                    venue_badge(venue),
                    escape_html(&e.to_string())
                );
                self.send_safe(chat_id, &msg, None).await;
            }
        }
    }

    async fn handle_search_command(&self, chat_id: i64, query: &str) {
        match self.api.search_instruments(query, None, 10).await {
            Ok(items) => {
                let body = render_search_results(query, &items);
                let mut rows = Vec::new();
                for chunk in items.iter().take(10).collect::<Vec<_>>().chunks(2) {
                    let mut row = Vec::new();
                    for item in chunk {
                        let venue = if item.venue.is_empty() {
                            "BybitLinear"
                        } else {
                            item.venue.as_str()
                        };
                        if let Some(cb) = (CallbackAction::CoinAnalysis {
                            venue: venue.to_string(),
                            symbol: item.symbol.clone(),
                        })
                        .encode()
                        {
                            row.push(InlineKeyboardButton::callback(
                                format!(
                                    "{} ({})",
                                    short_symbol_name(&item.symbol),
                                    venue_badge(venue)
                                ),
                                cb,
                            ));
                        }
                    }
                    if !row.is_empty() {
                        rows.push(row);
                    }
                }
                let kb = if rows.is_empty() {
                    None
                } else {
                    Some(InlineKeyboardMarkup {
                        inline_keyboard: rows,
                    })
                };
                self.send_safe(chat_id, &body, kb.as_ref()).await;
            }
            Err(e) => {
                self.send_safe(
                    chat_id,
                    &format!("❌ Ошибка поиска: <code>{}</code>", escape_html(&e.to_string())),
                    None,
                )
                .await;
            }
        }
    }

    async fn build_market_view(&self) -> (String, InlineKeyboardMarkup) {
        let summary = self.api.get_widget_summary().await.ok();
        let strip = self.api.get_watchlist_strip().await.ok();
        (
            render_market(summary.as_ref(), strip.as_ref()),
            market_keyboard(),
        )
    }

    async fn build_signals_view(&self) -> (String, InlineKeyboardMarkup) {
        let kb = InlineKeyboardMarkup {
            inline_keyboard: vec![vec![
                InlineKeyboardButton::callback("🔄 Обновить", "s"),
                InlineKeyboardButton::callback("📊 Рынок", "m"),
            ]],
        };
        match self.api.get_signals(20).await {
            Ok(SignalsPollResult::Available(mut list)) => {
                self.signals_available.store(true, Ordering::Relaxed);
                list.sort_by(|a, b| b.id.cmp(&a.id));
                (render_signals_list(&list, true), kb)
            }
            Ok(SignalsPollResult::NotAvailable) => {
                self.signals_available.store(false, Ordering::Relaxed);
                (render_signals_list(&[], false), kb)
            }
            Err(e) => (
                format!(
                    "❌ Не удалось получить сигналы: <code>{}</code>",
                    escape_html(&e.to_string())
                ),
                kb,
            ),
        }
    }

    async fn build_paper_view(&self) -> (String, Option<InlineKeyboardMarkup>) {
        match self.api.get_paper().await {
            Ok(state) => {
                let ids: Vec<String> = state.open_positions.iter().map(|p| p.id.clone()).collect();
                (render_paper_card(&state), Some(paper_keyboard(&ids)))
            }
            Err(e) => (
                format!(
                    "❌ Не удалось загрузить Paper-портфель: <code>{}</code>",
                    escape_html(&e.to_string())
                ),
                Some(paper_keyboard(&[])),
            ),
        }
    }

    async fn execute_open_paper(
        &self,
        symbol: &str,
        venue: Option<&str>,
        notional_usd: Option<f64>,
    ) -> String {
        match self.api.open_paper(symbol, venue, notional_usd).await {
            Ok(PaperOpenResult::Opened(pos)) => format!(
                "✅ <b>Открыта Paper-позиция #{}</b>\n\
                 • Инструмент: <b>{}</b> [<i>{}</i>] ({})\n\
                 • Вход: <code>{}</code> · Объём: <code>{}</code>\n\
                 • SL: <code>{}</code> · TP: <code>{}</code>",
                escape_html(&pos.id),
                escape_html(&pos.symbol),
                venue_badge(&pos.venue),
                escape_html(&pos.side),
                fmt_price(pos.entry_price),
                fmt_usd(pos.notional_usd),
                fmt_price(pos.stop_loss_price),
                fmt_price(pos.take_profit_price),
            ),
            Ok(PaperOpenResult::Vetoed {
                message,
                veto_reasons,
            }) => {
                let mut out = format!(
                    "⛔ <b>Сделка по {} отклонена (Veto / NoTrade)</b>\n",
                    escape_html(symbol)
                );
                if !message.is_empty() {
                    out.push_str(&format!("<i>{}</i>\n", escape_html(&message)));
                }
                if !veto_reasons.is_empty() {
                    out.push_str("\n<b>Причины:</b>\n");
                    for r in veto_reasons.iter().take(5) {
                        out.push_str(&format!("• {}\n", escape_html(r)));
                    }
                }
                out
            }
            Ok(PaperOpenResult::Unauthorized(msg)) => format!(
                "🔒 Сервер требует авторизацию для Paper-торговли (задайте <code>QUANTPULSE_COOKIE</code>): {}",
                escape_html(&msg)
            ),
            Err(e) => format!(
                "❌ Ошибка открытия Paper-сделки: <code>{}</code>",
                escape_html(&e.to_string())
            ),
        }
    }

    async fn execute_close_paper(&self, id: &str) -> String {
        match self.api.close_paper(id).await {
            Ok(PaperCloseResult::Closed(tr)) => format!(
                "✅ <b>Позиция #{} закрыта</b> ({})\n• Реализ. PnL: <code>{}</code> ({})",
                escape_html(&tr.id),
                escape_html(&tr.symbol),
                fmt_signed_usd(tr.realized_pnl_usd),
                fmt_signed_pct(tr.realized_pnl_pct),
            ),
            Ok(PaperCloseResult::Rejected(msg)) => format!(
                "⚠️ Не удалось закрыть позицию <code>#{}</code>: {}",
                escape_html(id),
                escape_html(&msg)
            ),
            Ok(PaperCloseResult::Unauthorized(msg)) => format!(
                "🔒 Сервер требует авторизацию (<code>QUANTPULSE_COOKIE</code>): {}",
                escape_html(&msg)
            ),
            Err(e) => format!(
                "❌ Ошибка закрытия позиции: <code>{}</code>",
                escape_html(&e.to_string())
            ),
        }
    }

    async fn send_safe(
        &self,
        chat_id: i64,
        html_text: &str,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) {
        if let Err(e) = self.tg.send_message(chat_id, html_text, reply_markup).await {
            warn!(chat_id, error = %e, "Failed to send Telegram message");
        }
    }

    async fn edit_or_send(
        &self,
        chat_id: i64,
        message_id: i64,
        html_text: &str,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) {
        if let Err(e) = self
            .tg
            .edit_message_text(chat_id, message_id, html_text, reply_markup)
            .await
        {
            debug!(chat_id, message_id, error = %e, "editMessageText failed; falling back to sendMessage");
            self.send_safe(chat_id, html_text, reply_markup).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn test_config(allowed: &[i64]) -> BotConfig {
        BotConfig {
            telegram_bot_token: "123:TEST_TOKEN".to_string(),
            allowed_chat_ids: allowed.iter().copied().collect::<HashSet<_>>(),
            quantpulse_url: "http://127.0.0.1:8787".to_string(),
            alert_poll_secs: 5,
            signal_push_default: true,
            quantpulse_cookie: None,
        }
    }

    #[test]
    fn test_parse_commands() {
        assert_eq!(
            parse_command("/coin NOT okx"),
            Some(BotCommand::Coin {
                ticker: "NOT".to_string(),
                venue: Some("OkxSwap".to_string()),
            })
        );
        assert_eq!(
            parse_command("/coin@QuantPulseBot SUI"),
            Some(BotCommand::Coin {
                ticker: "SUI".to_string(),
                venue: None,
            })
        );
        assert_eq!(
            parse_command("/open SUI bybit 500"),
            Some(BotCommand::Open {
                ticker: "SUI".to_string(),
                venue: Some("BybitLinear".to_string()),
                notional_usd: Some(500.0),
            })
        );
        assert_eq!(
            parse_command("/open BTC 250"),
            Some(BotCommand::Open {
                ticker: "BTC".to_string(),
                venue: None,
                notional_usd: Some(250.0),
            })
        );
        assert_eq!(
            parse_command("/alerts off"),
            Some(BotCommand::Alerts { enable: Some(false) })
        );
        assert_eq!(
            parse_command("/alerts on"),
            Some(BotCommand::Alerts { enable: Some(true) })
        );
        assert_eq!(
            parse_command("/close 42"),
            Some(BotCommand::Close {
                id: "42".to_string()
            })
        );
        assert_eq!(parse_command("plain text message"), None);
    }

    #[test]
    fn test_callback_data_roundtrip_and_64_byte_limit() {
        let samples = vec![
            CallbackAction::Market,
            CallbackAction::Paper,
            CallbackAction::Signals,
            CallbackAction::ProfilesMenu,
            CallbackAction::SetProfile("TelegramWalletSpot".to_string()),
            CallbackAction::CoinAnalysis {
                venue: "BybitLinear".to_string(),
                symbol: "1000PEPE-USDT".to_string(),
            },
            CallbackAction::OpenPaper {
                venue: "OkxSwap".to_string(),
                symbol: "NOT-USDT".to_string(),
            },
            CallbackAction::ClosePaper {
                id: "pos-12345".to_string(),
            },
        ];

        for action in samples {
            let encoded = action.encode().expect("standard action must fit in <= 64 bytes");
            assert!(
                encoded.len() <= MAX_CALLBACK_DATA_BYTES,
                "callback_data '{encoded}' exceeded 64 bytes"
            );
            let decoded = CallbackAction::decode(&encoded).expect("must decode cleanly");
            assert_eq!(decoded, action);
        }

        let huge = CallbackAction::ClosePaper {
            id: "x".repeat(70),
        };
        assert!(huge.encode().is_none());
        assert!(CallbackAction::decode(&format!("cl:{}", "x".repeat(70))).is_none());
    }

    #[test]
    fn test_unauthorized_chat_id_filtering() {
        let cfg = Arc::new(test_config(&[10001, 20002]));
        let api = Arc::new(QuantApiClient::new(cfg.quantpulse_url.clone(), None).unwrap());
        let tg = Arc::new(
            TelegramClient::new(cfg.telegram_bot_token.clone(), POLL_TIMEOUT_SECS).unwrap(),
        );
        let app = BotApp::new(cfg, api, tg);

        assert!(app.authorize_chat(10001, "message"));
        assert!(app.authorize_chat(20002, "callback_query"));
        assert!(!app.authorize_chat(99999, "message"));
        assert!(!app.authorize_chat(-100555, "callback_query"));
    }

    #[test]
    fn test_signal_deduplicator_does_not_spam_on_startup() {
        let mut dedup = SignalDeduplicator::new();

        let make_sig = |id: u64| SignalAlert {
            id,
            venue: "BybitLinear".to_string(),
            symbol: "SUI-USDT".to_string(),
            action: "Long".to_string(),
            ..SignalAlert::default()
        };

        let initial = dedup.ingest(&[make_sig(10), make_sig(12), make_sig(11)]);
        assert!(initial.is_empty());

        let repeat = dedup.ingest(&[make_sig(10), make_sig(11), make_sig(12)]);
        assert!(repeat.is_empty());

        let fresh = dedup.ingest(&[make_sig(12), make_sig(14), make_sig(13)]);
        let ids: Vec<u64> = fresh.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![13, 14]);

        assert!(dedup.ingest(&[make_sig(14)]).is_empty());
    }
}
