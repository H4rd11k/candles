# MODULE A: Автономный Walk-Forward Бэктестер + Triple-Barrier ML (LightGBM → ONNX)

> **Назначение:** Полностью автономный R&D-модуль для проверки математического ядра QuantPulse на исторических данных (месяцы/годы минутных свечей Binance/Bybit) и обучения табличной ML-модели, которая подключается в `quant-core` через уже существующий трейт `ProbabilityModel`.

---

## 1. Границы ответственности (Strict Scope)

- **Создавать / изменять:**
  - Новый крейт `crates/quant-backtest/` (добавить в `[workspace] members` в корневом `Cargo.toml`).
  - Опционально: Python-пайплайн обучения `ml/train_triple_barrier.py` + экспорт в `models/quantpulse_lgbm.onnx`.
  - Адаптер инференса `crates/quant-core/src/onnx_model.rs` (под feature-флагом `onnx`, реализующий `ProbabilityModel`).
- **НЕ трогать:** `crates/quant-server/src/security.rs`, `auth.rs`, `web/` UI-компоненты.

---

## 2. Источники данных и предотвращение утечек (Zero Lookahead)

1. **Загрузчик истории (`crates/quant-backtest/src/loader.rs`):**
   - Поддержка кэширования в локальный Parquet / CSV (`data/history/{venue}_{symbol}_1m.csv`) по REST API:
     - Binance: `GET /api/v3/klines?symbol=BTCUSDT&interval=1m&startTime=...&limit=1000`
     - Bybit v5: `GET /v5/market/kline?category=linear&symbol=TONUSDT&interval=1&start=...&limit=1000`
   - Обязательные активы для валидации: `BTCUSDT`, `ETHUSDT`, `SOLUSDT`, `TONUSDT` (минимум 90 дней 1m-свечей = ~129,600 баров на актив).
2. **Режим прогона по барам (Strictly Causal):**
   - На шаге $t$ в движок (`RegimeEngine`, `CrossRiskEngine`, `DecisionEngine`) подаются **только** закрытые свечи $0 \dots t$.
   - Запрещено нормировать фичи по среднему/дисперсии всего датасета — только скользящие/расширяющиеся статистики строго до $t$.

---

## 3. Разметка Triple-Barrier Method (López de Prado)

Для каждого бара $t$ с текущей ценой закрытия $P_t$, волатильностью 15-минутного горизонта $\sigma_H$ (из `DecisionEngine::horizon_sigma_bps`) и кандидатом стороны `Long` / `Short`:

- Верхний барьер прибыли: $\text{TP}_{\text{bps}} = m_{\text{tp}} \cdot \sigma_H$ (где $m_{\text{tp}} \in \{1.15, 1.60, 1.80\}$ по режиму HMM).
- Нижний барьер стопа: $\text{SL}_{\text{bps}} = m_{\text{sl}} \cdot \sigma_H$ (где $m_{\text{sl}} \in \{0.90, 1.00, 1.35\}$).
- Временной барьер: $T_{\max} = 15$ баров (минут).

Просматриваем будущие свечи $k = t+1 \dots t+T_{\max}$ (используя `high` и `low` с консервативным правилом: **если в одной свече пробиты и TP, и SL — засчитывается SL!**):
- Первым достигнут TP → метка `y = 1` (выигрыш `+TP_bps - total_cost_bps`).
- Первым достигнут SL → метка `y = 0` (проигрыш `-SL_bps - total_cost_bps`).
- Истёк таймер $T_{\max}$ → расчёт фактического выхода по `close[t + T_max]` за вычетом `total_cost_bps`; для бинарной классификации Meta-Labeling: `y = 1` если чистый PnL > 0, иначе `y = 0`.

---

## 4. Набор стационарных фич (Feature Export Schema)

Экспортировать для каждого бара $t \ge 120$ вектор ~22 стационарных признаков (без сырых цен!):
1. `flow_z`, `deriv_z`, `regime_z`, `micro_z` (из `QuantAggregator::aggregate`)
2. `garch_sigma_pct`, `yang_zhang_vol_pct`, `garman_klass_vol_pct`, `horizon_sigma_bps`
3. `hurst_rs`, `variance_ratio_5`, `permutation_entropy`, `spectral_entropy`, `dominant_cycle_bars`
4. `hmm_prob_range`, `hmm_prob_trend`, `hmm_prob_panic`
5. `vwap_z_score`, `cvar_99_pct`, `skewness`, `excess_kurtosis`
6. `ret_1m_bps`, `ret_5m_bps`, `ret_15m_bps`, `vol_ratio_5m_60m` (относительный объём)
7. Метаданные для Purged CV: `timestamp_ms`, `symbol`, `candidate_side`, `entry_price`, `tp_bps`, `sl_bps`, `cost_bps`, `label_y`, `net_pnl_bps`.

---

## 5. Протокол обучения и валидации (Purged Walk-Forward CV)

- **Схема разбиения:**
  - Скользящее окно: **Train = 45 дней**, **Purge/Embargo = 1 день** (удалить бары вблизи стыка, чтобы барьеры 15m и скользящие окна 256 баров не протекали), **Validation/Test = 15 дней**. Сдвиг окна на 15 дней → минимум 4–6 независимых out-of-sample фолдов.
- **Модели для честного сравнения (одинаковый профиль комиссий: `20 bps` Spot Taker и `11 bps` Perp Taker):**
  1. `Baseline-0`: Случайный вход / Buy-and-Hold.
  2. `Baseline-1`: Текущий `PriorCalibratedLogistic` + `OnlineAdaptiveModel` из `crates/quant-core/src/decision.rs`.
  3. `ML-LightGBM`: `LGBMClassifier` с жёсткой регуляризацией (`max_depth=4`, `num_leaves=15`, `min_child_samples=200`, `colsample_bytree=0.7`, `subsample=0.7`, `reg_alpha=5.0`, `reg_lambda=10.0`) + **Isotonic / Platt Calibration** вероятностей на отдельной калибровочной части train-фолда, с клиппингом выхода в `[0.50, 0.68]`.
  4. `ML-CatBoost`: аналогично для проверки устойчивости.
- **Экспорт:** `onnxmltools` / `skl2onnx` → `models/quantpulse_lgbm.onnx` (вход: `float32[1, N_FEATURES]`, выход: откалиброванная вероятность `p_win`).

---

## 6. Метрики отчёта и жёсткий Go / No-Go критерий

Бэктестер обязан печатать JSON + Markdown-таблицу по каждому фолду и суммарно Out-of-Sample:
- `Net Return (%)` (после всех комиссий, спреда и Kyle's $\lambda$ impact)
- `Annualized Sharpe Ratio` и `Sortino Ratio`
- `Profit Factor` (`sum(wins) / |sum(losses)|`)
- `Max Drawdown (%)`
- `Win Rate (%)`, `Average R:R`, `Brier Score` (качество калибровки вероятностей)
- `NoTrade Ratio (%)` (доля времени, когда Veto-фильтры держали депозит вне рынка)

**Критерий допуска модели в продакшн (Go / No-Go):**
1. Out-of-Sample `Profit Factor >= 1.15` и `Net Sharpe >= 1.0` на **большинстве** фолдов (а не за счёт 1 удачного пампа).
2. `ML-LightGBM` обязан побить `Baseline-1` по `Brier Score` и `Net Sharpe` при сопоставимой или меньшей просадке (`Max Drawdown`).
3. Если ни одна модель не проходит порог после `20 bps` комиссий — бэктестер обязан **честно выдать `NO-GO`** и показать точку безубыточности по комиссиям (например, работает ли стратегия при мейкер-комиссии `4 bps` или на более длинном горизонте `60m`).
