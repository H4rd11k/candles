# 01. Аудит текущей кодовой базы QuantPulse Institutional

**Дата аудита:** 2026-12-20  
**Цель:** Выявить реальное состояние всех модулей (`quant-core`, `quant-server`, `web/`), отличить рабочую логику от симуляций/заглушек и зафиксировать все дефекты надёжности, производительности, безопасности и touch-UX перед оптимизацией под **Xiaomi HyperOS 4 (Android 17)**.

---

## 1. Карта построенного (Reality Check)

| Слой / Модуль | Файлы | Статус | Что реально работает vs где критические изъяны |
|---|---|---|---|
| **L2 Стакан** | `crates/quant-core/src/orderbook.rs` | Реальный (с багами) | Квантованный `BTreeMap<i64, f64>`, Stoikov Microprice, OBI L5/L20/L50, sequence sync. **Баги:** `bid_slope`/`ask_slope` жёстко зажаты к `>= 1000 bps` (`:259, :267`), односторонняя очистка crossed book (`:150-154`), разные окна для `churn_events` и `executed_volume_window`, неограниченный рост `BTreeMap`. |
| **Поток ордеров** | `crates/quant-core/src/orderflow.rs` | Реальный (с багами) | CVD, VPIN (volume-clock), рекурсивный Hawkes, 5s micro-bar Kyle's λ, Roll spread, Whale Tape. **Баги:** цикл `while remaining > 1e-12` (`:144-164`) — `O(qty / target)` CPU-DoS внутри write-lock; `recent_trades` на 600 сделок обрезает `cvd_1m`/`cvd_5m` до 5–15 сек; Hawkes не затухает в тишине (`:326`); `vpin_history` пишется на каждый трейд вместо закрытого бакета (`:177`). |
| **Деривативы** | `crates/quant-core/src/derivatives.rs` | Гибрид (частично фейк) | Реальный signed basis, annualized funding, OI Δ, positioning quadrant. **Баги:** `liq_clusters` — **синтетическая эвристика** от 10x–100x (`:130-147`, нет реального фида ликвидаций); `annualized_basis_pct` копирует `annualized_funding_pct` (`:154`); `reset()` забывает обнулить `self.latest` (`:37-41`). |
| **Режимы & Волатильность** | `crates/quant-core/src/regime.rs` | Реальный (с багами) | Yang-Zhang, Garman-Klass, grid-search GARCH(1,1) MLE + 20-bar конус, R/S Hurst, Variance Ratio, 3-state HMM, 128-pt Radix-2 FFT, Bandt-Pompe Permutation Entropy, VWAP. **Баги:** HMM шагает по пустой 1-тиковой свече при открытии новой минуты (`:51, :162-170`); однопроходная дисперсия VWAP (`:609`) теряет точность на BTC; `push_candle` валидирует только `close`, пропуская `NaN`/`Inf` в `high`/`low`/`garch_cone`/`fft_bins`. |
| **StatArb & Хвостовой риск** | `crates/quant-core/src/statarb_risk.rs` | Реальный (с изъянами) | Cornish-Fisher VaR 95/99, empirical CVaR 99, Engle-Granger OLS + ADF(0) + OU Half-Life, 4×4 корреляция. **Баги:** выравнивание пар по индексу массива вместо `open_time` (`:169-210`), `w[1] > 0.0` не проверяется в корреляции (`:187`), порог ADF `-2.86` вместо `-3.34` для EG (`:149`), `z_history` без `sanitize_finite`. |
| **Агрегатор & Симулятор** | `aggregator.rs`, `simulator.rs` | Рабочий (баги знака) | 4 стресс-пресета + warmup (устаревшие цены $47,250). **Баги:** `regime_bias` в `DirectionalTrend` всегда положителен даже в падении (`aggregator.rs:30`); `SimAbsorptionSpoof` выбрасывает обновлённый стакан (`simulator.rs:191-237`). |
| **Ingest & WebSocket сервер** | `crates/quant-server/src/ingest.rs`, `main.rs` | Хрупкий (P0 для HyperOS) | Binance Spot REST+WS + Futures REST + `/ws` для клиентов. **Критические баги:** вечный цикл `GapDetected` на L2 resync (`:442-480`); Binance WS не шлёт Pong и не имеет read-timeout (`:390-393`); клиентский `/ws` шлёт **160 КБ × 4 Гц = 640 КБ/с**, виснет без send-timeout/Ping-Pong при заморозке PWA в HyperOS 4 и течёт задачами; глобальный `RwLock` держится во время тяжёлой математики и JSON-сериализации; `updated_at_ms` всегда подделывает свежесть (`:90`). |
| **Auth / Passkeys & Security** | `auth.rs`, `security.rs` | Частично декоративный | `webauthn-rs`, CSP + Trusted Types, rate limiter, Fetch Metadata. **Критические баги:** `logout` шлёт `Clear-Site-Data: "cookies", "storage", "cache"` (`auth.rs:317`) и **безвозвратно стирает зашифрованный сейф в `localStorage`**; `register_options/verify` открыты для захвата в LAN; `login_options` падает 500 при 0 ключах; синхронный `std::fs` под async `RwLock::write`; `POST /api/v1/mode` не защищён авторизацией; статика делит rate-limit с API; `is_allowed_ws_origin` ломается на портах `:443`/`:80`. |
| **Widget API** | `crates/quant-server/src/widget_api.rs` | Рабочий (Android + iOS) | Отдаёт JSON, Android KWGT формулы и iOS Scriptable. **Баги:** клонирует весь 160 КБ snapshot на каждый запрос (`:85`), смешивает симулированные цены с live, неверно проверяет `172.*` (`:132`). |
| **Frontend React 19 + PWA** | `web/src/*`, `public/sw.js`, `manifest.webmanifest` | Красивый прототип с P0-багами под Xiaomi | 5 вкладок, 5 Canvas 2D графиков, AES-256-GCM сейф, View Transitions, `<dialog>` sheet. **Критические баги:** `sw.js` падает `respondWith(undefined)` в офлайне; `new Notification()` бросает `TypeError` в Android Chrome; `manifest.webmanifest` склеивает `"any maskable"`; 6–12 слоёв `backdrop-filter: blur(28–32px)` поверх бесконечной анимации `.ambient-mesh` плавят GPU на HyperOS 4; `AnimatedNumber` мигает на каждом тике; touch-скроббинг сломан; кнопки 24–32px; `beforeinstallprompt` теряется; `safe-area-inset-right` проигнорирован. |

---

## 2. Реестр критических проблем (P0 / P1 / P2)

### P0 — Блокеры стабильности, потери данных и работы на Xiaomi HyperOS 4

| ID | Область | Файл:строка | Суть проблемы и реальный эффект на Xiaomi |
|---|---|---|---|
| **B-P0-1** | Backend WS | `ingest.rs:147-183, 300-315` | Нет server-side Ping/Pong и `send` timeout + `broadcast::channel(64)` с полными 160 КБ кадрами 4 Гц. При заморозке вкладки HyperOS 4 задача висит минутами, а при пробуждении браузер получает `Lagged`-шторм или мёртвый half-open сокет. |
| **B-P0-2** | Backend Ingest | `ingest.rs:386-489` | Binance WS не отвечает на `Ping`, не имеет `timeout` на чтение (зависает навсегда при разрыве NAT/Wi-Fi), а L2 resync клонирует старый `diff_buffers` ДО REST-запроса → бесконечный цикл `GapDetected` каждые 3 сек. |
| **B-P0-3** | Core Math | `orderflow.rs:143-164` | Цикл `while remaining > 1e-12` выполняет `O(qty / target)` итераций под глобальным `hub.write()` — крупный сквиз-трейд способен заблокировать весь сервер на секунды. |
| **B-P0-4** | Data Loss | `auth.rs:315-318` + `SecurityVaultSheet.tsx:246-250` | `Clear-Site-Data: "cookies", "storage", "cache"` при выходе из Passkey-сессии **удаляет `localStorage` и навсегда уничтожает зашифрованный AES-256-GCM сейф** пользователя и кэш PWA. |
| **F-P0-1** | PWA Offline | `web/public/sw.js:2-7, 33-62` | `APP_SHELL` не кэширует `/` и offline-страницу; `caches.match()` возвращает `undefined` → `event.respondWith(undefined)` бросает `TypeError` (`ERR_FAILED`) при запуске в офлайне или через shortcut с query-параметрами. |
| **F-P0-2** | Android Crash | `web/src/App.tsx:114-116` | Прямой вызов `new Notification(...)` в Android Chrome PWA бросает `TypeError: Illegal constructor`, ломая обработку алертов внутри `ws.onmessage`. Нужен `ServiceWorkerRegistration.showNotification()`. |
| **F-P0-3** | HyperOS GPU | `ios-design.css:136-179, 343, 634, 883, 933-950, 1069-1085` + `WidgetsStudioTab.tsx:317` | 6–12 слоёв `backdrop-filter: blur(28–32px)` поверх непрерывно движущегося `.ambient-mesh`, анимация `backdrop-filter` на `dialog::backdrop` и non-composited `box-shadow` в `.pulse-dot` вызывают GPU-перегрев, просадки с 120 Гц и OOM/вылеты вкладки на HyperOS 4. |
| **F-P0-4** | 120Hz Perf / Lifecycle | `App.tsx:131-180`, `AnimatedNumber.tsx:64,95`, `canvases.tsx:28-82`, `StandaloneWidgetView.tsx:31` | `AnimatedNumber` рендерит `{format(value)}` в JSX и дёргает `offsetWidth`, вызывая 1-кадровый скачок и forced reflow 120 раз/с; canvas читает `clientWidth` и `matchMedia` каждый кадр rAF; WS и 2с-поллер продолжают работать в фоне (`document.hidden`), провоцируя Task Killer в HyperOS 4; отсутствует watchdog для «зомби»-сокета. |
| **F-P0-5** | Touch Canvas | `canvases.tsx:430-465, 634, 696, 802, 878` | `PriceConeCanvas` не имеет `onPointerUp` (перекрестие зависает навсегда после касания), конфликтует со скроллом, отстаёт на 95мс из-за React state+tween; остальные 4 графика вообще не интерактивны на тачскрине. |
| **F-P0-6** | PWA Manifest | `web/public/manifest.webmanifest:10-45` | Смешанный `"purpose": "any maskable"` обрезает иконку на адаптивных иконках HyperOS; отсутствуют `id`, `scope`, `display_override`, `launch_handler`, `screenshots` и раздельные `maskable`-иконки с безопасной зоной. |
| **F-P0-7** | Passkeys Android | `web/src/crypto/passkeys.ts:7-136` + `SecurityVaultSheet.tsx:484,497` | Проверка только `passkeyPlatformAuthenticator` (без `userVerifyingPlatformAuthenticator`) наглухо блокирует кнопку на части Android/Xiaomi сборок; нет `try/catch` вокруг `fetch`/`.json()`/`signalUnknownCredential` (падает на 429 plain-text); `localhost` fallback сломан. |

### P1 — Высокоприоритетные баги точности, тач-эргономики и вёрстки

| ID | Область | Файл:строка | Суть проблемы |
|---|---|---|---|
| **B-P1-1** | Backend Math | `orderbook.rs:150-154,259,267,273-283` | `bid_slope`/`ask_slope` зажаты к 1000 bps; crossed book стирает весь бид; окна churn/volume не совпадают по времени; `BTreeMap` не обрезается. |
| **B-P1-2** | Backend Math | `regime.rs:38,51,58-76,609`; `statarb_risk.rs:126,149,169-210`; `derivatives.rs:37-41,154`; `ingest.rs:334-370` | HMM шагает по 1-тиковой свече; `NaN` проникает через `high`/конус/`z_history`; Welford VWAP; частичный отказ Futures шлёт `oi = 0.0` (-100% фейковый крах); `reset()` оставляет `$47,250`; рассинхрон свечей по индексу вместо `open_time`. |
| **B-P1-3** | Backend Security | `auth.rs:181-265`; `security.rs:66-205` | `login_options` отдаёт 500 при 0 ключах; нет `Origin`-фоллбэка на POST без `Sec-Fetch-Site` (Mi Browser); статика тратит rate-limit API; `is_allowed_ws_origin` ломается на `:443`/`:80`; синхронный `std::fs` под write-lock. |
| **F-P1-1** | Safe Area & Edge Gestures | `ios-design.css:125-128, 339, 628, 644, 775` | `padding-inline` игнорирует `safe-area-inset-right` (камера в ландшафте); нижний док в 8px от краёв конфликтует с жестом «Назад» HyperOS 4 (24–32px зона); нет буфера под gesture pill. |
| **F-P1-2** | Touch Targets & Gestures | `ios-design.css:98-111, 581-623, 669-726` | Кнопки 24–32px вместо 44–48dp; нет `overscroll-behavior-y: contain` (pull-to-refresh убивает сессию и сейф!); нет `touch-action: manipulation` и `user-select: none` на хроме. |
| **F-P1-3** | Bottom Sheet Physics | `SecurityVaultSheet.tsx:137-178, 254, 349` + `ios-design.css:919, 988` | Телепорт вверх при свайпе вниз; `touch-action: none` только на 14px полоске; сломанная формула скорости; spring overshoot отрывает дно шторки от низа экрана; `autoFocus` принудительно открывает клавиатуру Android. |
| **F-P1-4** | Mobile Layout 360–412px | `TopDynamicBar.tsx`, `OverviewTab.tsx`, `CrossRiskTab.tsx`, `WidgetsStudioTab.tsx`, `ios-design.css:552-623` | `TopDynamicBar` обрезает `SOL`/`BNB` и съедает ~100px; `.metric-row-3` не складывается на 360px; `TopDynamicBar` пропадает при `!market`; `beforeinstallprompt` перехватывается только внутри `WidgetsStudioTab` и теряется в 99% запусков. |
| **F-P1-5** | Vault & Lifecycle | `vault.ts`, `App.tsx:193-214`, `SecurityVaultSheet.tsx:180-222` | `localStorage` без `try/catch`; нет busy-блокировки на 600k PBKDF2; 5-мин автолок не учитывает Android Doze (нужен wall-clock `Date.now()`); `URL.revokeObjectURL` сразу после `a.click()` рвёт скачивание бэкапа в Android DownloadManager. |
| **F-P1-6** | Animations / Keys | `MicrostructureTab.tsx:177`, `App.tsx:216-226`, `ios-design.css:189-196,436` | Ключ с индексом `i` перезапускает анимацию всех 12 whale-карточек; `View Transitions` снимают пустые canvas и не сбрасывают scroll; `.segmented-indicator` анимирует `width` (layout) вместо GPU `scaleX`. |

### P2 — Полировка, DX, доступность и эксплуатация
- Жёстко зашитые относительные пути (`web/dist`, `data/passkeys.json`) и порт `0.0.0.0:8787`, нет `/healthz` и graceful shutdown (`main.rs`).
- `open_24h` никогда не обновляется после старта сервера (`ingest.rs:195-209`).
- `ErrorBoundary` отсутствует в `App.tsx` (любая ошибка рендера даёт белый экран).
- Нет сохранения `activeTab`/`activeSymbol`/`theme` и последнего снапшота для мгновенного восстановления после убийства вкладки HyperOS.
- Неиспользуемые поля API на UI (`bestBid`/`bestAsk`/`spreadBps`, `cvd1m`/`cvd5m`, `skewness`/`excessKurtosis`, `garchAlpha`/`garchBeta`, `weight` факторов XAI).
- Мёртвая зависимость `invokers-polyfill`, статический `<meta name="theme-color">`, `interactive-widget=resizes-content` отсутствует в `index.html`.
