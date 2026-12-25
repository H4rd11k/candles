use crate::api::{
    HealthStatus, InstrumentDetail, InstrumentSearchItem, PaperState, SignalAlert, WatchlistStrip,
    WidgetSummary,
};

pub const TELEGRAM_MAX_MESSAGE_LEN: usize = 4096;

pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn short_symbol_name(symbol: &str) -> String {
    let clean = symbol.trim().to_ascii_uppercase();
    if let Some((base, _)) = clean.split_once('-') {
        if !base.is_empty() {
            return base.to_string();
        }
    }
    for quote in ["USDT", "USDC", "USD", "PERP"] {
        if let Some(base) = clean.strip_suffix(quote) {
            if !base.is_empty() {
                return base.to_string();
            }
        }
    }
    clean
}

pub fn fmt_price(price: f64) -> String {
    if !price.is_finite() || price <= 0.0 {
        return "$0.00".to_string();
    }
    let abs = price.abs();
    if abs >= 1_000.0 {
        format!("${}", format_with_commas(price, 2))
    } else if abs >= 10.0 {
        format!("${price:.2}")
    } else if abs >= 1.0 {
        format!("${price:.3}")
    } else if abs >= 0.1 {
        format!("${price:.4}")
    } else if abs >= 0.01 {
        format!("${price:.5}")
    } else if abs >= 0.001 {
        format!("${price:.6}")
    } else if abs >= 0.0001 {
        format!("${price:.7}")
    } else {
        format!("${price:.8}")
    }
}

fn format_with_commas(value: f64, decimals: usize) -> String {
    let sign = if value < 0.0 { "-" } else { "" };
    let fixed = format!("{:.*}", decimals, value.abs());
    let (int_part, frac_part) = match fixed.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (fixed.as_str(), None),
    };

    let bytes = int_part.as_bytes();
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(b as char);
    }

    match frac_part {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

pub fn fmt_signed_pct(v: f64) -> String {
    if !v.is_finite() {
        return "0.00%".to_string();
    }
    format!("{v:+.2}%")
}

pub fn fmt_usd(v: f64) -> String {
    if !v.is_finite() {
        return "$0.00".to_string();
    }
    if v < 0.0 {
        format!("-${}", format_with_commas(v.abs(), 2))
    } else {
        format!("${}", format_with_commas(v, 2))
    }
}

pub fn fmt_signed_usd(v: f64) -> String {
    if !v.is_finite() {
        return "$0.00".to_string();
    }
    if v < 0.0 {
        format!("-${}", format_with_commas(v.abs(), 2))
    } else {
        format!("+${}", format_with_commas(v, 2))
    }
}

pub fn fmt_compact_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let abs = v.abs();
    if abs >= 1_000_000_000.0 {
        format!("{:.2}B", v / 1_000_000_000.0)
    } else if abs >= 1_000_000.0 {
        format!("{:.2}M", v / 1_000_000.0)
    } else if abs >= 1_000.0 {
        format!("{:.1}K", v / 1_000.0)
    } else {
        format!("{v:.1}")
    }
}

pub fn action_badge(action: &str) -> &'static str {
    match action.trim().to_ascii_uppercase().as_str() {
        "LONG" | "BUY" => "🟢 LONG",
        "SHORT" | "SELL" => "🔴 SHORT",
        _ => "⚪ NO TRADE",
    }
}

pub fn venue_badge(venue: &str) -> &'static str {
    match venue {
        "BybitLinear" | "BybitSpot" => "Bybit",
        "OkxSwap" => "OKX",
        "BinanceSpot" | "BinancePerp" => "Binance",
        _ => "Venue",
    }
}

pub fn truncate_telegram_html(text: &str, max_len: usize) -> String {
    if text.chars().count() <= max_len {
        return text.to_string();
    }
    let suffix = "\n…<i>(обрезано)</i>";
    let suffix_len = suffix.chars().count();
    let budget = max_len.saturating_sub(suffix_len + 16);

    let mut out = String::new();
    let mut used = 0usize;
    for line in text.lines() {
        let line_len = line.chars().count() + usize::from(!out.is_empty());
        if used + line_len > budget {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
            used += 1;
        }
        out.push_str(line);
        used += line.chars().count();
    }

    if out.is_empty() {
        let plain: String = text
            .chars()
            .filter(|&c| c != '<' && c != '>')
            .take(budget)
            .collect();
        return format!("{plain}{suffix}");
    }

    format!("{out}{suffix}")
}

pub fn render_start_help() -> String {
    let text = "\
<b>⚡ QuantPulse Companion Bot</b>\n\
Автономный Telegram-клиент поверх REST API <code>quant-server</code>.\n\n\
<b>Основные команды:</b>\n\
• /market — обзор базовых пар (BTC/ETH/SOL/BNB) и Bybit/OKX\n\
• /coin <code>&lt;TICKER&gt; [bybit|okx]</code> — детальный разбор монеты\n\
• /search <code>&lt;QUERY&gt;</code> — поиск по каталогу Bybit + OKX\n\
• /signals — последние 5 валидных сигналов\n\
• /paper — состояние Paper-портфеля и открытые позиции\n\
• /open <code>&lt;TICKER&gt; [bybit|okx] [notional]</code> — открыть Paper-сделку\n\
• /close <code>&lt;ID&gt;</code> — закрыть Paper-позицию\n\
• /profile — выбор профиля площадки исполнения\n\
• /alerts <code>on|off</code> — авто-пуш новых сигналов\n\
• /status — здоровье <code>quant-server</code> и биржевых фидов";
    truncate_telegram_html(text, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_status(
    health: Option<&HealthStatus>,
    strip: Option<&WatchlistStrip>,
    alerts_enabled: bool,
    poll_secs: u64,
    signals_available: bool,
) -> String {
    let mut s = String::from("<b>🩺 Статус QuantPulse</b>\n\n");
    match health {
        Some(h) => {
            let age_str = h
                .live_age_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "n/a".to_string());
            s.push_str(&format!(
                "• Сервер: 🟢 <b>online</b>\n\
                 • Режим: <code>{}</code>\n\
                 • Фид: <code>{}</code> (возраст тика: <code>{}</code>)\n\
                 • WS-клиенты: <code>{}</code>\n",
                escape_html(&h.mode),
                escape_html(&h.feed_status),
                escape_html(&age_str),
                h.ws_clients
            ));
        }
        None => {
            s.push_str("• Сервер: 🔴 <b>недоступен</b> (проверьте QUANTPULSE_URL)\n");
        }
    }

    if let Some(st) = strip {
        let bybit = if st.bybit_connected { "🟢 ON" } else { "🔴 OFF" };
        let okx = if st.okx_connected { "🟢 ON" } else { "🔴 OFF" };
        s.push_str(&format!("• Биржи: Bybit {bybit} · OKX {okx}\n"));
    }

    let push_str = if alerts_enabled {
        format!("🟢 ВКЛ (опрос каждые {poll_secs}с)")
    } else {
        "🔕 ВЫКЛ (/alerts on)".to_string()
    };
    let sig_ep = if signals_available {
        "активен"
    } else {
        "ожидает /api/v1/alerts/signals"
    };
    s.push_str(&format!(
        "• Пуш-алерты: {push_str}\n• Канал сигналов: <code>{sig_ep}</code>"
    ));
    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_market(summary: Option<&WidgetSummary>, strip: Option<&WatchlistStrip>) -> String {
    let mut s = String::from("<b>📊 Обзор рынка QuantPulse</b>\n\n");

    match summary {
        Some(sum) if !sum.symbols.is_empty() => {
            s.push_str("<b>Базовые пары (Binance):</b>\n");
            for row in &sum.symbols {
                let ticker = escape_html(&short_symbol_name(&row.symbol));
                let px = fmt_price(row.price);
                let chg = fmt_signed_pct(row.change_24h_pct);
                let act = action_badge(row.effective_action());
                let ev = row
                    .effective_ev_net_bps()
                    .map(|v| format!(" · EV <code>{v:+.1} bps</code>"))
                    .unwrap_or_default();
                let reg = if row.regime_label.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", escape_html(&row.regime_label))
                };
                s.push_str(&format!(
                    "• <b>{ticker}</b> <code>{px}</code> ({chg}) — {act}{ev}{reg}\n"
                ));
            }
        }
        Some(_) => {
            s.push_str("<b>Базовые пары:</b> <i>нет данных</i>\n");
        }
        None => {
            s.push_str("<b>Базовые пары:</b> ⚠️ <i>ошибка загрузки /api/v1/widget/summary</i>\n");
        }
    }

    s.push('\n');
    match strip {
        Some(st) => {
            let b = if st.bybit_connected { "🟢" } else { "🔴" };
            let o = if st.okx_connected { "🟢" } else { "🔴" };
            s.push_str(&format!("<b>Закреплённые пары</b> (Bybit {b} · OKX {o}):\n"));
            if st.items.is_empty() {
                s.push_str("<i>Нет закреплённых динамических пар</i>\n");
            } else {
                for item in &st.items {
                    let ticker = escape_html(&short_symbol_name(&item.symbol));
                    let venue = venue_badge(&item.venue);
                    let px = fmt_price(item.price);
                    let chg = fmt_signed_pct(item.change_24h_pct);
                    let act = action_badge(item.effective_action());
                    let ev = item
                        .effective_ev_net_bps()
                        .map(|v| format!(" · EV <code>{v:+.1}</code>"))
                        .unwrap_or_default();
                    let reg = if item.regime_label.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", escape_html(&item.regime_label))
                    };
                    s.push_str(&format!(
                        "• <b>{ticker}</b> [<i>{venue}</i>] <code>{px}</code> ({chg}) — {act}{ev}{reg}\n"
                    ));
                }
            }
        }
        None => {
            s.push_str("<i>Watchlist Bybit/OKX временно недоступен</i>\n");
        }
    }

    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_coin_card(detail: &InstrumentDetail) -> String {
    let ticker = escape_html(&short_symbol_name(&detail.symbol));
    let full_sym = escape_html(&detail.symbol);
    let venue = venue_badge(&detail.venue);
    let px = fmt_price(detail.price);
    let chg = fmt_signed_pct(detail.change_24h_pct);

    let mut s = format!(
        "<b>📈 {ticker}</b> (<code>{full_sym}</code> · <i>{venue}</i>)\n\
         Цена: <b><code>{px}</code></b> ({chg})\n\
         Режим: <code>{}</code> · Качество: <code>{:.0}%</code>\n",
        escape_html(&detail.regime_label),
        detail.confidence_quality
    );

    let mut metrics_parts = Vec::new();
    if let Some(flow) = detail.orderflow.as_ref() {
        metrics_parts.push(format!("VPIN <code>{:.0}%</code>", flow.vpin * 100.0));
    }
    if let Some(reg) = detail.regime.as_ref() {
        metrics_parts.push(format!("Hurst <code>{:.2}</code>", reg.hurst_rs));
    }
    if let Some(ob) = detail.orderbook.as_ref() {
        metrics_parts.push(format!("Spread <code>{:.1} bps</code>", ob.spread_bps));
    }
    if !metrics_parts.is_empty() {
        s.push_str(&format!("Микроструктура: {}\n", metrics_parts.join(" · ")));
    }

    if let Some(deriv) = detail.derivatives.as_ref() {
        s.push_str(&format!(
            "Деривативы: Funding <code>{:+.4}%</code> (год. <code>{:+.1}%</code>) · OI <code>{}</code> ({})\n",
            deriv.funding_rate_pct,
            deriv.annualized_funding_pct,
            fmt_compact_number(deriv.open_interest),
            fmt_signed_pct(deriv.oi_change_pct),
        ));
    }

    s.push('\n');
    if let Some(dec) = detail.decision.as_ref() {
        let be_bps = dec
            .breakeven_bps
            .unwrap_or_else(|| dec.expected_gross_bps.max(0.0));
        s.push_str(&format!(
            "<b>Вердикт:</b> {} (горизонт <code>{}м</code>)\n\
             • Entry: <code>{}</code>\n\
             • SL: <code>{}</code> · TP: <code>{}</code>\n\
             • P(win): <code>{:.1}%</code> · R:R: <code>{:.2}</code>\n\
             • EV_net: <code>{:+.1} bps</code> · Издержки: <code>{:.1} bps</code> · BE: <code>{:.1} bps</code>\n",
            action_badge(&dec.action),
            dec.horizon_mins.max(1),
            fmt_price(dec.entry_price),
            fmt_price(dec.stop_loss_price),
            fmt_price(dec.take_profit_price),
            dec.p_win * 100.0,
            dec.reward_risk_ratio,
            dec.ev_net_bps,
            dec.cost.total_cost_bps,
            be_bps
        ));

        if let Some(plan) = detail.position_plan.as_ref() {
            s.push_str(&format!(
                "• QP Size: <code>{:.1}%</code> (<code>{}</code>, риск до SL <code>{}</code> · лимит: <code>{}</code>)\n",
                plan.allocation_pct,
                fmt_usd(plan.notional_usd),
                fmt_usd(plan.risk_to_stop_usd),
                escape_html(&plan.binding_constraint)
            ));
        }

        if !dec.veto_reasons.is_empty() {
            s.push_str("\n<b>Причины Veto:</b>\n");
            for reason in dec.veto_reasons.iter().take(4) {
                s.push_str(&format!("• {}\n", escape_html(reason)));
            }
        }
    } else {
        s.push_str("<i>Нет расчёта TradeDecision для этого актива</i>\n");
    }

    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_signal_card(sig: &SignalAlert) -> String {
    let ticker = escape_html(&short_symbol_name(&sig.symbol));
    let venue = venue_badge(&sig.venue);
    let mut s = format!(
        "<b>🚨 Сигнал #{} — {} {}</b> [<i>{}</i>]\n\
         • Горизонт: <code>{}м</code>\n\
         • Entry: <code>{}</code>\n\
         • SL: <code>{}</code> · TP: <code>{}</code>\n\
         • P(win): <code>{:.1}%</code> · R:R: <code>{:.2}</code> · EV_net: <code>{:+.1} bps</code> · Издержки: <code>{:.1} bps</code>\n",
        sig.id,
        action_badge(&sig.action),
        ticker,
        venue,
        sig.horizon_mins.max(1),
        fmt_price(sig.entry_price),
        fmt_price(sig.stop_loss_price),
        fmt_price(sig.take_profit_price),
        sig.p_win * 100.0,
        sig.reward_risk_ratio,
        sig.ev_net_bps,
        sig.total_cost_bps,
    );

    if !sig.regime_label.is_empty() {
        s.push_str(&format!("• Режим: <code>{}</code>\n", escape_html(&sig.regime_label)));
    }
    if let Some(notional) = sig.notional_usd {
        if let Some(alloc) = sig.allocation_pct {
            s.push_str(&format!(
                "• QP Size: <code>{alloc:.1}%</code> (<code>{}</code>)\n",
                fmt_usd(notional)
            ));
        } else {
            s.push_str(&format!("• Реком. объём: <code>{}</code>\n", fmt_usd(notional)));
        }
    }
    if let Some(first_reason) = sig.rationale.first() {
        s.push_str(&format!("• <i>{}</i>\n", escape_html(first_reason)));
    }

    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_signals_list(signals: &[SignalAlert], available: bool) -> String {
    if !available {
        return "<b>📡 Сигналы</b>\n\n<i>Эндпоинт /api/v1/alerts/signals пока не активен на сервере.</i>"
            .to_string();
    }
    if signals.is_empty() {
        return "<b>📡 Последние сигналы</b>\n\n<i>Пока нет валидных сигналов (Veto-фильтры держат капитал вне рынка).</i>"
            .to_string();
    }

    let mut s = String::from("<b>📡 Последние сигналы (до 5)</b>\n\n");
    for sig in signals.iter().take(5) {
        let ticker = escape_html(&short_symbol_name(&sig.symbol));
        let venue = venue_badge(&sig.venue);
        s.push_str(&format!(
            "• <b>#{}</b> {} <b>{}</b> [<i>{}</i>] @ <code>{}</code>\n  SL <code>{}</code> · TP <code>{}</code> · EV <code>{:+.1} bps</code> · P <code>{:.0}%</code>\n",
            sig.id,
            action_badge(&sig.action),
            ticker,
            venue,
            fmt_price(sig.entry_price),
            fmt_price(sig.stop_loss_price),
            fmt_price(sig.take_profit_price),
            sig.ev_net_bps,
            sig.p_win * 100.0
        ));
    }
    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_paper_card(paper: &PaperState) -> String {
    let mut s = String::from("<b>💼 Paper-портфель QuantPulse</b>\n\n");
    s.push_str(&format!(
        "• Эквити: <b><code>{}</code></b>\n\
         • Общий PnL: <code>{}</code> ({})\n\
         • Реализ.: <code>{}</code> · Нереализ.: <code>{}</code>\n\
         • WinRate: <code>{:.1}%</code> · PF: <code>{:.2}</code> · MaxDD: <code>{:.2}%</code>\n",
        fmt_usd(paper.equity_usd),
        fmt_signed_usd(paper.total_pnl_usd),
        fmt_signed_pct(paper.total_pnl_pct),
        fmt_signed_usd(paper.realized_pnl_usd),
        fmt_signed_usd(paper.unrealized_pnl_usd),
        paper.win_rate_pct,
        paper.profit_factor,
        paper.max_drawdown_pct,
    ));

    if let Some(prof) = paper.profile.as_deref() {
        s.push_str(&format!("• Профиль: <code>{}</code>\n", escape_html(prof)));
    }

    s.push_str("\n<b>Открытые позиции:</b>\n");
    if paper.open_positions.is_empty() {
        s.push_str("<i>Нет открытых позиций</i>\n");
    } else {
        for pos in &paper.open_positions {
            let ticker = escape_html(&short_symbol_name(&pos.symbol));
            let venue = if pos.venue.is_empty() {
                String::new()
            } else {
                format!(" [<i>{}</i>]", venue_badge(&pos.venue))
            };
            s.push_str(&format!(
                "• <b>#{}</b> {} <b>{}</b>{} · <code>{}</code>\n  Вход <code>{}</code> → Тек. <code>{}</code> · SL <code>{}</code> · TP <code>{}</code>\n  uPnL: <code>{}</code> ({})\n",
                escape_html(&pos.id),
                action_badge(&pos.side),
                ticker,
                venue,
                fmt_usd(pos.notional_usd),
                fmt_price(pos.entry_price),
                fmt_price(pos.mark_price),
                fmt_price(pos.stop_loss_price),
                fmt_price(pos.take_profit_price),
                fmt_signed_usd(pos.unrealized_pnl_usd),
                fmt_signed_pct(pos.unrealized_pnl_pct),
            ));
        }
    }

    // `quant-server` stores `closedTrades` newest-first (`push_front`).
    if !paper.closed_trades.is_empty() {
        s.push_str("\n<b>Последние закрытые (до 3):</b>\n");
        for tr in paper.closed_trades.iter().take(3) {
            let ticker = escape_html(&short_symbol_name(&tr.symbol));
            let reason = if tr.exit_reason.is_empty() {
                String::new()
            } else {
                format!(" · <i>{}</i>", escape_html(&tr.exit_reason))
            };
            s.push_str(&format!(
                "• <b>#{}</b> {} <b>{}</b>: <code>{}</code> ({}){}\n",
                escape_html(&tr.id),
                escape_html(&tr.side),
                ticker,
                fmt_signed_usd(tr.realized_pnl_usd),
                fmt_signed_pct(tr.realized_pnl_pct),
                reason
            ));
        }
    }

    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

pub fn render_search_results(query: &str, items: &[InstrumentSearchItem]) -> String {
    let q = escape_html(query);
    if items.is_empty() {
        return format!(
            "<b>🔍 Поиск:</b> <code>{q}</code>\n\n<i>Ничего не найдено в каталоге Bybit/OKX.</i>"
        );
    }
    let mut s = format!("<b>🔍 Результаты поиска:</b> <code>{q}</code>\n\n");
    for item in items.iter().take(10) {
        let sym = escape_html(&item.symbol);
        let venue = venue_badge(&item.venue);
        let px = item
            .price
            .map(|p| format!(" · <code>{}</code>", fmt_price(p)))
            .unwrap_or_default();
        let chg = item
            .change_24h_pct
            .map(|c| format!(" ({})", fmt_signed_pct(c)))
            .unwrap_or_default();
        s.push_str(&format!("• <b>{sym}</b> [<i>{venue}</i>]{px}{chg}\n"));
    }
    s.push_str("\n<i>Нажмите на кнопку ниже, чтобы открыть полный анализ.</i>");
    truncate_telegram_html(&s, TELEGRAM_MAX_MESSAGE_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_html() {
        assert_eq!(
            escape_html("EV > 5 & P < 0.68 <script>"),
            "EV &gt; 5 &amp; P &lt; 0.68 &lt;script&gt;"
        );
    }

    #[test]
    fn test_adaptive_price_formatting() {
        assert_eq!(fmt_price(48_305.38), "$48,305.38");
        assert_eq!(fmt_price(0.5808), "$0.5808");
        assert_eq!(fmt_price(0.0002838), "$0.0002838");
        assert_eq!(fmt_price(5.4321), "$5.432");
        assert_eq!(fmt_price(f64::NAN), "$0.00");
        assert_eq!(fmt_price(-1.0), "$0.00");
    }

    #[test]
    fn test_short_symbol_name() {
        assert_eq!(short_symbol_name("SUI-USDT"), "SUI");
        assert_eq!(short_symbol_name("NOT-USDT"), "NOT");
        assert_eq!(short_symbol_name("BTCUSDT"), "BTC");
        assert_eq!(short_symbol_name("ton-usdt-swap"), "TON");
    }

    #[test]
    fn test_telegram_message_length_limit() {
        let huge = (0..300)
            .map(|i| format!("• <b>ROW-{i}</b> <code>value_{i}_padding_text</code>"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(huge.chars().count() > TELEGRAM_MAX_MESSAGE_LEN);

        let truncated = truncate_telegram_html(&huge, TELEGRAM_MAX_MESSAGE_LEN);
        assert!(truncated.chars().count() <= TELEGRAM_MAX_MESSAGE_LEN);
        assert!(truncated.ends_with("<i>(обрезано)</i>"));

        let one_line = "<b>".to_string() + &"X".repeat(6000) + "</b>";
        let trunc_one = truncate_telegram_html(&one_line, TELEGRAM_MAX_MESSAGE_LEN);
        assert!(trunc_one.chars().count() <= TELEGRAM_MAX_MESSAGE_LEN);
    }
}
