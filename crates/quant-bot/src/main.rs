mod api;
mod bot;
mod config;
mod format;
mod telegram;

use std::process::ExitCode;
use std::sync::Arc;

use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::api::QuantApiClient;
use crate::bot::{BotApp, POLL_TIMEOUT_SECS};
use crate::config::BotConfig;
use crate::telegram::TelegramClient;

#[tokio::main]
async fn main() -> ExitCode {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("quant_bot=info,warn"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let config = match BotConfig::from_env() {
        Ok(cfg) => Arc::new(cfg),
        Err(err) => {
            eprintln!("Configuration error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let api = match QuantApiClient::new(
        config.quantpulse_url.clone(),
        config.quantpulse_cookie.clone(),
    ) {
        Ok(c) => Arc::new(c),
        Err(err) => {
            error!("Failed to initialize quant-server HTTP client: {err}");
            return ExitCode::FAILURE;
        }
    };

    let tg = match TelegramClient::new(config.telegram_bot_token.clone(), POLL_TIMEOUT_SECS) {
        Ok(c) => Arc::new(c),
        Err(err) => {
            error!("Failed to initialize Telegram HTTP client: {err}");
            return ExitCode::FAILURE;
        }
    };

    let app = Arc::new(BotApp::new(Arc::clone(&config), api, tg));
    app.register_commands().await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let poll_app = Arc::clone(&app);
    let poll_rx = shutdown_rx.clone();
    let alerts_app = Arc::clone(&app);
    let alerts_rx = shutdown_rx;

    let ctrl_c_task = async move {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!("Failed to listen for Ctrl+C: {e}");
            return;
        }
        info!("Received Ctrl+C — shutting down quant-bot gracefully");
        let _ = shutdown_tx.send(true);
    };

    tokio::select! {
        _ = ctrl_c_task => {},
        _ = poll_app.run_polling_loop(poll_rx) => {},
        _ = alerts_app.run_alerts_loop(alerts_rx) => {},
    }

    info!("quant-bot exited cleanly");
    ExitCode::SUCCESS
}
