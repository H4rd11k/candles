import React, { Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  BrainCircuit,
  GitCompare,
  Layers,
  LayoutGrid,
  RefreshCw,
  WifiOff,
  X,
} from 'lucide-react';
import { useSlidingPill } from './components/AnimatedNumber';
import { OverviewTab } from './components/OverviewTab';
import { TopDynamicBar } from './components/TopDynamicBar';
import { DEFAULT_VAULT_DATA, saveWithActiveKey } from './crypto/vault';

const MicrostructureTab = React.lazy(() =>
  import('./components/MicrostructureTab').then((m) => ({ default: m.MicrostructureTab }))
);
const QuantRegimeTab = React.lazy(() =>
  import('./components/QuantRegimeTab').then((m) => ({ default: m.QuantRegimeTab }))
);
const CrossRiskTab = React.lazy(() =>
  import('./components/CrossRiskTab').then((m) => ({ default: m.CrossRiskTab }))
);
const WidgetsStudioTab = React.lazy(() =>
  import('./components/WidgetsStudioTab').then((m) => ({ default: m.WidgetsStudioTab }))
);
const SecurityVaultSheet = React.lazy(() =>
  import('./components/SecurityVaultSheet').then((m) => ({ default: m.SecurityVaultSheet }))
);
const AssetSearchSheet = React.lazy(() =>
  import('./components/AssetSearchSheet').then((m) => ({ default: m.AssetSearchSheet }))
);
const StandaloneWidgetView = React.lazy(() =>
  import('./components/StandaloneWidgetView').then((m) => ({ default: m.StandaloneWidgetView }))
);
import type {
  FeedMode,
  HomeWidgetConfig,
  InstrumentAnalytics,
  InstrumentKey,
  InstrumentMeta,
  MarketStatePayload,
  SymbolAnalytics,
  SymbolCode,
  TabId,
  VaultData,
} from './types/quant';
import { fmtSigned, shortSymbolName } from './utils/format';
import { runDirectionalViewTransition, triggerHaptic } from './utils/motion';
import {
  loadCachedSnapshot,
  loadUiPrefs,
  saveCachedSnapshotThrottled,
  saveUiPrefs,
  showPlatformNotification,
} from './utils/pwa';

const TAB_ITEMS: { id: TabId; label: string; icon: React.ComponentType<{ size?: number }> }[] = [
  { id: 'overview', label: 'Обзор', icon: Activity },
  { id: 'microstructure', label: 'Поток', icon: Layers },
  { id: 'regime', label: 'Режимы', icon: BrainCircuit },
  { id: 'statarb', label: 'СтатАрб', icon: GitCompare },
  { id: 'widgets', label: 'Виджеты', icon: LayoutGrid },
];

const VALID_TABS: TabId[] = ['overview', 'microstructure', 'regime', 'statarb', 'widgets'];
const VALID_SYMS: SymbolCode[] = ['BTCUSDT', 'ETHUSDT', 'SOLUSDT', 'BNBUSDT'];

const TabSuspenseFallback: React.FC = () => (
  <div className="bento-grid" aria-busy="true" aria-label="Загрузка раздела">
    <section className="glass-card col-12" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      <div className="skeleton-block" style={{ blockSize: 20, inlineSize: '34%' }} />
      <div className="skeleton-block" style={{ blockSize: 168 }} />
    </section>
    <section className="glass-card col-6" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
      <div className="skeleton-block" style={{ blockSize: 16, inlineSize: '46%' }} />
      <div className="skeleton-block" style={{ blockSize: 112 }} />
    </section>
    <section className="glass-card col-6" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
      <div className="skeleton-block" style={{ blockSize: 16, inlineSize: '46%' }} />
      <div className="skeleton-block" style={{ blockSize: 112 }} />
    </section>
  </div>
);

const DialogAutoOpener: React.FC<{
  dialogRef: React.RefObject<HTMLDialogElement | null>;
  pendingRef: React.MutableRefObject<boolean>;
}> = ({ dialogRef, pendingRef }) => {
  useEffect(() => {
    if (pendingRef.current && dialogRef.current && !dialogRef.current.open) {
      pendingRef.current = false;
      dialogRef.current.showModal();
    }
  });
  return null;
};

// ============================================================================
// Crash-Resilient Error Boundary (Zero white-screen crashes on Xiaomi HyperOS 4)
// ============================================================================

class TerminalErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { hasError: boolean; message: string }
> {
  constructor(props: { children: React.ReactNode }) {
    super(props);
    this.state = { hasError: false, message: '' };
  }

  static getDerivedStateFromError(err: Error) {
    return { hasError: true, message: err?.message || 'Ошибка рендера интерфейса' };
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="app-shell" style={{ justifyContent: 'center', alignItems: 'center' }}>
          <div className="glass-card" style={{ maxInlineSize: 380, textAlign: 'center' }}>
            <AlertTriangle size={28} color="var(--ios-amber)" style={{ marginBottom: 8 }} />
            <h2 style={{ margin: '0 0 8px', fontSize: 17 }}>Сбой отображения терминала</h2>
            <p style={{ margin: '0 0 16px', fontSize: 12.5, color: 'var(--text-secondary)' }}>
              {this.state.message}
            </p>
            <button
              type="button"
              className="pill-btn primary"
              onClick={() => window.location.reload()}
            >
              <RefreshCw size={14} />
              <span>Перезагрузить терминал</span>
            </button>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

// ============================================================================
// Full-Width Mobile 4-Coin Asset Rail (0% clipping on 360-412px Xiaomi!)
// ============================================================================

const MobileAssetRail: React.FC<{
  symbols: SymbolAnalytics[];
  activeSymbol: SymbolCode;
  isDynamicActive: boolean;
  onSelect: (s: SymbolCode) => void;
}> = React.memo(({ symbols, activeSymbol, isDynamicActive, onSelect }) => {
  const segRef = useRef<HTMLDivElement | null>(null);
  const pill = useSlidingPill(segRef, isDynamicActive ? '' : activeSymbol);

  if (symbols.length === 0) return null;

  return (
    <div className="mobile-asset-rail">
      <div
        ref={segRef}
        className={`segmented-control full-width ${pill.ready ? 'has-slider' : ''}`}
        role="group"
        aria-label="Быстрый выбор актива"
      >
        {pill.ready && !isDynamicActive && (
          <span
            className="segmented-indicator"
            aria-hidden="true"
            style={{
              transform: `translate3d(${pill.left}px, 0, 0) scaleX(${pill.width})`,
            }}
          />
        )}
        {symbols.map((s) => {
          const isSelected = !isDynamicActive && s.symbol === activeSymbol;
          return (
            <button
              key={s.symbol}
              type="button"
              className={`segmented-btn tabular ${isSelected ? 'active' : ''}`}
              aria-pressed={isSelected}
              onClick={() => {
                triggerHaptic('selection');
                onSelect(s.symbol as SymbolCode);
              }}
            >
              <span>{shortSymbolName(s.symbol)}</span>
              <span
                style={{
                  fontSize: 10,
                  color: s.change24hPct >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                }}
              >
                {fmtSigned(s.change24hPct, 1)}%
              </span>
            </button>
          );
        })}
      </div>
    </div>
  );
});

// ============================================================================
// Main Terminal App
// ============================================================================

const TerminalApp: React.FC = () => {
  const persisted = useMemo(() => loadUiPrefs(), []);
  const params = new URLSearchParams(window.location.search);
  const initTabParam = params.get('tab') as TabId | null;
  const initSymParam = params.get('symbol') as SymbolCode | null;

  const [market, setMarket] = useState<MarketStatePayload | null>(() => loadCachedSnapshot());
  const [activeSymbol, setActiveSymbol] = useState<SymbolCode>(() =>
    initSymParam && VALID_SYMS.includes(initSymParam)
      ? initSymParam
      : persisted.symbol && VALID_SYMS.includes(persisted.symbol)
      ? persisted.symbol
      : 'BTCUSDT'
  );
  const [activeTab, setActiveTab] = useState<TabId>(() =>
    initTabParam && VALID_TABS.includes(initTabParam)
      ? initTabParam
      : persisted.tab && VALID_TABS.includes(persisted.tab)
      ? persisted.tab
      : 'overview'
  );
  const [paused, setPaused] = useState(false);
  const [wsConnected, setWsConnected] = useState(false);
  const [latencyMs, setLatencyMs] = useState<number | null>(null);
  const [theme, setTheme] = useState<'system' | 'dark' | 'light'>(() => persisted.theme ?? 'system');
  const [toastMsg, setToastMsg] = useState<string | null>(null);
  const [toastExiting, setToastExiting] = useState(false);
  const [scrolledPastHero, setScrolledPastHero] = useState(false);

  const [vaultData, setVaultData] = useState<VaultData>(DEFAULT_VAULT_DATA);
  const [vaultKey, setVaultKey] = useState<CryptoKey | null>(null);
  const [vaultSalt, setVaultSalt] = useState<Uint8Array | null>(null);
  const [activeDynamicKey, setActiveDynamicKey] = useState<InstrumentKey | null>(null);
  const [dynamicAnalytics, setDynamicAnalytics] = useState<InstrumentAnalytics | null>(null);
  const [securityMounted, setSecurityMounted] = useState(false);
  const [searchMounted, setSearchMounted] = useState(false);

  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const vaultDataRef = useRef(vaultData);
  vaultDataRef.current = vaultData;
  const lastAlertTsRef = useRef<Record<string, number>>({});
  const lastActivityWallMsRef = useRef<number>(Date.now());
  const toastHideTimerRef = useRef<number | undefined>(undefined);
  const toastClearTimerRef = useRef<number | undefined>(undefined);
  const mainRef = useRef<HTMLElement | null>(null);
  const sentinelRef = useRef<HTMLDivElement | null>(null);
  const securityDialogRef = useRef<HTMLDialogElement | null>(null);
  const searchDialogRef = useRef<HTMLDialogElement | null>(null);
  const securityOpenPendingRef = useRef(false);
  const searchOpenPendingRef = useRef(false);
  const forceReconnectRef = useRef<(() => void) | null>(null);

  const showToast = useCallback((text: string) => {
    if (toastHideTimerRef.current) window.clearTimeout(toastHideTimerRef.current);
    if (toastClearTimerRef.current) window.clearTimeout(toastClearTimerRef.current);
    setToastExiting(false);
    setToastMsg(text);
    toastHideTimerRef.current = window.setTimeout(() => {
      setToastExiting(true);
      toastClearTimerRef.current = window.setTimeout(() => {
        setToastMsg((cur) => (cur === text ? null : cur));
        setToastExiting(false);
      }, 220);
    }, 4600);
  }, []);

  const dismissToast = useCallback(() => {
    if (toastHideTimerRef.current) window.clearTimeout(toastHideTimerRef.current);
    if (toastClearTimerRef.current) window.clearTimeout(toastClearTimerRef.current);
    setToastExiting(true);
    toastClearTimerRef.current = window.setTimeout(() => {
      setToastMsg(null);
      setToastExiting(false);
    }, 200);
  }, []);

  // Persist tab / symbol / theme so HyperOS 4 background discards restore exact user view
  useEffect(() => {
    saveUiPrefs({ tab: activeTab, symbol: activeSymbol, theme });
  }, [activeTab, activeSymbol, theme]);

  // Sync theme attribute on :root AND Android HyperOS status/navigation bar <meta name="theme-color">
  useEffect(() => {
    const root = document.documentElement;
    if (theme === 'system') root.removeAttribute('data-theme');
    else root.setAttribute('data-theme', theme);

    const syncThemeColor = () => {
      const dark =
        theme === 'dark' ||
        (theme === 'system' && window.matchMedia?.('(prefers-color-scheme: dark)').matches);
      const color = dark ? '#06080D' : '#F1F4F9';
      let meta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]:not([media])');
      if (!meta) {
        meta = document.createElement('meta');
        meta.name = 'theme-color';
        document.head.appendChild(meta);
      }
      meta.content = color;
    };

    syncThemeColor();
    const mq = window.matchMedia?.('(prefers-color-scheme: dark)');
    mq?.addEventListener?.('change', syncThemeColor);
    return () => mq?.removeEventListener?.('change', syncThemeColor);
  }, [theme]);

  // Detect scrolling past top hero so mobile TopDynamicBar morphs into compact live ticker
  useEffect(() => {
    const sentinel = sentinelRef.current;
    if (!sentinel || typeof IntersectionObserver === 'undefined') return;
    const io = new IntersectionObserver(
      (entries) => {
        const visible = entries[0]?.isIntersecting ?? true;
        setScrolledPastHero(!visible);
      },
      { threshold: 0 }
    );
    io.observe(sentinel);
    return () => io.disconnect();
  }, []);

  // HyperOS 4 Resilient WebSocket + Frame Coalescing + Zombie Watchdog + Background Pause
  useEffect(() => {
    let ws: WebSocket | null = null;
    let closed = false;
    let reconnectTimer: number | undefined;
    let backoffMs = 800;
    let lastFrameWallMs = Date.now();
    let pendingPayload: MarketStatePayload | null = null;
    let flushRafId: number | null = null;

    function fetchSnapshotOnce() {
      fetch('/api/v1/snapshot')
        .then((r) => (r.ok ? r.json() : null))
        .then((d: MarketStatePayload | null) => {
          if (d && Array.isArray(d.symbols)) {
            setMarket(d);
            saveCachedSnapshotThrottled(d);
          }
        })
        .catch(() => {});
    }

    fetchSnapshotOnce();

    function fireAlert(key: string, text: string) {
      const now = Date.now();
      if (now - (lastAlertTsRef.current[key] ?? 0) < 30_000) return;
      lastAlertTsRef.current[key] = now;
      showToast(text);
      if (vaultDataRef.current.notificationsEnabled) {
        triggerHaptic('alert');
        void showPlatformNotification('QuantPulse Alert', text, key);
      }
    }

    function commitPayload(payload: MarketStatePayload) {
      const lag = Math.max(0, Math.min(9999, Date.now() - payload.updatedAtMs));
      setLatencyMs(lag);
      setMarket(payload);
      saveCachedSnapshotThrottled(payload);

      const v = vaultDataRef.current;
      for (const s of payload.symbols) {
        if (s.orderflow.vpin >= v.vpinAlertThreshold) {
          fireAlert(
            `vpin-${s.symbol}`,
            `${s.symbol.replace('USDT', '')}: VPIN ${(s.orderflow.vpin * 100).toFixed(0)}% ≥ ${(v.vpinAlertThreshold * 100).toFixed(0)}%`
          );
        }
      }
      for (const p of payload.crossAsset.pairs) {
        if (Math.abs(p.spreadZScore) >= v.zScoreAlertThreshold) {
          fireAlert(
            `z-${p.pairName}`,
            `СтатАрб ${p.pairName}: Z=${p.spreadZScore.toFixed(2)}σ`
          );
        }
      }
    }

    function scheduleFlush() {
      if (flushRafId !== null || document.hidden) return;
      flushRafId = window.requestAnimationFrame(() => {
        flushRafId = null;
        if (pendingPayload) {
          const next = pendingPayload;
          pendingPayload = null;
          commitPayload(next);
        }
      });
    }

    function connect(forceReset = false) {
      if (closed) return;
      if (document.hidden && !forceReset) return;
      if (forceReset && ws) {
        try {
          ws.onclose = null;
          ws.close();
        } catch {
          // Ignore close errors
        }
        ws = null;
      }
      if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
        return;
      }

      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      try {
        ws = new WebSocket(`${proto}//${window.location.host}/ws`);
      } catch {
        setWsConnected(false);
        return;
      }

      ws.onopen = () => {
        setWsConnected(true);
        backoffMs = 800;
        lastFrameWallMs = Date.now();
      };

      ws.onmessage = (ev) => {
        lastFrameWallMs = Date.now();
        if (pausedRef.current) return;
        try {
          const payload = JSON.parse(ev.data) as MarketStatePayload;
          if (document.hidden) {
            // Coalesce while backgrounded (0 React renders in background!)
            pendingPayload = payload;
            return;
          }
          pendingPayload = payload;
          scheduleFlush();
        } catch {
          // Ignore malformed frame
        }
      };

      ws.onerror = () => {
        // onclose handles reconnect
      };

      ws.onclose = () => {
        setWsConnected(false);
        ws = null;
        if (!closed && !document.hidden) {
          reconnectTimer = window.setTimeout(() => connect(false), backoffMs);
          backoffMs = Math.min(12_000, Math.round(backoffMs * 1.8));
        }
      };
    }

    forceReconnectRef.current = () => {
      if (reconnectTimer) clearTimeout(reconnectTimer);
      backoffMs = 800;
      fetchSnapshotOnce();
      connect(true);
    };

    // HyperOS 4 half-open zombie socket watchdog: checks every 2.5s when visible
    const watchdogId = window.setInterval(() => {
      if (closed || document.hidden || pausedRef.current) return;
      const silenceMs = Date.now() - lastFrameWallMs;
      if (ws && ws.readyState === WebSocket.OPEN && silenceMs > 6_500) {
        backoffMs = 800;
        fetchSnapshotOnce();
        connect(true);
      } else if (!ws && navigator.onLine !== false) {
        connect(false);
      }
    }, 2_500);

    const onWake = () => {
      if (document.visibilityState === 'visible') {
        if (pendingPayload) {
          const next = pendingPayload;
          pendingPayload = null;
          commitPayload(next);
        }
        const stale = Date.now() - lastFrameWallMs > 4_000;
        if (stale || !ws || ws.readyState !== WebSocket.OPEN) {
          if (reconnectTimer) clearTimeout(reconnectTimer);
          backoffMs = 800;
          fetchSnapshotOnce();
          connect(stale);
        }
      }
    };

    const onPageHide = () => {
      if (reconnectTimer) clearTimeout(reconnectTimer);
    };

    connect(false);
    document.addEventListener('visibilitychange', onWake);
    window.addEventListener('online', onWake);
    window.addEventListener('pageshow', onWake);
    document.addEventListener('resume', onWake);
    window.addEventListener('pagehide', onPageHide);

    return () => {
      closed = true;
      forceReconnectRef.current = null;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      if (flushRafId !== null) window.cancelAnimationFrame(flushRafId);
      window.clearInterval(watchdogId);
      if (toastHideTimerRef.current) clearTimeout(toastHideTimerRef.current);
      if (toastClearTimerRef.current) clearTimeout(toastClearTimerRef.current);
      document.removeEventListener('visibilitychange', onWake);
      window.removeEventListener('online', onWake);
      window.removeEventListener('pageshow', onWake);
      document.removeEventListener('resume', onWake);
      window.removeEventListener('pagehide', onPageHide);
      ws?.close();
    };
  }, [showToast]);

  // Doze-Resilient Inactivity Auto-Lock for Vault (5 min wall-clock check)
  useEffect(() => {
    if (!vaultKey) return;
    const TIMEOUT_MS = 5 * 60_000;
    lastActivityWallMsRef.current = Date.now();

    const lockNow = () => {
      setVaultKey(null);
      setVaultSalt(null);
    };

    const checkExpiry = () => {
      if (Date.now() - lastActivityWallMsRef.current >= TIMEOUT_MS) {
        lockNow();
        return true;
      }
      return false;
    };

    let timeoutId = window.setTimeout(lockNow, TIMEOUT_MS);
    const reset = () => {
      if (checkExpiry()) return;
      lastActivityWallMsRef.current = Date.now();
      clearTimeout(timeoutId);
      timeoutId = window.setTimeout(lockNow, TIMEOUT_MS);
    };
    const onVis = () => {
      if (document.visibilityState === 'visible') {
        checkExpiry();
      }
    };

    window.addEventListener('pointerdown', reset, { passive: true });
    window.addEventListener('keydown', reset);
    document.addEventListener('visibilitychange', onVis);
    return () => {
      clearTimeout(timeoutId);
      window.removeEventListener('pointerdown', reset);
      window.removeEventListener('keydown', reset);
      document.removeEventListener('visibilitychange', onVis);
    };
  }, [vaultKey]);

  // Live polling for active dynamic Bybit v5 instrument (on-demand DashMap registry)
  useEffect(() => {
    if (!activeDynamicKey) return;
    let alive = true;
    const url = `/api/v1/instrument/${activeDynamicKey.venue}/${encodeURIComponent(activeDynamicKey.symbol)}`;

    const fetchDynamic = () => {
      if (!alive || pausedRef.current || document.hidden) return;
      fetch(url)
        .then((r) => (r.ok ? r.json() : null))
        .then((data: InstrumentAnalytics | null) => {
          if (alive && data) {
            setDynamicAnalytics(data);
          }
        })
        .catch(() => {});
    };

    fetchDynamic();
    const id = window.setInterval(fetchDynamic, 900);
    const onVis = () => {
      if (document.visibilityState === 'visible') fetchDynamic();
    };
    document.addEventListener('visibilitychange', onVis);
    return () => {
      alive = false;
      window.clearInterval(id);
      document.removeEventListener('visibilitychange', onVis);
    };
  }, [activeDynamicKey]);

  const handleSelectBinanceSymbol = useCallback((s: SymbolCode) => {
    setActiveDynamicKey(null);
    setDynamicAnalytics(null);
    setActiveSymbol(s);
  }, []);

  const handleSelectDynamicInstrument = useCallback((meta: InstrumentMeta) => {
    setActiveDynamicKey((prev) => {
      if (!prev || prev.venue !== meta.key.venue || prev.symbol !== meta.key.symbol) {
        setDynamicAnalytics(null);
      }
      return meta.key;
    });
  }, []);

  const switchTab = useCallback(
    (next: TabId, nextSymbol?: SymbolCode) => {
      if (nextSymbol) {
        setActiveDynamicKey(null);
        setDynamicAnalytics(null);
        if (nextSymbol !== activeSymbol) {
          setActiveSymbol(nextSymbol);
        }
      }
      if (next === activeTab) return;
      triggerHaptic('selection');
      const prevIdx = TAB_ITEMS.findIndex((t) => t.id === activeTab);
      const nextIdx = TAB_ITEMS.findIndex((t) => t.id === next);
      const dir = nextIdx >= prevIdx ? 'forward' : 'backward';
      runDirectionalViewTransition(
        dir,
        () => setActiveTab(next),
        () => mainRef.current?.focus({ preventScroll: true }),
        { resetScroll: true }
      );
    },
    [activeTab, activeSymbol]
  );

  const changeMode = useCallback(
    async (mode: FeedMode) => {
      try {
        const res = await fetch('/api/v1/mode', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ mode }),
        });
        if (!res.ok) {
          showToast(
            res.status === 401
              ? 'Для смены режима войдите по Passkey в Центре безопасности'
              : 'Не удалось переключить режим потока'
          );
        }
      } catch {
        showToast('Нет связи с сервером при переключении режима');
      }
    },
    [showToast]
  );

  const updateVaultData = useCallback(
    async (next: VaultData) => {
      setVaultData(next);
      if (vaultKey && vaultSalt) {
        await saveWithActiveKey(vaultKey, vaultSalt, next);
      }
    },
    [vaultKey, vaultSalt]
  );

  const updateWidgets = useCallback(
    (nextWidgets: HomeWidgetConfig[]) => {
      void updateVaultData({ ...vaultDataRef.current, widgets: nextWidgets }).catch(() => {
        showToast('Ошибка сохранения виджетов в зашифрованный сейф');
      });
    },
    [updateVaultData, showToast]
  );

  const onTogglePause = useCallback(() => setPaused((p) => !p), []);
  const onCycleTheme = useCallback(
    () => setTheme((t) => (t === 'system' ? 'dark' : t === 'dark' ? 'light' : 'system')),
    []
  );
  const onOpenSecurity = useCallback(() => {
    if (securityDialogRef.current) {
      securityDialogRef.current.showModal();
    } else {
      securityOpenPendingRef.current = true;
      setSecurityMounted(true);
    }
  }, []);
  const onOpenSearch = useCallback(() => {
    if (searchDialogRef.current) {
      searchDialogRef.current.showModal();
    } else {
      searchOpenPendingRef.current = true;
      setSearchMounted(true);
    }
  }, []);
  const onClearDynamic = useCallback(() => {
    setActiveDynamicKey(null);
    setDynamicAnalytics(null);
  }, []);
  const onTapTicker = useCallback(() => {
    if (activeTab !== 'overview') {
      switchTab('overview');
    } else {
      window.scrollTo({ top: 0, behavior: 'smooth' });
    }
  }, [activeTab, switchTab]);

  const onUnlockVault = useCallback((data: VaultData, key: CryptoKey, salt: Uint8Array) => {
    setVaultData(data);
    setVaultKey(key);
    setVaultSalt(salt);
  }, []);
  const onLockVault = useCallback(() => {
    setVaultKey(null);
    setVaultSalt(null);
  }, []);

  const dynamicSym: SymbolAnalytics | null = useMemo(() => {
    if (!dynamicAnalytics) return null;
    const venue = dynamicAnalytics.meta.key.venue;
    const venueLabel =
      venue === 'BybitLinear'
        ? 'BYBIT PERP'
        : venue === 'OkxSwap'
        ? 'OKX SWAP'
        : venue;
    return {
      symbol: dynamicAnalytics.meta.key.symbol,
      venue,
      venueLabel,
      pricePrecision: dynamicAnalytics.meta.capabilities.pricePrecision,
      price: dynamicAnalytics.price,
      change24hPct: dynamicAnalytics.change24hPct,
      candles: dynamicAnalytics.candles,
      orderbook: dynamicAnalytics.orderbook,
      orderflow: dynamicAnalytics.orderflow,
      regime: dynamicAnalytics.regime,
      derivatives: dynamicAnalytics.derivatives,
      tailRisk: dynamicAnalytics.tailRisk,
      directionalPressure: dynamicAnalytics.directionalPressure,
      stressIndex: dynamicAnalytics.stressIndex,
      regimeLabel: dynamicAnalytics.regimeLabel,
      confidenceQuality: dynamicAnalytics.confidenceQuality,
      attributions: dynamicAnalytics.attributions,
      alerts: dynamicAnalytics.alerts,
      decision: dynamicAnalytics.decision,
      positionPlan: dynamicAnalytics.positionPlan,
      structure: dynamicAnalytics.structure,
    };
  }, [dynamicAnalytics]);

  const activeSym =
    (activeDynamicKey ? dynamicSym : null) ??
    market?.symbols.find((s) => s.symbol === activeSymbol) ??
    market?.symbols[0] ??
    null;
  const activeTabIdx = Math.max(0, TAB_ITEMS.findIndex((t) => t.id === activeTab));
  const showCompactTicker = scrolledPastHero || activeTab !== 'overview';

  return (
    <div
      className={`app-shell ${paused ? 'is-paused' : ''}`}
      data-regime={activeSym?.regime.hmmState ?? 'LowVolRange'}
    >
      <div className="ambient-mesh" />

      {toastMsg && (
        <button
          type="button"
          className={`toast-banner ${toastExiting ? 'exiting' : ''}`}
          role="status"
          aria-live="polite"
          onClick={dismissToast}
        >
          <AlertTriangle size={15} color="var(--ios-red)" style={{ flexShrink: 0 }} />
          <span style={{ textAlign: 'left', flex: 1 }}>{toastMsg}</span>
          <X size={14} color="var(--text-secondary)" style={{ flexShrink: 0 }} />
        </button>
      )}

      {/* Always mounted even while connecting so Security Vault & Theme stay reachable */}
      <TopDynamicBar
        symbols={market?.symbols ?? []}
        activeSymbol={activeSymbol}
        activeDynamicKey={activeDynamicKey}
        activeSymData={activeSym}
        onSelectSymbol={handleSelectBinanceSymbol}
        onOpenSearch={onOpenSearch}
        mode={market?.mode ?? 'Live'}
        feedStatus={market?.feedStatus}
        onChangeMode={changeMode}
        paused={paused}
        onTogglePause={onTogglePause}
        theme={theme}
        onCycleTheme={onCycleTheme}
        vaultUnlocked={vaultKey !== null}
        onOpenSecurity={onOpenSecurity}
        wsConnected={wsConnected}
        latencyMs={latencyMs}
        compactTicker={showCompactTicker}
        onTapTicker={onTapTicker}
      />

      {!wsConnected && (
        <div className="offline-banner" role="status">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
            <WifiOff size={15} color="var(--ios-amber)" />
            <span>
              {market ? 'Поток переподключается · показаны кэшированные данные' : 'Подключение к QuantPulse…'}
            </span>
          </span>
          <button
            type="button"
            className="pill-btn"
            style={{ minBlockSize: 34, padding: '4px 10px' }}
            onClick={() => forceReconnectRef.current?.()}
          >
            <RefreshCw size={13} />
            <span>Обновить</span>
          </button>
        </div>
      )}

      <MobileAssetRail
        symbols={market?.symbols ?? []}
        activeSymbol={activeSymbol}
        isDynamicActive={activeDynamicKey !== null}
        onSelect={handleSelectBinanceSymbol}
      />

      {/* Scroll sentinel to trigger TopDynamicBar compact ticker morph */}
      <div ref={sentinelRef} style={{ height: 1, marginTop: -12 }} aria-hidden="true" />

      <main ref={mainRef} tabIndex={-1} className="main-stage">
        {!market || !activeSym ? (
          <div className="bento-grid">
            <section className="glass-card col-12" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div className="kicker">Инициализация квантового движка QuantPulse…</div>
              <div className="skeleton-block" style={{ blockSize: 44, inlineSize: '58%' }} />
              <div className="skeleton-block" style={{ blockSize: 220 }} />
            </section>
          </div>
        ) : (
          <>
            {activeTab === 'overview' && (
              <OverviewTab
                sym={activeSym}
                allSymbols={market.symbols}
                widgets={vaultData.widgets}
                crossAsset={market.crossAsset}
                onNavigate={switchTab}
              />
            )}
            {activeTab !== 'overview' && (
              <Suspense fallback={<TabSuspenseFallback />}>
                {activeTab === 'microstructure' && (
                  <MicrostructureTab
                    sym={activeSym}
                    vpinThreshold={vaultData.vpinAlertThreshold}
                  />
                )}
                {activeTab === 'regime' && <QuantRegimeTab sym={activeSym} />}
                {activeTab === 'statarb' && (
                  <CrossRiskTab sym={activeSym} crossAsset={market.crossAsset} />
                )}
                {activeTab === 'widgets' && (
                  <WidgetsStudioTab
                    widgets={vaultData.widgets}
                    onChangeWidgets={updateWidgets}
                    allSymbols={market.symbols}
                    crossAsset={market.crossAsset}
                    activeSymbol={activeSymbol}
                  />
                )}
              </Suspense>
            )}
          </>
        )}
      </main>

      <nav
        className="ios-tab-bar"
        aria-label="Навигация терминала"
        style={{ '--active-tab-idx': activeTabIdx } as React.CSSProperties}
      >
        <div className="tab-dock-indicator" aria-hidden="true" />
        {TAB_ITEMS.map((t) => {
          const Icon = t.icon;
          const isActive = activeTab === t.id;
          return (
            <button
              key={t.id}
              type="button"
              className={`tab-item ${isActive ? 'active' : ''}`}
              aria-current={isActive ? 'page' : undefined}
              onClick={() => switchTab(t.id)}
            >
              <Icon size={18} />
              <span>{t.label}</span>
            </button>
          );
        })}
      </nav>

      {securityMounted && (
        <Suspense fallback={null}>
          <SecurityVaultSheet
            dialogRef={securityDialogRef}
            vaultUnlocked={vaultKey !== null}
            vaultData={vaultData}
            onUnlock={onUnlockVault}
            onLock={onLockVault}
            onUpdateVaultData={updateVaultData}
          />
          <DialogAutoOpener dialogRef={securityDialogRef} pendingRef={securityOpenPendingRef} />
        </Suspense>
      )}

      {searchMounted && (
        <Suspense fallback={null}>
          <AssetSearchSheet
            dialogRef={searchDialogRef}
            activeDynamicKey={activeDynamicKey}
            onSelectInstrument={handleSelectDynamicInstrument}
            onClearDynamic={onClearDynamic}
          />
          <DialogAutoOpener dialogRef={searchDialogRef} pendingRef={searchOpenPendingRef} />
        </Suspense>
      )}
    </div>
  );
};

export const App: React.FC = () => {
  const path = window.location.pathname.replace(/\/+$/, '') || '/';
  if (path === '/widget') {
    return (
      <TerminalErrorBoundary>
        <div className="ambient-mesh" />
        <Suspense fallback={<TabSuspenseFallback />}>
          <StandaloneWidgetView />
        </Suspense>
      </TerminalErrorBoundary>
    );
  }
  return (
    <TerminalErrorBoundary>
      <TerminalApp />
    </TerminalErrorBoundary>
  );
};
