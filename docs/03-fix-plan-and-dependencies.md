# 03. План доработок, исправлений и граф зависимостей

**Дата:** 2026-12-20  
**Приоритет:** Безотказная работа на **Xiaomi HyperOS 4 (Android 17)** (0 вылетов, 0 зависаний WS, 120 Гц без троттлинга, идеальный тачскрин) + современный UI с плавной физичной анимацией.

---

## 1. Сквозной граф зависимостей (Backend ↔ PWA ↔ UI)

```mermaid
flowchart TD
    F1["F1: Конфиг сервера, пути, /healthz, graceful shutdown"] --> F5["F5: Auth / Passkeys фиксы + защита Clear-Site-Data"]
    F1 --> F6["F6: Security middleware (CSRF Origin, WS порт, rate-limit)"]
    F1 --> F8["F8: Widget API v2 (live-only, feedStatus, zero-clone, summary)"]

    F2["F2: quant-core фиксы (O(1) VPIN, NaN/Inf, HMM, VWAP Welford, OrderBook slope/prune, StatArb align)"] --> F3["F3: Binance WS Pong/timeout + L2 resync state machine + Futures OI guard"]
    F3 --> F4["F4: watch::channel + server WS Ping/Pong + send timeout + реальный feedStatus"]
    F4 --> F8

    F4 --> W1["W1: PWA & Runtime (sw.js offline, manifest maskable, SW showNotification, WS watchdog + pause in hidden, Vault Doze lock)"]
    F5 --> W1
    F6 --> W1

    W1 --> W2["W2: 120Hz GPU & Perf (4-tier Soft Light Glass без blur-ада, стат. фон, фикс AnimatedNumber + SlotNumber, zero-reflow Canvas)"]
    W2 --> W3["W3: Touch UX & Shell (44-48px цели, safe-area right/bottom, overscroll-behavior, 1-row TopBar + Asset Rail, useCanvasScrub на 5 графиках, WAAPI шторка)"]
    W3 --> W4["W4: Domain Tabs Polish & Persistence (ErrorBoundary, сохранение state/snapshot, XAI/Microstructure/Regime/StatArb/Widgets/StandaloneWidget, верификация)"]
```

### Что от чего критически зависит
1. **Фикс `Clear-Site-Data` (`F5`) блокирует безопасный выход из Passkey в UI (`W1`)**: без него кнопка «Выйти» стирает зашифрованный сейф пользователя.
2. **`watch::channel` + серверный Ping/Pong (`F4`) + клиентский watchdog (`W1`)** работают в паре: без серверного таймаута отправки виснут Tokio-задачи при заморозке HyperOS 4, без клиентского watchdog браузер не понимает, что сокет стал half-open после пробуждения.
3. **`F2` (математика `quant-core`) блокирует достоверность UI (`W4`)**: пока `orderflow.rs` может повесить write-lock на `O(qty/target)`, `regime.rs` шагает HMM на пустой свече, а `orderbook.rs` зажимает `slope` в 1000 bps, UI показывает искажённые или замершие метрики.
4. **Оптимизация GPU-бюджета (`W2`) должна идти ДО усложнения анимаций (`W3`/`W4`)**: иначе `SlotNumber`, пружинные капсулы и скраббинг на 5 графиках упрутся в 35–50 fps из-за 10 слоёв `backdrop-filter: blur(28px)` поверх движущегося `.ambient-mesh`.
5. **Единый `useCanvasScrub` (`W3`) зависит от кэширования геометрии/палитры (`W2`)**: без исключения `clientWidth`/`matchMedia` из rAF-цикла 120-герцовый скраб пальцем вызывает forced synchronous layout.

---

## 2. Детальный бэклог работ (Что исправить / Что сделать)

### Блок A: Rust Core & Server (`crates/quant-core`, `crates/quant-server`)

| Задача | Статус | Файлы | Конкретные изменения |
|---|---|---|---|
| **F1** Runtime & Config | Выполнено | `crates/quant-server/src/main.rs`, `auth.rs`, `widget_api.rs` | Поддержка `BIND_ADDR`/`PORT`, `WEB_DIST_DIR`, `DATA_DIR`; кэширование `index.html` (или `ServeFile`) на `/widget`; эндпоинт `GET /healthz`; `SIGTERM`/`SIGINT` graceful shutdown. |
| **F2** `quant-core` Hardening | Выполнено | `orderflow.rs`, `orderbook.rs`, `regime.rs`, `derivatives.rs`, `statarb_risk.rs`, `aggregator.rs`, `simulator.rs` | `O(1)` VPIN bucket fill (≤50 итераций); wall-clock затухание Hawkes; push `vpin_history` только при закрытии бакета; починить `bid_slope`/`ask_slope` (`* 10_000` до `.max(0.1)`); безопасный crossed-book prune; 30с временное окно churn/exec и лимит 200 уровней `BTreeMap`; полная валидация OHLCV и санитизация `garch_cone`/`fft_bins`/`z_history`/`price`; Welford-дисперсия VWAP; шаг HMM только по закрытой свече + защита от out-of-order тиков; `DerivativesEngine::reset()` сбрасывает `latest` + фикс `annualized_basis_pct`; выравнивание `compute_cross_asset` по `open_time` + проверка `w[1] > 0.0`; фикс знака `regime_bias` и `SimAbsorptionSpoof`. |
| **F3** Live Binance Ingest | Выполнено | `crates/quant-server/src/ingest.rs` | Единый `reqwest::Client`; корректный буфер L2 resync (без бесконечного `GapDetected`); явный `Pong` + `tokio::time::timeout(15s)` на чтение Binance WS + jittered backoff; сохранение валидного OI при частичном сбое Futures REST + `MissedTickBehavior::Skip`; периодическое обновление `open_24h`; честный флаг `live_feed_healthy` / `last_live_tick_ms`. |
| **F4** Mobile-Safe WS & Lock-Free Snapshots | Выполнено | `crates/quant-server/src/ingest.rs`, `main.rs` | Переход с `broadcast::channel(64)` на `tokio::sync::watch::channel<Arc<String>>` + `watch::channel<Arc<MarketStatePayload>>` (ноль `RecvError::Lagged`, ноль клонирований); серверный WS Ping каждые 15с + Pong deadline + `timeout(5s)` на `socket.send` + `Semaphore(64)` лимит клиентов; пропуск лишней сериализации, если нет подписчиков, и вынесение сериализации за пределы `hub.write()`. |
| **F5** Auth & Passkeys Fixes | Выполнено | `crates/quant-server/src/auth.rs` | Убрать `"storage"` и `"cache"` из `Clear-Site-Data` (оставить только `"cookies"` + явный `Set-Cookie: ...; Max-Age=0`), чтобы выход не стирал сейф; `login_options` отдаёт `400` вместо `500` при 0 ключах; асинхронный `spawn_blocking` для `persist_credentials` вне write-lock; поддержка `RP_ORIGINS` (через запятую) для HTTPS/Tailscale доменов. |
| **F6** Security Middleware | Выполнено | `crates/quant-server/src/security.rs`, `ingest.rs` | Кэширование `TRUST_PROXY` при старте; защита статики от API rate-limit + `Retry-After` на 429; нормализация портов `:80`/`:443` и схемы в `is_allowed_ws_origin` (удалить дубль в `ingest.rs`); fallback-проверка `Origin` на `POST` при отсутствии `Sec-Fetch-Site` (Mi Browser); `CORP: cross-origin` на `/api/v1/widget/*`. |
| **F8** Widget API v2 | Выполнено | `crates/quant-server/src/widget_api.rs` | Чтение из `watch::Receiver` без клонирования 160 КБ; `GET /api/v1/widget/summary`; добавление `mode`, `feedStatus`, `liveAgeMs` и чтение live-движков по умолчанию; корректная проверка RFC1918 (`172.16..=31`) + `X-Forwarded-Proto`; `Cache-Control: max-age=2`. |

### Блок B: PWA, HyperOS 4 Runtime & Безопасность (`web/public`, `web/src/crypto`, `web/src/App.tsx`)

| Задача | Статус | Файлы | Конкретные изменения |
|---|---|---|---|
| **W1-1** Service Worker v4 | Выполнено | `web/public/sw.js` | Precaching `/` + встроенный offline HTML fallback; гарантированный возврат `Response` (никогда `undefined`!), `ignoreSearch: true` для PWA shortcuts, `event.waitUntil` + `.catch()` вокруг `cache.put`, очистка старых кэшей. |
| **W1-2** Android Manifest & Maskable Icons | Выполнено | `scripts/gen_icons.py`, `web/public/manifest.webmanifest`, `web/public/icons/*` | Генерация отдельных `icon-maskable-192.png` и `icon-maskable-512.png` (графика в центральной безопасной зоне 66%); разделение `"purpose": "any"` и `"purpose": "maskable"`; добавление `id`, `scope`, `display_override`, `launch_handler`, `categories`, иконок в `shortcuts` и обновление описания без «iOS-виджеты». |
| **W1-3** `index.html` & Dynamic Theme | Выполнено | `web/index.html`, `web/src/App.tsx` | `interactive-widget=resizes-content`, `mobile-web-app-capable`, парные `theme-color` + динамическая синхронизация при смене темы в `App.tsx`. |
| **W1-4** Resilient WS + Background Pause + Persistence | Выполнено | `web/src/App.tsx`, `StandaloneWidgetView.tsx` | Приостановка WS-обработки и реконнект-таймеров при `document.hidden`; staleness watchdog (6с) для сброса zombie-сокетов после HyperOS freeze; обработка `pageshow`/`online`/`resume`; пауза поллинга `StandaloneWidgetView` в фоне; сохранение `activeTab`, `activeSymbol`, `theme` и последнего снапшота в `localStorage`; глобальный перехват `beforeinstallprompt` + `appinstalled`; `ErrorBoundary` вокруг терминала. |
| **W1-5** Android Notifications, Passkeys & Vault | Выполнено | `web/src/App.tsx`, `crypto/passkeys.ts`, `crypto/vault.ts`, `main.tsx` | Уведомления через `ServiceWorkerRegistration.showNotification()` с `try/catch` фоллбэком; проверка `userVerifyingPlatformAuthenticator` + `isSecureContext` + `try/catch` на все вызовы `passkeys.ts`; `try/catch` для `localStorage` в `vault.ts`; wall-clock 5-мин автолок (устойчивый к Doze); отложенный `URL.revokeObjectURL(10s)`; удаление мёртвого `invokers-polyfill` и условная загрузка `webauthn-polyfills`; защита Trusted Types от повторного создания политики. |

### Блок C: UI, HyperOS 4 Soft Light Glass, Touch UX & Анимации (`web/src/styles`, `web/src/components`, `web/src/utils`)

| Задача | Статус | Файлы | Конкретные изменения |
|---|---|---|---|
| **W2-1** 4-уровневая GPU-безопасная оптическая система | Выполнено | `web/src/styles/ios-design.css` | Убрать `backdrop-filter` с `.glass-card` (перевести на сатиновые OLED-поверхности с мягким specular rim), оставить `blur(18–20px)` только на floating chrome; убрать бесконечную анимацию `.ambient-mesh` (режимный оттенок через `900ms` transition); заменить `box-shadow`-пульсацию `.pulse-dot` на GPU-кольцо `::after`; выровнять 7-шаговую типографику и контрастные токены Light/Dark. |
| **W2-2** Motion Engine & Zero-Flicker Numbers | Выполнено | `web/src/utils/motion.ts`, `web/src/components/AnimatedNumber.tsx`, `web/src/utils/format.ts` | Добавить `startSharedSpring` (пружинная физика в едином rAF), `triggerHaptic`, `dismissSheetWithMomentum` (WAAPI), `data-vt` + сброс скролла в View Transitions; починить 1-кадровый скачок `AnimatedNumber` (через `initialTextRef` без `offsetWidth`); создать `SlotNumber` (плавная вертикальная прокрутка изменяющихся цифр цены); кэшировать `Intl.NumberFormat` + защита от `NaN`. |
| **W3-1** HyperOS 4 Touch Ergonomics & Safe-Area | Выполнено | `ios-design.css`, `TopDynamicBar.tsx`, `App.tsx`, `SecurityVaultSheet.tsx` | `padding-inline-start/end` с `safe-area-inset-left/right`; `overscroll-behavior-y: contain`, `touch-action: manipulation`, `user-select: none`; мин. 44–48px на тач-кнопках и доке; 1-строчный 46px `TopDynamicBar` на мобильном с морфингом в живой тикер при скролле + `[popover]` меню режима потока вместо нативного `<select>` + полноширинный 4-колонный `AssetSwitcherRail` (`BTC|ETH|SOL|BNB`) без обрезки; перенос тостов наверх (Dynamic Island Toast); физичная шторка `SecurityVaultSheet` с WAAPI-доводкой, без `autoFocus` на таче, кастомные 28px ползунки и `.qp-shake` при неверном пароле. |
| **W3-2** 5 интерактивных тач-графиков (0мс лаг) | Выполнено | `web/src/components/canvases.tsx` | Кэширование `clientWidth`, DPR (до 3× для Xiaomi AMOLED) и CSS-палитры без layout-reads в rAF + очистка GPU-буфера на unmount; общий `useCanvasScrub` (разделение скролла и скраба, `setPointerCapture`, `onPointerUp`, виброотклик, мгновенная отрисовка перекрестия); адаптивное окно свечей (38 на мобильном / 64 на десктопе) + ось времени; тач-инспекция на всех 5 графиках (`PriceCone`, `OrderBook`, `FftSpectrum`, `SpreadZ`, `CvdSpark`). |
| **W4** Апгрейд всех 5 вкладок + Standalone Widget | Выполнено | `OverviewTab`, `MicrostructureTab`, `QuantRegimeTab`, `CrossRiskTab`, `WidgetsStudioTab`, `StandaloneWidgetView` | **Overview:** `SlotNumber` Hero + 24h бейдж + шкалы Давления/Стресса + приоритетная полоса алертов сразу под Hero + кликабельные мини-виджеты + вес факторов XAI. **Microstructure:** строка `Bid / Spread bps / Ask`, OBI с мини-барами, шкала VPIN с порогом сейфа, `CVD 1m/5m`, цветовые акценты аномалий, стабильный ключ Whale Tape + фильтр Все/Покупки/Продажи + шкала баланса. **Regime:** общий 3-сегментный HMM-бар + семантические бейджи Hurst/VR/Entropy + `GARCH α+β` / `Garman-Klass` + визуальная 2×2 матрица квадранта деривативов. **StatArb:** бейдж Коинтеграции и сигнала `|Z|≥2σ`, Skewness/Kurtosis, интерактивная подсветка строки/столбца матрицы корреляций. **Widgets:** тактильные чип-селекторы, светлый/тёмный превью рабочего стола с честным 2×2 / 4×2 / 4×4 масштабом, крупные кнопки без случайного удаления, сворачиваемый `<details>` для adb/LAN, fallback копирования. **StandaloneWidget:** полная поддержка `kind` и `size` + `SlotNumber` + статус связи + ссылка в терминал. |

---

## 3. Критерии готовности (Verification Gate)
1. **Rust:** `cargo test --workspace` — все существующие и новые регрессионные тесты (O(1) VPIN, `orderbook` slope, `regime` HMM/VWAP/NaN, `auth` Clear-Site-Data & 400 empty login, `widget_api` summary & live isolation, `/healthz`) зелёные, `cargo build --release` без ошибок.
2. **Web:** `npm test` (Vitest: `vault`, `motion`, форматирование) и `npm run build` (`tsc && vite build`) проходят чисто с 0 ошибок.
3. **Live UI & Mobile Verification:** запуск реального `quant-server`, проверка в браузере на мобильном вьюпорте Xiaomi (`393×873`) и десктопе (`1280×800`) в Тёмной и Светлой темах — визуальный контроль всех 5 вкладок, шторки безопасности, переключения активов, тач-целей, отсутствия горизонтального переполнения и ошибок консоли.
