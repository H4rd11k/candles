# 04. Спецификация UI/UX и системы анимаций (HyperOS 4 Soft Light Glass × Institutional)

**Дата:** 2026-12-20  
**Стандарты:** Modern Web Guidance (Motion, Natural Interactions, Top-Layer Discrete Transitions, Directional View Transitions, Dialog/Popover, Performance) + эргономика Xiaomi HyperOS 4 (`393×873` / `412×915`, 120 Гц OLED).

> **Примечание по Mobbin MCP:** В ходе сессии вызов `mobbin_mobbin:search_screens` был отклонён сервером Mobbin (требуется платный тариф — подробный текст уведомления приведён в итоговом отчёте). Редизайн опирается исключительно на аудит исходного кода, Modern Web Guidance, спецификации HyperOS 4 Soft Light Glass и проверенные паттерны мобильных торговых терминалов без вымышленных ссылок на Mobbin.

---

## 1. Четырёхуровневая GPU-безопасная система поверхностей

Вместо тотального `backdrop-filter: blur(28px)` на каждой карточке используется иерархия из 4 оптических плоскостей, дающая реальную глубину и стабильные **120 Гц** на Adreno/Mali:

| Уровень | Назначение | Светлая тема («Porcelain Glass») | Тёмная тема («Obsidian OLED») | `backdrop-filter` |
|---|---|---|---|---|
| **L0: Canvas & Ambient Glow** | Фон экрана | `#f1f4f9` + мягкий статичный радиальный свет (оттенок плавно сдвигается за `900ms` при смене HMM-режима) | `#06080d` + глубокое сапфирово-изумрудное свечение (статичное, без бесконечных keyframes) | Нет |
| **L0.5: Metric Well (`.metric-well`)** | Внутренние плитки KPI, треки шкал, инпуты | `rgba(15, 23, 42, 0.042)`, бордер `rgba(15, 23, 42, 0.07)` | `rgba(4, 7, 13, 0.56)`, бордер `rgba(148, 163, 184, 0.11)`, внутренний теневой контур | Нет |
| **L1: Instrument Card (`.glass-card`)** | Карточки графиков, XAI, HMM, Risk, Tape | Сатиновый градиент `rgba(255,255,255,0.96) → rgba(248,251,255,0.91)`, верхний блик `inset 0 1px 0 #fff` | Сатиновый обсидиан `rgba(19,26,42,0.94) → rgba(11,16,27,0.97)`, верхний блик `inset 0 1px 0 rgba(255,255,255,0.08)` | **Нет** (0 перерисовок FBO при скролле) |
| **L2: Hero Focal Surface (`.hero-card`)** | Hero-карточка обзора и Standalone Widget | Возвышенная поверхность с тонкой режимной вуалью сверху (`color-mix` 8% от `--regime-accent`), радиус `26px` | Глубокий обсидиан с мягкой световой кромкой (`color-mix` 13% от `--regime-accent`), радиус `26px` | Нет на мобильном (чистый 120 Гц) |
| **L3: Floating Soft Light Glass** | `TopDynamicBar`, `BottomDock`, `[popover]`, `<dialog>`, `Toast`, `Chart HUD` | `rgba(255, 255, 255, 0.80)` + `blur(20px) saturate(175%)`, тонкая световая рамка | `rgba(14, 20, 34, 0.80)` + `blur(20px) saturate(180%)`, световой контур `inset 0 1px 0 rgba(255,255,255,0.14)` | **Да** (одновременно ≤ 2–3 элемента) |

---

## 2. Палитра сигналов и типографика

- **Акцент и семантика** (контраст ≥ 4.5:1 в обеих темах через `light-dark()` + media fallback):
  - `--ios-blue` (Hyper Blue): `#0d6efd` (Light) / `#3898ff` (Dark)
  - `--ios-green` (Bull / Healthy): `#0f8a4b` (Light) / `#2ee58d` (Dark)
  - `--ios-red` (Bear / Toxic / Stress): `#d92d20` (Light) / `#ff5550` (Dark)
  - `--ios-amber` (Warning / VWAP): `#b55d08` (Light) / `#ffca28` (Dark)
  - `--ios-cyan` (Microprice / Spectral): `#0277a8` (Light) / `#4fd1ff` (Dark)
  - `--ios-indigo` (HMM Regime): `#4f46e5` (Light) / `#8b88ff` (Dark)
- **Табличные цифры:** `.tabular` всегда включает `font-variant-numeric: tabular-nums lining-nums` — исключает горизонтальную «тряску» цифр при 4 Гц потоке.
- **Шкала кеглей:** Hero `clamp(1.75rem, 6vw, 2.2rem)`, KPI-lg `1.35rem`, KPI-md `1.05rem`, Title `0.94rem`, Body `0.8125rem`, Meta `0.72rem`, Micro `0.66rem` (верхний регистр с трекингом `0.04em`).

---

## 3. Архитектура анимаций и микро-взаимодействий

1. **Пружинная физика контролов (CSS `linear()` с fallback):**
   - Кнопки, чипы, переключатели активов: мгновенное тактильное сжатие `:active { scale: 0.96 }` и упругий возврат (`260ms`, `linear()` spring с мягким 2% овершутом).
   - Нижний док: плавающая капсула индикатора (`.tab-dock-indicator`) скользит по GPU `translate3d(...)` с пружиной `360ms` + лёгкий подъём активной иконки (`translateY(-1.5px) scale(1.08)`).
   - Скользящий индикатор сегментированных контролов (`.segmented-indicator`): переведён на GPU-only `transform: translate3d(X, 0, 0) scaleX(ratio)` вместо layout-свойства `width`.
2. **Плавная телеметрия без мерцания (`AnimatedNumber` + `SlotNumber`):**
   - `AnimatedNumber`: начальный текст рендерится один раз через `useRef`, дальнейшие тики обновляют `span.textContent` исключительно в едином rAF-планировщике (`<= 180ms`, `easeOutCubic` без овершута). Вспышка тика запускается через Web Animations API (`el.animate`) без forced reflow (`offsetWidth`).
   - `SlotNumber` (для главной цены в Hero и Standalone Widget): каждая изменяющаяся цифра `0–9` плавно прокручивается в вертикальном слоте (`translate3d(0, calc(var(--digit) * -10%), 0)`, `240ms`, каскад справа налево `14ms`). При смене актива или `prefers-reduced-motion: reduce` мгновенный снап.
3. **Направленные переходы вкладок без «пустого кадра»:**
   - Канвасы выполняют первую синхронную отрисовку в `useLayoutEffect`, а `runDirectionalViewTransition` сбрасывает скролл и выставляет `data-vt`, отключая конфликтующий `qp-card-enter` во время View Transition.
   - `::view-transition-old/new(main-content)` с `height: 100%; object-fit: none; object-position: top center` исключают вертикальное сплющивание.
4. **Интерактивные тач-графики (`useCanvasScrub`):**
   - На тачскрине вертикальный жест отдаётся нативному скроллу страницы; горизонтальное ведение (`|dx| > 8px && |dx| > 1.35 * |dy|`) или короткое удержание (`150ms`) захватывает указатель (`setPointerCapture`), включает 0мс-перекрестие и лёгкий тактильный тик (`4ms` вибрация) при пересечении баров/уровней; `pointerup` чисто скрывает HUD.
5. **Физичная нижняя шторка (`SecurityVaultSheet`):**
   - Захват жеста по всей шапке (`touch-action: none`) и при прокрутке контента до `scrollTop === 0`.
   - Мгновенная скорость по последним сэмплам указателя (`dy > 105 || (velocity > 0.55 && dy > 36)`).
   - Доводка закрытия через WAAPI (`dialog.animate`) от текущего `translateY(${dy}px)` до `translateY(100%)` без скачка вверх; при недотяге — пружинный возврат к `0` через `startSharedSpring`.
   - Критически-демпфированная кривая входа снизу на мобильном (без отрыва нижней кромки).
6. **Доступность (`prefers-reduced-motion: reduce`):**
   - Отключение сдвигов View Transitions, слот-барабана цифр, пружин, вибрации и пульсаций; мягкие быстрые opacity-переходы (`100ms`) для диалогов и поповеров.
