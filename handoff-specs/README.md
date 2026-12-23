# QuantPulse Institutional — Автономные пакеты разработки (Handoff Specs)

Эта папка содержит **3 полностью изолированных, самодостаточных пакета ТЗ** для тяжёлых модулей, которые можно отдать на длительную сфокусированную проработку (в отдельный чат, другому агенту, на отдельный сервер/GPU или разработчику) **без конфликтов с основной кодовой базой**.

---

## Состав автономного пакета

| Файл | Модуль | Куда интегрируется | Независимость |
| :--- | :--- | :--- | :--- |
| [MODULE_A_BACKTEST_ML_ONNX.md](./MODULE_A_BACKTEST_ML_ONNX.md) | **Walk-Forward Бэктестер + Triple-Barrier ML (LightGBM → ONNX)** | Новый крейт `crates/quant-backtest` + реализация `ProbabilityModel` в `crates/quant-core/src/decision.rs` | 100% автономно; можно гонять на гигабайтах истории на отдельной машине/GPU |
| [MODULE_B_CONVEX_QP_SIZER.md](./MODULE_B_CONVEX_QP_SIZER.md) | **Convex QP / Fractional Kelly / CVaR Risk Sizer + Детектор Squeeze & Liquidity Sweep** | Новые чистые модули `crates/quant-core/src/sizer.rs` и `structure.rs` | 100% чистая математика в Rust без сети и без UI |
| [MODULE_C_MULTIVENUE_REGISTRY.md](./MODULE_C_MULTIVENUE_REGISTRY.md) | **Мультиактивное ядро (`TON` + 100 альтов) + Bybit v5 / OKX / Binance + Раздельный WS + Профиль Telegram Wallet** | Рефакторинг `SymbolId` → `InstrumentKey`, `DashMap` реестр в `quant-server` и Companion UI в `web/` | Инфраструктурный пакет (выполнять первым перед масштабным расширением) |

---

## Общие нерушимые контракты проекта (для всех 3 модулей)

1. **Единицы измерения:**
   - Все комиссии, спреды, проскальзывание, `EV_net`, `horizon_sigma_bps` — строго в **базисных пунктах (`bps`, где `1% = 100 bps`)**.
   - Волатильности `garch_sigma_pct`, `yang_zhang_vol_pct`, `cvar_99_pct` — в **процентах (`%`)**.
   - Вероятности `p_win`, `hmm_probs`, `vpin`, `spoofing_churn_score`, `permutation_entropy` — в **`[0.0, 1.0]`**.
2. **Численная безопасность (Zero Panic / Zero NaN / Zero Null JSON):**
   - Любой выходной `f64` обязан проходить через `quant_core::sanitize_finite(v, fallback)`.
   - Сериализованный JSON не должен содержать `NaN`, `Infinity` или неожиданных `null` (проверяется тестом `test_all_presets_produce_finite_json`).
3. **Запрет на заглушки и lookahead-утечки:**
   - В бэктесте и ML запрещено использовать случайное разбиение (random train/test split) — только **Purged Walk-Forward с Embargo**.
   - В `TradeDecision` потолок калиброванной вероятности `p_win <= 0.68` (никаких «99% уверенности» на ликвидных рынках).
4. **Точка стыковки с уже работающим Этапом 1:**
   - Контракт вероятностной модели уже зафиксирован в `crates/quant-core/src/decision.rs`:
     ```rust
     pub trait ProbabilityModel: Send + Sync {
         fn model_name(&self) -> &'static str;
         fn predict(&self, features: &FeatureVector) -> (f64, f64); // (signed_score [-1,1], p_win [0.50,0.68])
         fn effective_weights(&self) -> [f64; 4];
         fn resolved_samples(&self) -> u64;
         fn brier_score(&self) -> f64;
     }
     ```

---

## Как передать пакет в другой чат или внешнему исполнителю

1. Откройте нужный файл (`MODULE_A_...`, `MODULE_B_...` или `MODULE_C_...`) и скопируйте его содержимое как стартовый промпт (или укажите путь `/home/nikita/Projects/something/handoff-specs/MODULE_X.md`).
2. После завершения работы проверьте критерии приёмки из раздела **Acceptance Criteria** внутри файла и прогоните:
   ```bash
   cargo test --workspace
   cd web && npx tsc --noEmit && npm test
   ```
