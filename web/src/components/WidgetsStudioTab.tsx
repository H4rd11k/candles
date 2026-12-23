import React, { useEffect, useRef, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  ChevronDown,
  Copy,
  Download,
  ExternalLink,
  Plus,
  Shield,
  Smartphone,
  Terminal,
  Trash2,
  Wifi,
} from 'lucide-react';
import type {
  CrossAssetMetrics,
  HomeWidgetConfig,
  NetworkInfo,
  SymbolAnalytics,
  SymbolCode,
  WidgetKind,
  WidgetSize,
} from '../types/quant';
import { fmtSigned, fmtUsd, SIZE_LABEL_RU } from '../utils/format';
import { runDirectionalViewTransition, triggerHaptic } from '../utils/motion';
import {
  copyToClipboardSafe,
  subscribeInstallPrompt,
  triggerPwaInstall,
  type BeforeInstallPromptEvent,
} from '../utils/pwa';
import { AnimatedNumber, useSlidingPill } from './AnimatedNumber';

interface Props {
  widgets: HomeWidgetConfig[];
  onChangeWidgets: (next: HomeWidgetConfig[]) => void;
  allSymbols: SymbolAnalytics[];
  crossAsset: CrossAssetMetrics;
  activeSymbol: SymbolCode;
}

const SYM_OPTIONS: SymbolCode[] = ['BTCUSDT', 'ETHUSDT', 'SOLUSDT', 'BNBUSDT'];
const SIZE_OPTIONS: { value: WidgetSize; label: string }[] = [
  { value: 'small', label: '2×2' },
  { value: 'medium', label: '4×2' },
  { value: 'large', label: '4×4' },
];
const KIND_OPTIONS: { value: WidgetKind; label: string }[] = [
  { value: 'price', label: 'Цена + GARCH' },
  { value: 'vpin', label: 'VPIN + OBI' },
  { value: 'regime', label: 'HMM + Hurst' },
  { value: 'risk', label: 'Риск CVaR' },
  { value: 'statarb', label: 'СтатАрб Z' },
];

function safeVtName(prefix: string, id: string): string {
  return `${prefix}-${id.replace(/[^a-zA-Z0-9_-]/g, '')}`;
}

export const WidgetsStudioTab: React.FC<Props> = React.memo(({
  widgets,
  onChangeWidgets,
  allSymbols,
  crossAsset,
  activeSymbol,
}) => {
  const [newKind, setNewKind] = useState<WidgetKind>('regime');
  const [newSymbol, setNewSymbol] = useState<SymbolCode>(activeSymbol);
  const [newSize, setNewSize] = useState<WidgetSize>('medium');
  const [platformTab, setPlatformTab] = useState<'android' | 'ios'>('android');
  const [copyMsg, setCopyMsg] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [installPrompt, setInstallPrompt] = useState<BeforeInstallPromptEvent | null>(null);
  const [isInstalled, setIsInstalled] = useState(false);
  const [netInfo, setNetInfo] = useState<NetworkInfo | null>(null);

  const rootRef = useRef<HTMLDivElement | null>(null);
  const platformSegRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | undefined>(undefined);
  const platformPill = useSlidingPill(platformSegRef, platformTab);

  useEffect(() => {
    setNewSymbol(activeSymbol);
  }, [activeSymbol]);

  useEffect(() => {
    const unsub = subscribeInstallPrompt((prompt, installed) => {
      setInstallPrompt(prompt);
      setIsInstalled(installed);
    });
    fetch('/api/v1/network/info')
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        if (d) setNetInfo(d);
      })
      .catch(() => {});
    return () => {
      unsub();
      if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
    };
  }, []);

  function withWidgetMorph(mutate: () => void) {
    const root = rootRef.current;
    const nodes = root ? Array.from(root.querySelectorAll<HTMLElement>('[data-vt]')) : [];
    for (const el of nodes) {
      el.style.viewTransitionName = el.dataset.vt ?? '';
    }
    const clearNames = () => {
      const current = rootRef.current
        ? Array.from(rootRef.current.querySelectorAll<HTMLElement>('[data-vt]'))
        : nodes;
      for (const el of current) {
        el.style.viewTransitionName = '';
      }
    };
    runDirectionalViewTransition('morph', mutate, clearNames);
  }

  function addWidget() {
    triggerHaptic('light');
    const id = `w-${Date.now()}`;
    withWidgetMorph(() => {
      onChangeWidgets([...widgets, { id, kind: newKind, symbol: newSymbol, size: newSize }]);
    });
  }

  function removeWidget(id: string) {
    triggerHaptic('light');
    withWidgetMorph(() => {
      onChangeWidgets(widgets.filter((w) => w.id !== id));
    });
  }

  function moveWidget(idx: number, dir: -1 | 1) {
    const target = idx + dir;
    if (target < 0 || target >= widgets.length) return;
    triggerHaptic('selection');
    const next = [...widgets];
    [next[idx], next[target]] = [next[target], next[idx]];
    withWidgetMorph(() => {
      onChangeWidgets(next);
    });
  }

  async function copyText(text: string, okMsg: string, key?: string) {
    const ok = await copyToClipboardSafe(text);
    if (ok) {
      triggerHaptic('light');
      setCopyMsg(okMsg);
      if (key) {
        setCopiedId(key);
        if (copyTimerRef.current) window.clearTimeout(copyTimerRef.current);
        copyTimerRef.current = window.setTimeout(
          () => setCopiedId((cur) => (cur === key ? null : cur)),
          2000
        );
      }
    } else {
      setCopyMsg('Буфер недоступен — скачайте файл кнопкой рядом');
    }
  }

  async function copyKwgt() {
    try {
      const res = await fetch(`/api/v1/widget/${newSymbol}/kwgt.txt`);
      if (!res.ok) throw new Error('HTTP error');
      const txt = await res.text();
      await copyText(txt, `Формулы Android KWGT для ${newSymbol} скопированы!`);
    } catch {
      setCopyMsg('Не удалось загрузить формулы KWGT с сервера');
    }
  }

  async function copyScriptable() {
    try {
      const res = await fetch(`/api/v1/widget/${newSymbol}/scriptable.js`);
      if (!res.ok) throw new Error('HTTP error');
      const txt = await res.text();
      await copyText(txt, `Скрипт iOS Scriptable для ${newSymbol} скопирован!`);
    } catch {
      setCopyMsg('Не удалось загрузить скрипт Scriptable с сервера');
    }
  }

  return (
    <div ref={rootRef} className="bento-grid">
      {/* Customizer */}
      <section className="glass-card col-6">
        <div className="card-header">
          <div className="card-title-group">
            <Smartphone size={16} color="var(--ios-blue)" />
            <h2 className="card-title">Конструктор виджетов экрана «Домой»</h2>
          </div>
        </div>

        {/* Tactile Chip Builder */}
        <div style={{ display: 'flex', flexDirection: 'column', gap: 10, marginBottom: 14 }}>
          <div>
            <div className="kicker" style={{ marginBottom: 6 }}>Актив</div>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
              {SYM_OPTIONS.map((sym) => (
                <button
                  key={sym}
                  type="button"
                  className={`pill-btn ${newSymbol === sym ? 'primary' : ''}`}
                  onClick={() => {
                    triggerHaptic('selection');
                    setNewSymbol(sym);
                  }}
                >
                  {sym.replace('USDT', '')}
                </button>
              ))}
            </div>
          </div>

          <div>
            <div className="kicker" style={{ marginBottom: 6 }}>Метрика виджета</div>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
              {KIND_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  className={`pill-btn ${newKind === opt.value ? 'primary' : ''}`}
                  onClick={() => {
                    triggerHaptic('selection');
                    setNewKind(opt.value);
                  }}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>

          <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <div style={{ display: 'flex', gap: 6 }}>
              {SIZE_OPTIONS.map((sz) => (
                <button
                  key={sz.value}
                  type="button"
                  className={`pill-btn ${newSize === sz.value ? 'primary' : ''}`}
                  onClick={() => {
                    triggerHaptic('selection');
                    setNewSize(sz.value);
                  }}
                >
                  {sz.label}
                </button>
              ))}
            </div>

            <button type="button" className="pill-btn primary" onClick={addWidget}>
              <Plus size={15} />
              <span>Добавить виджет</span>
            </button>
          </div>
        </div>

        {/* Active Widgets List (40px+ touch targets, Trash separated to avoid mis-taps!) */}
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          {widgets.map((w, idx) => (
            <div
              key={w.id}
              data-vt={safeVtName('wrow', w.id)}
              className="metric-tile"
              style={{
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                padding: '9px 12px',
                fontSize: 13,
              }}
            >
              <span>
                <strong>{w.symbol.replace('USDT', '')}</strong> · {w.kind.toUpperCase()}{' '}
                <span style={{ color: 'var(--text-secondary)', fontSize: 11.5 }}>
                  ({SIZE_LABEL_RU[w.size]})
                </span>
              </span>

              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  type="button"
                  className="pill-btn icon-only"
                  disabled={idx === 0}
                  onClick={() => moveWidget(idx, -1)}
                  aria-label="Переместить виджет вверх"
                >
                  <ArrowUp size={15} />
                </button>
                <button
                  type="button"
                  className="pill-btn icon-only"
                  disabled={idx === widgets.length - 1}
                  onClick={() => moveWidget(idx, 1)}
                  aria-label="Переместить виджет вниз"
                >
                  <ArrowDown size={15} />
                </button>
                <a
                  href={`/widget?symbol=${w.symbol}&kind=${w.kind}&size=${w.size}`}
                  target="_blank"
                  rel="noreferrer"
                  className="pill-btn icon-only"
                  aria-label={`Открыть отдельный виджет ${w.symbol}`}
                  title="Открыть как отдельный Web-виджет"
                >
                  <ExternalLink size={15} />
                </a>
                <button
                  type="button"
                  className="pill-btn danger icon-only"
                  style={{ marginLeft: 6 }}
                  onClick={() => removeWidget(w.id)}
                  aria-label={`Удалить виджет ${w.symbol}`}
                >
                  <Trash2 size={15} />
                </button>
              </div>
            </div>
          ))}
        </div>
      </section>

      {/* Xiaomi HyperOS 4 & iOS Installation + Theme-Aware Live Preview */}
      <section className="glass-card col-6">
        <div className="card-header">
          <h2 className="card-title">Установка на Xiaomi HyperOS 4 и виджеты</h2>
          <div
            ref={platformSegRef}
            className={`segmented-control ${platformPill.ready ? 'has-slider' : ''}`}
          >
            {platformPill.ready && (
              <span
                className="segmented-indicator"
                aria-hidden="true"
                style={{
                  transform: `translate3d(${platformPill.left}px, 0, 0) scaleX(${platformPill.width})`,
                }}
              />
            )}
            <button
              type="button"
              className={`segmented-btn ${platformTab === 'android' ? 'active' : ''}`}
              onClick={() => {
                triggerHaptic('selection');
                setPlatformTab('android');
                setCopyMsg(null);
              }}
            >
              Xiaomi / Android
            </button>
            <button
              type="button"
              className={`segmented-btn ${platformTab === 'ios' ? 'active' : ''}`}
              onClick={() => {
                triggerHaptic('selection');
                setPlatformTab('ios');
                setCopyMsg(null);
              }}
            >
              iPhone
            </button>
          </div>
        </div>

        {/* Theme-Aware Soft Light Glass Home Screen Preview (Zero nested backdrop-filter!) */}
        <div className="phone-preview-stage">
          <div className="kicker" style={{ marginBottom: 8 }}>
            Превью рабочего стола ({platformTab === 'android' ? 'HyperOS 4' : 'iPhone'})
          </div>
          <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 10 }}>
            {widgets.slice(0, 6).map((w) => {
              const s = allSymbols.find((x) => x.symbol === w.symbol) ?? allSymbols[0];
              const isLarge = w.size === 'large';
              return (
                <div
                  key={w.id}
                  data-vt={safeVtName('wprev', w.id)}
                  className="phone-preview-tile"
                  style={{
                    gridColumn: w.size === 'small' ? 'span 1' : 'span 2',
                    minBlockSize: isLarge ? 132 : 84,
                  }}
                >
                  <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 10.5, color: 'var(--text-secondary)', fontWeight: 700 }}>
                    <span>QUANTPULSE · {s?.symbol.replace('USDT', '')}</span>
                    <span>{SIZE_LABEL_RU[w.size]}</span>
                  </div>
                  <div className="tabular" style={{ fontSize: isLarge ? 24 : 19, fontWeight: 800, marginTop: 4 }}>
                    {w.kind === 'price' && (
                      <AnimatedNumber value={s?.price ?? 0} format={(v) => fmtUsd(v, (s?.price ?? 0) > 100 ? 1 : 3)} resetKey={w.id} />
                    )}
                    {w.kind === 'vpin' && (
                      <AnimatedNumber
                        value={(s?.orderflow.vpin ?? 0) * 100}
                        format={(v) => `VPIN ${v.toFixed(1)}%`}
                        resetKey={w.id}
                      />
                    )}
                    {w.kind === 'regime' && (
                      <AnimatedNumber
                        value={s?.regime.hurstRs ?? 0.5}
                        format={(v) => `Hurst ${v.toFixed(2)}`}
                        resetKey={w.id}
                      />
                    )}
                    {w.kind === 'risk' && (
                      <AnimatedNumber
                        value={s?.tailRisk.cvar99Pct ?? 0}
                        format={(v) => `CVaR ${v.toFixed(2)}%`}
                        resetKey={w.id}
                      />
                    )}
                    {w.kind === 'statarb' && (
                      <AnimatedNumber
                        value={crossAsset.pairs[0]?.spreadZScore ?? 0}
                        format={(v) => `Z ${fmtSigned(v, 2)}σ`}
                        resetKey={w.id}
                      />
                    )}
                  </div>
                  <div style={{ fontSize: 11, color: 'var(--ios-cyan)', fontWeight: 600, marginTop: 4 }}>
                    {w.kind === 'price' && `GARCH 1σ: ${(s?.regime.garchSigmaPct ?? 0).toFixed(1)}% · 24ч ${fmtSigned(s?.change24hPct ?? 0, 1)}%`}
                    {w.kind === 'vpin' && `OBI L20: ${fmtSigned((s?.orderbook.obiL20 ?? 0) * 100, 1)}%`}
                    {w.kind === 'regime' && s?.regimeLabel}
                    {w.kind === 'risk' && `Макс. риск: ${(s?.tailRisk.maxSafeExposurePct ?? 0).toFixed(0)}%`}
                    {w.kind === 'statarb' && `ETH/BTC ADF: ${(crossAsset.pairs[0]?.adfTStat ?? 0).toFixed(2)}`}
                  </div>
                  {isLarge && s && (
                    <div
                      className="tabular"
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        marginTop: 8,
                        paddingTop: 8,
                        borderTop: '1px solid var(--hairline-border)',
                        fontSize: 11,
                        color: 'var(--text-secondary)',
                      }}
                    >
                      <span>Стресс {s.stressIndex.toFixed(0)}/100</span>
                      <span>Давление {fmtSigned(s.directionalPressure, 0)}</span>
                      <span>VPIN {(s.orderflow.vpin * 100).toFixed(0)}%</span>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>

        {platformTab === 'android' ? (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            {installPrompt && !isInstalled && (
              <button
                type="button"
                className="pill-btn primary"
                onClick={() => void triggerPwaInstall()}
                style={{ alignSelf: 'flex-start' }}
              >
                <Download size={15} />
                <span>Установить QuantPulse на Xiaomi (PWA)</span>
              </button>
            )}

            {isInstalled && (
              <div className="signal-badge bull" style={{ alignSelf: 'flex-start' }}>
                QuantPulse установлен в автономном режиме PWA
              </div>
            )}

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
              <button type="button" className="pill-btn primary" onClick={copyKwgt}>
                <Copy size={14} />
                <span>Копировать Android KWGT ({newSymbol.replace('USDT', '')})</span>
              </button>
              <a
                href={`/api/v1/widget/${newSymbol}/kwgt.txt`}
                download={`quantpulse-kwgt-${newSymbol}.txt`}
                className="pill-btn"
              >
                <Download size={14} />
                <span>Скачать KWGT</span>
              </a>
            </div>

            {/* Collapsible Xiaomi HyperOS 4 Setup Guide */}
            <details className="accordion-panel">
              <summary>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                  <Shield size={14} color="var(--ios-green)" />
                  <span>Инструкция установки на Xiaomi HyperOS 4 (HTTPS / USB / LAN)</span>
                </span>
                <ChevronDown size={15} color="var(--text-secondary)" />
              </summary>
              <div className="accordion-body" style={{ fontSize: 12, lineHeight: 1.5 }}>
                <div className="metric-tile tone-bull">
                  <div style={{ fontWeight: 700, marginBottom: 4 }}>
                    1. Лучший боевой способ: HTTPS (Tailscale Serve / Caddy)
                  </div>
                  <div>
                    Пробросьте порт <code>8787</code> через <code>tailscale serve 8787</code> и откройте домен{' '}
                    <code>https://&lt;host&gt;.ts.net</code> в <strong>Google Chrome</strong> на Xiaomi → меню ⋮ →{' '}
                    <em>«Установить приложение»</em>. Работает PWA, 5G, AES-сейф и отпечаток (Passkey).
                  </div>
                </div>

                <div className="metric-tile">
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 700, marginBottom: 4 }}>
                    <Terminal size={14} color="var(--ios-cyan)" />
                    <span>2. Отладка по USB (adb reverse)</span>
                  </div>
                  <div>
                    На ПК: <code>{netInfo?.adbReverseCmd ?? 'adb reverse tcp:8787 tcp:8787'}</code>, затем откройте{' '}
                    <strong>http://localhost:8787</strong> в Chrome.
                  </div>
                  <button
                    type="button"
                    className="pill-btn"
                    style={{ marginTop: 8 }}
                    onClick={() =>
                      copyText(
                        netInfo?.adbReverseCmd ?? 'adb reverse tcp:8787 tcp:8787',
                        'Команда adb reverse скопирована!',
                        'adb'
                      )
                    }
                  >
                    <Copy size={13} />
                    <span>{copiedId === 'adb' ? 'Скопировано ✓' : 'Копировать adb reverse'}</span>
                  </button>
                </div>

                {netInfo?.lanUrl && (
                  <div className="metric-tile">
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 700, marginBottom: 4 }}>
                      <Wifi size={14} color="var(--ios-amber)" />
                      <span>3. Локальный Wi-Fi (только графики)</span>
                    </div>
                    <div>
                      <code>{netInfo.lanUrl}</code> — потоки и графики работают сразу; для Passkey/AES-сейфа нужен HTTPS (#1).
                    </div>
                    <button
                      type="button"
                      className="pill-btn"
                      style={{ marginTop: 8 }}
                      onClick={() =>
                        copyText(netInfo.lanUrl!, `LAN-адрес ${netInfo.lanUrl} скопирован!`, 'lan')
                      }
                    >
                      <Copy size={13} />
                      <span>{copiedId === 'lan' ? 'Скопировано ✓' : `Копировать ${netInfo.lanUrl}`}</span>
                    </button>
                  </div>
                )}

                <div style={{ color: 'var(--text-secondary)', fontSize: 11.5 }}>
                  <strong>Совет HyperOS 4:</strong> если иконка PWA не появилась на рабочем столе, откройте{' '}
                  <em>Настройки → Приложения → Chrome → Другие разрешения → Ярлыки на рабочем столе (Разрешить)</em> и
                  в разделе <em>Контроль активности</em> выберите <em>«Нет ограничений»</em>.
                </div>
              </div>
            </details>
          </div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
              <button type="button" className="pill-btn primary" onClick={copyScriptable}>
                <Copy size={14} />
                <span>Копировать iOS Scriptable ({newSymbol.replace('USDT', '')})</span>
              </button>
              <a
                href={`/api/v1/widget/${newSymbol}/scriptable.js`}
                download={`quantpulse-${newSymbol}.js`}
                className="pill-btn"
              >
                <Download size={14} />
                <span>Скачать .js виджет</span>
              </a>
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.45 }}>
              <strong>iPhone:</strong> нажмите <em>Поделиться → На экран «Домой»</em> для установки PWA, либо
              вставьте скопированный скрипт в <strong>Scriptable</strong>.
            </div>
          </div>
        )}

        {copyMsg && (
          <div
            className="alert-pill-card"
            role="status"
            style={{
              marginTop: 10,
              color: 'var(--ios-green)',
              fontWeight: 600,
              background: 'color-mix(in srgb, var(--ios-green) 11%, var(--surface-well))',
              borderColor: 'color-mix(in srgb, var(--ios-green) 28%, transparent)',
            }}
          >
            {copyMsg}
          </div>
        )}
      </section>
    </div>
  );
});
