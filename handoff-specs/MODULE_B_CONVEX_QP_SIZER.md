# MODULE B: Convex QP Risk Sizer (Kelly + CVaR) & Детектор структуры цены (Squeeze / Liquidity Sweep)

> **Назначение:** Два чистых, 100% детерминированных математических модуля на Rust в `crates/quant-core`, без сетевых зависимостей и без сторонних C/Fortran солверов.

---

## ЧАСТЬ 1: Convex Portfolio & Position Sizer (`crates/quant-core/src/sizer.rs`)

### 1. Математическая постановка (QP-оптимизация с ограничениями)

Дано $N$ активов (поддерживает произвольное $N \ge 1$, включая 4 текущих и 20+ будущих):
- Вектор чистых ожидаемых доходностей за горизонт: $\mu \in \mathbb{R}^N$, где $\mu_i = \text{sign}_i \cdot \max(0, \text{ev\_net\_bps}_i) / 10000$ (если `action == NoTrade`, то $\mu_i = 0$).
- Матрица ковариаций доходностей горизонта $\Sigma \in \mathbb{R}^{N \times N}$:
  $$\Sigma_{ij} = \rho_{ij} \cdot \sigma_{H,i} \cdot \sigma_{H,j} + \varepsilon \cdot \delta_{ij}$$
  где $\rho_{ij}$ — матрица корреляций из `CrossAssetMetrics`, $\sigma_{H,i}$ — 1σ волатильность горизонта из GARCH(1,1), $\varepsilon = 10^{-8}$ (гарантия положительной определённости).
- Вектор текущих весов портфеля $w_{\text{prev}} \in \mathbb{R}^N$ (для штрафа за лишний оборот).

**Целевая выпуклая задача (Quadratic Programming):**
$$\max_{w \in \mathbb{R}^N} \quad \mu^\top w \;-\; \frac{\gamma}{2} w^\top \Sigma w \;-\; \lambda_{\text{turn}} \|w - w_{\text{prev}}\|_1$$

**При жёстких ограничениях (Constraints):**
1. **Профиль площадки:**
   - `LongOnly` (Telegram Wallet / Spot): $w_i \ge 0$ для всех $i$.
   - `LongShort` (Bybit / OKX Perp): $-w_{\max,i} \le w_i \le w_{\max,i}$.
2. **Индивидуальный потолок актива (Fractional Kelly + CVaR 99%):**
   - Для каждого активного сигнала $i$:
     $$f_{\text{Kelly},i} = \text{kelly\_fraction} \cdot \frac{p_{\text{win},i} \cdot R_i - (1 - p_{\text{win},i})}{R_i}$$
     где $\text{kelly\_fraction} = 0.25$ (четверть Келли), $R_i = \text{reward\_risk\_ratio}_i$.
   - Потолок по хвостовому риску:
     $$f_{\text{CVaR},i} = \frac{\text{max\_portfolio\_cvar\_pct}}{\max(\text{cvar\_99\_pct}_i, 0.5)}$$
   - Потолок по риску на 1 сделку до стопа (`max_risk_per_trade_pct`, по умолчанию `1.0%` депозита):
     $$f_{\text{SL},i} = \frac{\text{max\_risk\_per\_trade\_pct}}{\max(\text{sl\_pct}_i, 0.1)}$$
   - Итоговый лимит актива:
     $$w_{\max,i} = \min\left(f_{\text{Kelly},i},\; f_{\text{CVaR},i},\; f_{\text{SL},i},\; \text{hard\_single\_asset\_cap}\right)$$
3. **Суммарное плечо портфеля (L1-норма):**
   $$\sum_{i=1}^N |w_i| \le L_{\max} \quad (\text{1.0 для спота, до 2.0 для фьючерсов})$$

### 2. Алгоритм решения в чистом Rust

Реализовать **Projected Gradient Ascent с проксимальным шагом L1 (FISTA / Proximal Gradient)** + точной проекцией на L1-шар (алгоритм Duchi et al. $O(N \log N)$):
- Максимум `80` итераций, критерий остановки $\|w^{(k+1)} - w^{(k)}\|_\infty < 10^{-6}$.
- Шаг $\eta = 1 / (\gamma \cdot \lambda_{\max}(\Sigma) + 10^{-6})$ (оценка максимального собственного значения через 10 шагов power iteration).
- Время работы для $N = 20$: **< 50 микросекунд** (0 аллокаций в горячем цикле при переиспользовании буферов).

### 3. Выходной контракт (`PositionPlan`)

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SizerConfig {
    pub account_equity_usd: f64,      // По умолчанию 10_000.0
    pub max_risk_per_trade_pct: f64,  // По умолчанию 1.0% до стопа
    pub max_portfolio_cvar_pct: f64,  // По умолчанию 3.0%
    pub max_gross_leverage: f64,      // 1.0 (Spot/Wallet) или 2.0 (Perp)
    pub kelly_fraction: f64,          // 0.25
    pub risk_aversion_gamma: f64,     // 6.0
    pub turnover_penalty_bps: f64,    // 5.0
    pub long_only: bool,              // true для Telegram Wallet / Spot
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionPlan {
    pub allocation_pct: f64,          // Доля депозита [0..100%]
    pub notional_usd: f64,            // Рекомендуемый объём позиции в USD
    pub risk_to_stop_usd: f64,        // Максимальный убыток при срабатывании SL
    pub kelly_raw_pct: f64,
    pub cvar_cap_pct: f64,
    pub binding_constraint: String,   // "Kelly" | "CVaR99" | "StopRisk" | "PortfolioCap" | "NoTrade"
}
```

---

## ЧАСТЬ 2: Математический детектор структуры цены (`crates/quant-core/src/structure.rs`)

> Никакой субъективной «магии фигур». Только 3 статистически измеримых микроструктурных явления, которые затем проверяются в `MODULE A` (бэктестере).

1. **Volatility Squeeze (Сжатие волатильности / «Туннель»):**
   - Сравниваем ширину 20-барного канала Боллинджера ($2 \cdot \text{std}_{20}$) с 20-барным каналом Кельтнера ($1.5 \cdot \text{ATR}_{20}$), а также перцентиль текущей 15m-волатильности GARCH за последние 200 свечей.
   - `squeeze_intensity` $\in [0, 1]$, `is_squeeze = (bb_width < kc_width) && (garch_pct_rank < 0.25)`.
   - Границы туннеля (`tunnel_upper`, `tunnel_lower`) возвращаются для отрисовки на графике свечей.
2. **Liquidity Sweep («Крюк» / Сбор стопов с подтверждением поглощения):**
   - Находим значимые свинг-экстремумы (`swing_high`, `swing_low`) по окну последних 20–60 свечей (фрактал 3+3 бара, без перерисовки текущего).
   - **Bullish Sweep:** `low < swing_low`, но закрытие свечи возвращается выше `swing_low` (`close > swing_low`), И при этом `absorption_score > 0.45` или `cvd_divergence_score > 0.35`.
   - **Bearish Sweep:** симметрично сверху `high > swing_high` и `close < swing_high` + подтверждение поглощения/дивергенции.
3. **Volume Profile Key Levels (`POC`, `VAH`, `VAL`):**
   - Point of Control (цена максимального объёма за сессию) и 70% Value Area High/Low для отображения реальных уровней поддержки/сопротивления и усиления геометрии SL/TP.

---

## Критерии приёмки MODULE B

1. **QP-инварианты (unit-тесты):**
   - При `long_only = true` все $w_i \ge 0$, даже если по активу сигнал `Short`.
   - Сумма $\sum |w_i| \le L_{\max} + 10^{-6}$ при любых входах.
   - Риск до стопа `risk_to_stop_usd <= account_equity_usd * max_risk_per_trade_pct / 100.0`.
   - Два сильно коррелированных актива ($\rho = 0.95$) получают суммарно меньше веса, чем два некоррелированных ($\rho = 0.0$).
   - `NaN` / нулевая матрица корреляций не вызывают паники и возвращают безопасный `0.0`.
2. **Structure-инварианты:**
   - На синтетических данных сжатого диапазона `is_squeeze == true`, на импульсном выходе `is_squeeze == false`.
   - Синтетический прокол `swing_low` с возвратом + высоким `absorption_score` детектирует `BullishSweep`, без поглощения — нет.
