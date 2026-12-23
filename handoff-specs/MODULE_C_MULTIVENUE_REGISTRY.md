# MODULE C: Мультиактивное ядро (`TONUSDT` + 100 альтов) + Мультибиржевые адаптеры + Независимый Companion UX

> **Назначение:** Снять все архитектурные ограничения 4-монетного Binance-прототипа (см. аудит), подключить `TONUSDT` и произвольные альткоины с Bybit v5 / OKX / Binance / TON DEX и сделать приложение независимым спутником для торговли в **Bybit, OKX, Binance и Telegram Wallet**.

---

## 1. Развязка доменной модели (`crates/quant-core`)

1. **Заменить закрытый `enum SymbolId` (`types.rs:4-56`) на канонический ключ инструмента:**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
   pub enum VenueId {
       BinanceSpot,
       BinancePerp,
       BybitLinear,
       BybitSpot,
       OkxSwap,
       TonDex, // STON.fi / DeDust
   }

   #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
   pub struct Symbol(String); // Канонический вид: "TON-USDT", "BTC-USDT" (валидация ^[A-Z0-9-]{3,24}$)

   #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
   pub struct InstrumentKey {
       pub venue: VenueId,
       pub symbol: Symbol,
   }

   #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
   #[serde(rename_all = "camelCase")]
   pub struct SymbolCapabilities {
       pub has_l2_book: bool,
       pub has_derivatives: bool,
       pub funding_interval_hours: u8, // 8, 4 или 1 (устраняет ошибку 2x–8x на альтах!)
       pub price_precision: u8,        // динамическое число знаков после запятой
   }
   ```
2. **Калибровка математики под альткоины (`quant-core`):**
   - `orderbook.rs`: заменить жёсткую полосу спуфинга `6 bps` на адаптивную `(spread_bps * 3.0).clamp(6.0, 40.0)`. Вынести биржевую валидацию sequence/CRC32 в адаптер биржи, чтобы `L2OrderBook` принимал унифицированные `BookSnapshot` / `BookDelta`.
   - `orderflow.rs`: заменить жёсткий порог китов `\$2,500` на адаптивный от скользящего объёма инструмента (`(notional_ewma * 4.0).max(min_whale_usd)`).
   - `regime.rs`: снять верхний клип `base_vol <= 0.003`, чтобы волатильные альты (`TON`, `PEPE`, `SOL`) не залипали в `HighVolPanic`.
   - `derivatives.rs`: рассчитывать годовой фандинг через `(24.0 / funding_interval_hours) * 365.0`.
   - `aggregator.rs` и `decision.rs`: принимать `Option<&OrderBookMetrics>` и `Option<&DerivativesMetrics>` — если деривативов нет (Spot / TON DEX), **перенормировать оставшиеся веса к 1.0**, а не занулять 24% сигнала.
3. **Разделение Fast Tier / Slow Tier в `SymbolEngine`:**
   - **Fast Tier (4 Hz):** `L2OrderBook`, `OrderFlowEngine`, `last_price`, `DecisionEngine` (использует кэшированный Slow Tier).
   - **Slow Tier (пересчёт только на закрытии минутной свечи или раз в 5 сек):** `RegimeEngine` (GARCH 16-grid MLE, FFT, Hurst, HMM), `TailRiskMetrics`, `OnlineAdaptiveModel`.
   - Убрать двойной расчёт между `maybe_update_online_model()` и `snapshot_analytics()`.

---

## 2. Шардированный реестр и адаптеры бирж (`crates/quant-server`)

1. **Убрать глобальный `Arc<RwLock<EngineHub>>`:**
   - Внедрить `EngineRegistry` на `DashMap<InstrumentKey, Arc<RwLock<SymbolRuntime>>>` (блокировка строго на 1 символ, нулевая конкуренция между монетами).
   - **Ленивая подписка с подсчётом ссылок (`refcounts`):** постоянно держатся базовые монеты (`BTC`, `ETH`, `SOL`, `TON`), любые другие монеты подписываются на бирже при добавлении в Watchlist пользователя и автоматически отписываются через 10 минут без подписчиков.
2. **Трейт адаптера биржи (`ExchangeFeedAdapter`):**
   ```rust
   #[async_trait]
   pub trait ExchangeFeedAdapter: Send + Sync {
       fn venue(&self) -> VenueId;
       async fn list_instruments(&self) -> Result<Vec<InstrumentMeta>, FeedError>;
       async fn backfill_symbol(&self, symbol: &Symbol, http: &reqwest::Client) -> Result<BackfillBundle, FeedError>;
       async fn run_stream(
           self: Arc<Self>,
           cmd_rx: mpsc::Receiver<StreamCmd>, // Subscribe(Symbol) / Unsubscribe(Symbol)
           event_tx: mpsc::Sender<NormalizedMarketEvent>,
       );
   }
   ```
3. **Приоритетный порядок адаптеров:**
   - **№1: `BybitLinearAdapter` (`wss://stream.bybit.com/v5/public/linear`)** — сразу открывает `TONUSDT` и 200+ альтов; один публичный WS пушит L2 `snapshot`/`delta`, `publicTrade` и `tickers` (с `fundingRate`, `openInterest`, `markPrice`, `indexPrice`) → **0 REST-запросов на опрос OI/фандинга и 0 риска IP-бана!**
   - **№2: `BinanceSpotAdapter` + `BinancePerpAdapter`** — перевести фандинг/mark на `!markPrice@arr@1s` WS + динамические WS-фреймы `SUBSCRIBE`/`UNSUBSCRIBE` (лимит ≤ 150 потоков на сокет) и семафор на REST-backfill (≤ 6 параллельных запросов).
   - **№3: `OkxSwapAdapter`** (`wss://ws.okx.com:8443/ws/v5/public`) и опционально **`TonDexAdapter`** (STON.fi / DeDust API каждые 3–5 сек, `has_derivatives = false`).

---

## 3. Раздельный WebSocket-протокол (экономия трафика в 20×)

Заменить текущую рассылку всех 256 свечей по всем монетам 4 раза в секунду на stateful-подписки по клиенту:
- Клиент шлёт JSON-команду в `/ws`:
  ```json
  {
    "op": "subscribe",
    "active": { "venue": "BybitLinear", "symbol": "TON-USDT" },
    "watchlist": [
      { "venue": "BybitLinear", "symbol": "BTC-USDT" },
      { "venue": "BybitLinear", "symbol": "TON-USDT" }
    ],
    "executionProfile": "TelegramWalletSpot"
  }
  ```
- **Поток 1 — Лента Watchlist (`1 Hz`, ~160 байт/монету):** `key`, `price`, `change24hPct`, `directionalPressure`, `stressIndex`, `regimeLabel`, `decisionAction`, `evNetBps`.
- **Поток 2 — Полный снимок активной монеты (1 раз при переключении, ~35 КБ):** 256 свечей + полные буферы.
- **Поток 3 — Дельта активной монеты (`4 Hz`, ~3–5 КБ):** `orderbook`, `orderflow`, `derivatives`, `decision`, `alerts`, `attributions` + только **последние 1–2 свечи**.
- **Поток 4 — Корреляции StatArb (`0.2 Hz`, раз в 5 сек):** считается только для закреплённой корзины (максимум 6–8 монет), а не $N \times N$.
- **Zero-copy рассылка:** хранить предсериализованные `Arc<axum::extract::ws::Utf8Bytes>` вместо `.clone()` на каждого клиента.

---

## 4. Независимый Companion UX (Bybit / OKX / Telegram Wallet)

1. **Профили площадки исполнения** (передаются в `DecisionConfig` и `SizerConfig`):
   - `BybitPerp`: `taker_fee_bps = 5.5`, `long_only = false`
   - `OkxSwap`: `taker_fee_bps = 5.0`, `long_only = false`
   - `BinanceSpot`: `taker_fee_bps = 10.0`, `long_only = true`
   - `TelegramWalletSpot`: `taker_fee_bps = 80.0` (реалистичный спред/комиссия обмена в кошельке), **`long_only = true`** — автоматически блокирует `Short` и честно отсеивает входы, которые не перебивают комиссию кошелька.
2. **Карточка «Вердикт и План сделки» (`DecisionCard.tsx`):**
   - Показывает `LONG` / `SHORT` / `ВНЕ РЫНКА`, `EV_net`, разбивку издержек, `P(win)`, `R:R`, причины Veto, а также кнопки **«Копировать Вход / Стоп / Цель»** в 1 тап для переноса в Bybit или Telegram Wallet.
3. **Масштабируемый Watchlist и точное форматирование цен:**
   - Быстрая строка из 4 закреплённых слотов + кнопка `+ Поиск монеты` (`GET /api/v1/instruments?q=TON&venue=BybitLinear`).
   - Адаптивный форматтер `fmtPrice(price, precision)` в `web/src/utils/format.ts` для дешёвых токенов (`\$0.00001234` вместо `\$0.000`).
   - Исправить `saveCachedSnapshotThrottled` (`web/src/utils/pwa.ts`) — кэшировать в `localStorage` только активный актив + лёгкий Watchlist (< 200 КБ), чтобы исключить `QuotaExceededError`.

---

## Критерии приёмки MODULE C

1. Запрос `GET /api/v1/instruments?q=TON` возвращает `TON-USDT` с `BybitLinear`, переключение на него в UI за < 1.5 сек загружает свечи, стакан, фандинг, OI и `TradeDecision`.
2. Нагрузочный тест на 50 одновременно активных монетах: потребление трафика одного WS-клиента `< 40 КБ/с`, CPU сервера `< 25%`, 0 ошибок `429`/`418` от бирж.
3. Выбор профиля `TelegramWalletSpot` гарантированно не выдаёт `Short` и пересчитывает `EV_net` с учётом высокой комиссии площадки.
