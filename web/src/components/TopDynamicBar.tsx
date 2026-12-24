import React, { useEffect, useRef } from 'react';
import {
  Check,
  ChevronDown,
  Lock,
  Moon,
  Pause,
  Play,
  Search,
  ShieldCheck,
  Sun,
  SunMoon,
} from 'lucide-react';
import type { FeedMode, FeedStatus, InstrumentKey, SymbolAnalytics, SymbolCode } from '../types/quant';
import { fmtPrice, fmtSigned, shortSymbolName } from '../utils/format';
import { triggerHaptic } from '../utils/motion';
import { useSlidingPill } from './AnimatedNumber';

interface Props {
  symbols: SymbolAnalytics[];
  activeSymbol: SymbolCode;
  activeDynamicKey: InstrumentKey | null;
  activeSymData: SymbolAnalytics | null;
  onSelectSymbol: (s: SymbolCode) => void;
  onOpenSearch: () => void;
  mode: FeedMode;
  feedStatus?: FeedStatus;
  onChangeMode: (m: FeedMode) => void;
  paused: boolean;
  onTogglePause: () => void;
  theme: 'system' | 'dark' | 'light';
  onCycleTheme: () => void;
  vaultUnlocked: boolean;
  onOpenSecurity: () => void;
  wsConnected: boolean;
  latencyMs: number | null;
  compactTicker: boolean;
  onTapTicker: () => void;
}

const MODE_OPTIONS: { value: FeedMode; short: string; label: string; desc: string }[] = [
  { value: 'Live', short: 'LIVE', label: 'Live Binance', desc: 'Реальный L2 стакан, сделки и деривативы' },
  { value: 'SimEquilibrium', short: 'SIM · Норма', label: 'Симул.: Норма', desc: 'Спокойный сбалансированный поток' },
  { value: 'SimShortSqueeze', short: 'SIM · Сквиз', label: 'Симул.: Шорт-сквиз', desc: 'Импульсный вынос шортов + рост VPIN' },
  { value: 'SimFlashCrash', short: 'SIM · Обвал', label: 'Симул.: Обвал', desc: 'Стресс-паника, всплеск Hawkes и CVaR' },
  { value: 'SimAbsorptionSpoof', short: 'SIM · Спуф', label: 'Симул.: Спуфинг', desc: 'Фейковые лимитные стены и поглощение' },
];

export const TopDynamicBar: React.FC<Props> = React.memo(({
  symbols,
  activeSymbol,
  activeDynamicKey,
  activeSymData,
  onSelectSymbol,
  onOpenSearch,
  mode,
  feedStatus,
  onChangeMode,
  paused,
  onTogglePause,
  theme,
  onCycleTheme,
  vaultUnlocked,
  onOpenSecurity,
  wsConnected,
  latencyMs,
  compactTicker,
  onTapTicker,
}) => {
  const segRef = useRef<HTMLDivElement | null>(null);
  const pill = useSlidingPill(segRef, activeDynamicKey ? '' : activeSymbol);
  const modeBtnRef = useRef<HTMLButtonElement | null>(null);
  const modePopRef = useRef<HTMLDivElement | null>(null);

  // Anchor positioning fallback for native popover when CSS `position-area` isn't supported
  useEffect(() => {
    const pop = modePopRef.current;
    const btn = modeBtnRef.current;
    if (!pop || !btn) return;
    if (window.CSS?.supports?.('position-area: bottom')) return;

    const onBeforeToggle = (ev: Event) => {
      const toggleEv = ev as Event & { newState?: string };
      if (toggleEv.newState !== 'open') return;
      const r = btn.getBoundingClientRect();
      pop.style.position = 'fixed';
      pop.style.margin = '0';
      pop.style.top = `${Math.min(window.innerHeight - 260, r.bottom + 8)}px`;
      pop.style.left = `${Math.max(12, Math.min(window.innerWidth - 270, r.right - 256))}px`;
    };
    pop.addEventListener('beforetoggle', onBeforeToggle);
    return () => pop.removeEventListener('beforetoggle', onBeforeToggle);
  }, []);

  const activeModeOpt = MODE_OPTIONS.find((m) => m.value === mode) ?? MODE_OPTIONS[0];
  const isSim = mode !== 'Live';
  const dotColor = !wsConnected
    ? 'var(--ios-amber)'
    : feedStatus === 'stale'
    ? 'var(--ios-red)'
    : isSim
    ? 'var(--ios-amber)'
    : 'var(--ios-green)';

  const ThemeIcon = theme === 'dark' ? Moon : theme === 'light' ? Sun : SunMoon;

  function selectMode(next: FeedMode) {
    triggerHaptic('selection');
    onChangeMode(next);
    const pop = modePopRef.current as (HTMLDivElement & { hidePopover?: () => void }) | null;
    try {
      pop?.hidePopover?.();
    } catch {
      // Ignore if already closed
    }
  }

  return (
    <header className="dynamic-bar">
      <div className="bar-brand">
        <button
          type="button"
          className="brand-ticker-btn"
          onClick={onTapTicker}
          aria-label="Перейти к обзору актива"
        >
          <span
            className={`pulse-dot ${wsConnected && !paused ? 'live' : ''}`}
            style={{ background: dotColor, color: dotColor }}
          />
          {compactTicker && activeSymData ? (
            <span style={{ display: 'inline-flex', alignItems: 'baseline', gap: 6, minWidth: 0 }}>
              <strong style={{ fontSize: 13.5, letterSpacing: '-0.02em' }}>
                {shortSymbolName(activeSymData.symbol)}
              </strong>
              <span className="tabular" style={{ fontSize: 13, fontWeight: 700 }}>
                {fmtPrice(activeSymData.price, activeSymData.pricePrecision)}
              </span>
              <span
                className="tabular"
                style={{
                  fontSize: 11,
                  fontWeight: 700,
                  color: activeSymData.change24hPct >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                }}
              >
                {fmtSigned(activeSymData.change24hPct, 1)}%
              </span>
            </span>
          ) : (
            <span style={{ display: 'inline-flex', alignItems: 'baseline', gap: 6 }}>
              <strong style={{ fontSize: 14.5, letterSpacing: '-0.025em' }}>QuantPulse</strong>
              <span className="tabular brand-latency-hide-sm" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
                {!wsConnected
                  ? 'сеть…'
                  : feedStatus === 'stale'
                  ? 'stale'
                  : latencyMs !== null
                  ? `${latencyMs}ms`
                  : 'live'}
              </span>
            </span>
          )}
        </button>
      </div>

      {/* Desktop centered symbol switcher */}
      <div className="bar-center">
        {symbols.length > 0 && (
          <div className="desktop-symbols-wrap">
            <div
              ref={segRef}
              className={`segmented-control ${pill.ready ? 'has-slider' : ''}`}
              role="group"
              aria-label="Выбор актива"
            >
              {pill.ready && !activeDynamicKey && (
                <span
                  className="segmented-indicator"
                  aria-hidden="true"
                  style={{
                    transform: `translate3d(${pill.left}px, 0, 0) scaleX(${pill.width})`,
                  }}
                />
              )}
              {symbols.map((s) => {
                const isSelected = !activeDynamicKey && s.symbol === activeSymbol;
                return (
                  <button
                    key={s.symbol}
                    type="button"
                    className={`segmented-btn tabular ${isSelected ? 'active' : ''}`}
                    aria-pressed={isSelected}
                    onClick={() => {
                      triggerHaptic('selection');
                      onSelectSymbol(s.symbol as SymbolCode);
                    }}
                  >
                    <span>{shortSymbolName(s.symbol)}</span>
                    <span style={{ color: s.change24hPct >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                      {fmtSigned(s.change24hPct, 1)}%
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        )}
      </div>

      <div className="bar-actions">
        {/* Multi-Venue Search Button (Bybit v5 Linear + OKX v5 Swap) */}
        <button
          type="button"
          className={`pill-btn search-pill-btn ${activeDynamicKey ? 'primary' : ''}`}
          onClick={() => {
            triggerHaptic('light');
            onOpenSearch();
          }}
          aria-label="Поиск монет Bybit и OKX"
          title="Поиск по каталогу Bybit Linear + OKX Swap (SUI, NOT, DOGE, PEPE...)"
        >
          <Search size={14} />
          <span className="pill-label-hide-sm">
            {activeDynamicKey
              ? `${
                  activeDynamicKey.venue === 'OkxSwap'
                    ? 'OKX'
                    : activeDynamicKey.venue === 'BybitLinear'
                    ? 'BYBIT'
                    : activeDynamicKey.venue
                } · ${shortSymbolName(activeDynamicKey.symbol)}`
              : 'Поиск · Биржи'}
          </span>
        </button>

        {/* Compact Soft Light Glass Popover Feed Mode Selector */}
        <button
          ref={modeBtnRef}
          type="button"
          className={`pill-btn mode-chip ${isSim ? 'is-sim' : ''}`}
          popoverTarget="feed-mode-menu"
          aria-label="Выбрать режим потока данных"
        >
          <span>{isSim ? 'SIM' : 'LIVE'}</span>
          <ChevronDown size={13} />
        </button>

        <div ref={modePopRef} id="feed-mode-menu" popover="auto" className="mode-popover-menu">
          <div className="kicker" style={{ padding: '4px 10px 8px' }}>
            Режим потока данных · {activeModeOpt.short}
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            {MODE_OPTIONS.map((opt) => {
              const active = opt.value === mode;
              return (
                <button
                  key={opt.value}
                  type="button"
                  className={`mode-option-btn ${active ? 'active' : ''}`}
                  onClick={() => selectMode(opt.value)}
                >
                  <div>
                    <div style={{ fontSize: 12.5, fontWeight: 700 }}>{opt.label}</div>
                    <div style={{ fontSize: 11, color: 'var(--text-secondary)', marginTop: 1 }}>
                      {opt.desc}
                    </div>
                  </div>
                  {active && <Check size={15} color="var(--ios-blue)" />}
                </button>
              );
            })}
          </div>
        </div>

        <button
          type="button"
          className="pill-btn icon-only"
          onClick={() => {
            triggerHaptic('light');
            onTogglePause();
          }}
          aria-label={paused ? 'Возобновить поток' : 'Пауза потока'}
          aria-pressed={paused}
          title={paused ? 'Возобновить поток' : 'Пауза потока'}
        >
          {paused ? <Play size={15} /> : <Pause size={15} />}
        </button>

        <button
          type="button"
          className="pill-btn icon-only"
          onClick={() => {
            triggerHaptic('selection');
            onCycleTheme();
          }}
          title={`Тема: ${theme === 'system' ? 'Авто' : theme === 'dark' ? 'Тёмная' : 'Светлая'}`}
          aria-label="Переключить тему"
        >
          <ThemeIcon size={15} />
        </button>

        <button
          type="button"
          className={`pill-btn ${vaultUnlocked ? 'primary' : ''}`}
          onClick={() => {
            triggerHaptic('light');
            onOpenSecurity();
          }}
          aria-label={vaultUnlocked ? 'Сейф открыт — открыть настройки безопасности' : 'Открыть центр безопасности'}
        >
          {vaultUnlocked ? <ShieldCheck size={15} /> : <Lock size={15} />}
          <span className="pill-label-hide-sm">{vaultUnlocked ? 'Сейф' : 'Защита'}</span>
        </button>
      </div>
    </header>
  );
});
