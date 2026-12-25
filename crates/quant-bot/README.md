# quant-bot — Автономный Telegram-бот QuantPulse

Монолитный standalone Rust-бинарник для управления и мониторинга QuantPulse через Telegram Bot API (прямой long-polling на `reqwest`, без тяжёлых фреймворков), работающий поверх REST API `quant-server`.

---

## 1. Подготовка в Telegram

1. **Создайте бота через `@BotFather`:**
   - Отправьте `/newbot`, задайте имя и username.
   - Сохраните выданный токен (`TELEGRAM_BOT_TOKEN`).
2. **Узнайте свой числовой `chat_id`:**
   - Откройте `@userinfobot` (или отправьте сообщение своему боту и посмотрите `chat.id` через `getUpdates`).
   - Пропишите его в `TELEGRAM_ALLOWED_CHAT_IDS`. Без явного allowlist бот **откажется запускаться** (безопасность по умолчанию).

> **Важно (защита от дублей):** НЕ задавайте `TELEGRAM_BOT_TOKEN` одновременно на `quant-server` и на `quant-bot`! Если оба процесса будут вызывать Telegram API / рассылать сигналы одним токеном, появятся дублирующиеся сообщения и конфликт `getUpdates` (`409 Conflict`).

---

## 2. Переменные окружения

| Переменная | Обязательна | По умолчанию | Описание |
| :--- | :---: | :--- | :--- |
| `TELEGRAM_BOT_TOKEN` | **Да** | — | Токен бота от `@BotFather` |
| `TELEGRAM_ALLOWED_CHAT_IDS` | **Да** | — | Разрешённые числовые `chat_id` через запятую (`123456789,987654321`) |
| `QUANTPULSE_URL` | Нет | `http://127.0.0.1:8787` | Базовый URL `quant-server` (хвостовой `/` обрезается автоматически) |
| `QUANTPULSE_ALERT_POLL_SECS` | Нет | `5` | Интервал опроса `/api/v1/alerts/signals` (кламп `2..=60` сек) |
| `QUANTPULSE_SIGNAL_PUSH` | Нет | `true` | Включить авто-рассылку новых сигналов по умолчанию (`true`/`false`) |
| `QUANTPULSE_COOKIE` | Нет | — | Опциональный заголовок `Cookie`, если на сервере включена Passkey/cookie-аутентификация |

---

## 3. Пример запуска

```bash
export TELEGRAM_BOT_TOKEN="1234567890:AAH_your_token_here"
export TELEGRAM_ALLOWED_CHAT_IDS="123456789"
export QUANTPULSE_URL="http://127.0.0.1:8787"
export QUANTPULSE_ALERT_POLL_SECS="5"
export QUANTPULSE_SIGNAL_PUSH="true"

# Запуск из корня workspace
cargo run --release -p quant-bot
```

Для отладочного логирования:
```bash
RUST_LOG=quant_bot=debug cargo run -p quant-bot
```

---

## 4. Команды и inline-навигация

- `/start`, `/help` — главная панель с кнопками (`Обзор рынка`, `Paper-портфель`, `Сигналы`, `Профиль`)
- `/status` — здоровье `quant-server`, статус Bybit/OKX и пуш-алертов
- `/market` — сводка базовых пар Binance (`BTC/ETH/SOL/BNB`) + закреплённые пары Bybit/OKX
- `/coin <TICKER> [bybit|okx]` — детальная карточка актива (режим, VPIN, Hurst, Funding, OI, решение, SL/TP, EV_net, BE bps, QP Size, Veto)
- `/search <QUERY>` — поиск инструмента по каталогу Bybit + OKX с кнопками перехода
- `/signals` — последние 5 валидных сигналов
- `/paper` — эквити, PnL, WR, PF, просадка, открытые позиции с кнопками закрытия `[✖ Закрыть #id]` и последние 3 закрытые
- `/open <TICKER> [bybit|okx] [notional]` — открыть Paper-сделку (с отображением `vetoReasons` при отказе)
- `/close <ID>` — закрыть Paper-позицию по ID
- `/profile` — переключение `ExecutionProfile` (`BybitPerp`, `BybitPerpMaker`, `OkxSwap`, `OkxSwapMaker`, `BinanceSpot`, `TelegramWalletSpot`)
- `/alerts on|off` — локальное включение/отключение авто-пуша сигналов для текущего чата
