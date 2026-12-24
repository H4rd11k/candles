import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Activity, AlertTriangle, ArrowUpRight, HelpCircle } from 'lucide-react';
import type {
  CrossAssetMetrics,
  HomeWidgetConfig,
  SymbolAnalytics,
  SymbolCode,
  TabId,
  WidgetKind,
} from '../types/quant';
import { fmtPrice, fmtSigned, priceDecimals, shortSymbolName, SIZE_LABEL_RU } from '../utils/format';
import { triggerHaptic } from '../utils/motion';
import { AnimatedNumber, SlotNumber } from './AnimatedNumber';
import { PriceConeCanvas } from './canvases';
import { DecisionPaperPanel } from './DecisionPaperPanel';

interface Props {
  sym: SymbolAnalytics;
  allSymbols: SymbolAnalytics[];
  widgets: HomeWidgetConfig[];
  crossAsset: CrossAssetMetrics;
  onNavigate: (tab: TabId, symbol?: SymbolCode) => void;
}

const KIND_TO_TAB: Record<WidgetKind, TabId> = {
  price: 'overview',
  vpin: 'microstructure',
  regime: 'regime',
  risk: 'statarb',
  statarb: 'statarb',
};

const fmtSigned1 = (v: number) => fmtSigned(v, 1);
const fmtFixed1 = (v: number) => v.toFixed(1);
const fmtVpin = (v: number) => `VPIN ${v.toFixed(1)}%`;
const fmtHurst = (v: number) => `Hurst ${v.toFixed(2)}`;
const fmtCvar = (v: number) => `CVaR ${v.toFixed(2)}%`;
const fmtStatArbZ = (v: number) => `Z ${fmtSigned(v, 2)}σ`;

export const OverviewTab: React.FC<Props> = React.memo(({
  sym,
  allSymbols,
  widgets,
  crossAsset,
  onNavigate,
}) => {
  const [showVwap, setShowVwap] = useState(true);
  const helpBtnRef = useRef<HTMLButtonElement | null>(null);
  const helpPopoverRef = useRef<HTMLDivElement | null>(null);

  // Anchor positioning fallback when CSS `position-area` is not natively supported (Modern Web Guidance)
  useEffect(() => {
    const pop = helpPopoverRef.current;
    const btn = helpBtnRef.current;
    if (!pop || !btn) return;
    if (window.CSS?.supports?.('position-area: bottom')) return;

    const onBeforeToggle = (ev: Event) => {
      const toggleEv = ev as Event & { newState?: string };
      if (toggleEv.newState !== 'open') return;
      const r = btn.getBoundingClientRect();
      pop.style.position = 'fixed';
      pop.style.margin = '0';
      pop.style.top = `${Math.min(window.innerHeight - 150, r.bottom + 8)}px`;
      pop.style.left = `${Math.max(12, Math.min(window.innerWidth - 300, r.right - 290))}px`;
    };
    pop.addEventListener('beforetoggle', onBeforeToggle);
    return () => pop.removeEventListener('beforetoggle', onBeforeToggle);
  }, []);

  const pressureColor =
    sym.directionalPressure > 15
      ? 'var(--ios-green)'
      : sym.directionalPressure < -15
      ? 'var(--ios-red)'
      : 'var(--ios-amber)';

  const stressColor =
    sym.stressIndex > 65
      ? 'var(--ios-red)'
      : sym.stressIndex > 35
      ? 'var(--ios-amber)'
      : 'var(--ios-green)';

  const regimeBadgeClass =
    sym.regime.hmmState === 'DirectionalTrend'
      ? 'signal-badge bull'
      : sym.regime.hmmState === 'HighVolPanic'
      ? 'signal-badge bear'
      : 'signal-badge';

  const priceDigits = priceDecimals(sym.price, sym.pricePrecision);
  const fmtPriceWithDigits = useCallback((v: number) => fmtPrice(v, priceDigits), [priceDigits]);
  const onToggleVwap = useCallback(() => {
    triggerHaptic('selection');
    setShowVwap((v) => !v);
  }, []);
  const onNavigateWidgets = useCallback(() => onNavigate('widgets'), [onNavigate]);
  const pressureScale = Math.max(-1, Math.min(1, sym.directionalPressure / 100));
  const stressScale = Math.max(0.02, Math.min(1, sym.stressIndex / 100));

  return (
    <div className="bento-grid">
      {/* L2 Hero Focal Card */}
      <section className="glass-card hero-card col-12">
        <div
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            justifyContent: 'space-between',
            alignItems: 'flex-start',
            gap: 16,
          }}
        >
          <div style={{ flex: '1 1 280px', minInlineSize: 0 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 7, marginBottom: 8 }}>
              <span className="kicker">
                {sym.symbol} · {sym.venueLabel ?? 'СПОТ + ФЬЮЧЕРСЫ'}
              </span>
              {sym.venueLabel && (
                <span
                  style={{
                    fontSize: 10,
                    fontWeight: 800,
                    padding: '2px 8px',
                    borderRadius: 999,
                    background: 'rgba(10, 132, 255, 0.16)',
                    color: 'var(--ios-cyan)',
                    letterSpacing: '0.03em',
                  }}
                >
                  {sym.venueLabel}
                </span>
              )}
              <span className={regimeBadgeClass}>{sym.regimeLabel}</span>
            </div>

            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'baseline', gap: 10 }}>
              <div style={{ fontSize: 'var(--fs-hero)', fontWeight: 800, letterSpacing: '-0.035em' }}>
                <SlotNumber
                  value={sym.price}
                  format={fmtPriceWithDigits}
                  resetKey={sym.symbol}
                />
              </div>
              <span className={`signal-badge tabular ${sym.change24hPct >= 0 ? 'bull' : 'bear'}`}>
                {fmtSigned(sym.change24hPct, 2)}% (24ч)
              </span>
            </div>

            <div className="telemetry-strip tabular">
              <span className="telemetry-chip">
                <span>Micro</span>
                <strong>
                  <AnimatedNumber
                    value={sym.orderbook.microprice}
                    format={fmtPriceWithDigits}
                    resetKey={sym.symbol}
                  />
                </strong>
                <span style={{ color: sym.orderbook.micropriceSkewBps >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                  {fmtSigned(sym.orderbook.micropriceSkewBps, 1)}bp
                </span>
              </span>
              <span className="telemetry-chip">
                <span>VWAP</span>
                <strong>
                  <AnimatedNumber
                    value={sym.regime.vwap}
                    format={fmtPriceWithDigits}
                    resetKey={sym.symbol}
                  />
                </strong>
                <span>z={fmtSigned(sym.regime.vwapZScore, 1)}</span>
              </span>
              <span className="telemetry-chip">
                <span>Базис</span>
                <strong style={{ color: sym.derivatives.basisBps >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                  {fmtSigned(sym.derivatives.basisBps, 1)} bps
                </strong>
              </span>
            </div>
          </div>

          {/* Dual KPI Visual Gauges */}
          <div className="metric-row-2" style={{ flex: '1 1 260px', maxInlineSize: 420 }}>
            <div className="metric-tile">
              <div className="kicker">Давление потока</div>
              <div
                style={{
                  fontSize: 'var(--fs-kpi-lg)',
                  fontWeight: 800,
                  color: pressureColor,
                  margin: '4px 0 6px',
                  transition: 'color 240ms ease',
                }}
              >
                <AnimatedNumber
                  value={sym.directionalPressure}
                  format={fmtSigned1}
                  resetKey={sym.symbol}
                />
              </div>
              <div className="bar-track">
                <div className="bar-zero-axis" />
                <div
                  className="xai-bar-fill"
                  style={{
                    transform: `scaleX(${pressureScale})`,
                    backgroundColor: pressureColor,
                  }}
                />
              </div>
              <div style={{ fontSize: 10.5, color: 'var(--text-secondary)', marginTop: 4 }}>
                -100 … +100
              </div>
            </div>

            <div className="metric-tile">
              <div className="kicker">Индекс стресса</div>
              <div
                style={{
                  fontSize: 'var(--fs-kpi-lg)',
                  fontWeight: 800,
                  color: stressColor,
                  margin: '4px 0 6px',
                  transition: 'color 240ms ease',
                }}
              >
                <AnimatedNumber
                  value={sym.stressIndex}
                  format={fmtFixed1}
                  resetKey={sym.symbol}
                />
              </div>
              <div className="bar-track">
                <div
                  className="hmm-bar-fill"
                  style={{
                    transform: `scaleX(${stressScale})`,
                    backgroundColor: stressColor,
                  }}
                />
              </div>
              <div style={{ fontSize: 10.5, color: 'var(--text-secondary)', marginTop: 4 }}>
                качество: {sym.confidenceQuality.toFixed(0)}%
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Live Decision Engine (EV_net + Venue Profile + Veto) & Paper Trading Ledger */}
      <DecisionPaperPanel sym={sym} />

      {/* Priority Active Alerts Strip (Surfaced immediately below Hero when triggered!) */}
      {sym.alerts.length > 0 && (
        <section className="glass-card col-12" style={{ padding: 12 }}>
          <div className="priority-alert-strip">
            {sym.alerts.map((a) => {
              const isCrit = a.severity === 'critical';
              return (
                <div
                  key={a.id}
                  className="alert-pill-card"
                  style={{
                    background: isCrit
                      ? 'color-mix(in srgb, var(--ios-red) 13%, var(--surface-well))'
                      : 'color-mix(in srgb, var(--ios-amber) 14%, var(--surface-well))',
                    borderColor: isCrit
                      ? 'color-mix(in srgb, var(--ios-red) 32%, transparent)'
                      : 'color-mix(in srgb, var(--ios-amber) 34%, transparent)',
                  }}
                >
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 6,
                      fontWeight: 700,
                      color: isCrit ? 'var(--ios-red)' : 'var(--ios-amber)',
                    }}
                  >
                    <AlertTriangle size={14} />
                    <span>{a.title}</span>
                  </div>
                  <div style={{ color: 'var(--text-secondary)', marginTop: 2 }}>{a.detail}</div>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {/* Main Candlestick + GARCH Cone + Volume Profile + Session VWAP */}
      <section className="glass-card col-8">
        <div className="card-header">
          <div className="card-title-group">
            <Activity size={16} color="var(--ios-blue)" />
            <h2 className="card-title">Цена & GARCH(1,1)</h2>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            <button
              type="button"
              className={`pill-btn ${showVwap ? 'primary' : ''}`}
              aria-pressed={showVwap}
              onClick={onToggleVwap}
            >
              VWAP
            </button>
            <button
              ref={helpBtnRef}
              type="button"
              className="pill-btn icon-only"
              popoverTarget="garch-help"
              aria-label="Справка по графику"
            >
              <HelpCircle size={15} />
            </button>
          </div>
          <div ref={helpPopoverRef} id="garch-help" popover="auto">
            <strong>Конус GARCH(1,1):</strong> прогнозная область 1σ и 2σ на 20 баров вперёд. Пунктир —
            сессионный VWAP. Справа — профиль объёма, полосы — ориентиры ликвидаций 10x–100x. Проведите пальцем по
            графику для точного просмотра OHLC.
          </div>
        </div>

        <div className="chart-legend">
          <span className="legend-dot">
            <span className="legend-swatch" style={{ background: 'var(--ios-amber)' }} />
            VWAP
          </span>
          <span className="legend-dot">
            <span className="legend-swatch" style={{ background: 'var(--ios-cyan)' }} />
            GARCH 1σ/2σ
          </span>
          <span className="legend-dot">
            <span className="legend-swatch" style={{ background: 'var(--ios-red)', opacity: 0.7 }} />
            Ликвидации
          </span>
          <span className="legend-dot">
            <span className="legend-swatch" style={{ background: 'var(--ios-indigo)' }} />
            POC / VA
          </span>
        </div>

        <PriceConeCanvas
          symbol={sym.symbol}
          candles={sym.candles}
          cone={sym.regime.garchCone}
          liqClusters={sym.derivatives.liqClusters}
          vwapSeries={sym.regime.vwapSeries}
          showVwap={showVwap}
          structure={sym.structure}
        />
      </section>

      {/* Explainable Factor Attribution (GPU-Composited Bipolar Bars + Weights) */}
      <section className="glass-card col-4">
        <div className="card-header">
          <h2 className="card-title">Декомпозиция факторов (XAI)</h2>
          <span className="kicker">Вклад · Вес</span>
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 13 }}>
          {sym.attributions.map((f) => {
            const signedScale = Math.max(-1, Math.min(1, (f.contribution * 1.1) / 50));
            const pos = f.contribution >= 0;
            return (
              <div key={f.name}>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'baseline',
                    gap: 8,
                    fontSize: 12,
                    marginBottom: 5,
                  }}
                >
                  <span style={{ fontWeight: 600 }}>
                    {f.name}{' '}
                    <span className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
                      ({Math.round(f.weight * 100)}%)
                    </span>
                  </span>
                  <span
                    className="tabular"
                    style={{
                      color:
                        Math.abs(f.contribution) < 0.05
                          ? 'var(--text-secondary)'
                          : pos
                          ? 'var(--ios-green)'
                          : 'var(--ios-red)',
                      fontWeight: 700,
                      whiteSpace: 'nowrap',
                    }}
                  >
                    <AnimatedNumber
                      value={f.contribution}
                      format={fmtSigned1}
                      resetKey={sym.symbol}
                    />{' '}
                    <span style={{ fontSize: 10.5, fontWeight: 600, color: 'var(--text-secondary)' }}>
                      z={fmtSigned(f.zScore, 1)}
                    </span>
                  </span>
                </div>
                <div className="bar-track">
                  <div className="bar-zero-axis" />
                  <div
                    className="xai-bar-fill"
                    style={{
                      transform: `scaleX(${signedScale})`,
                      backgroundColor: pos ? 'var(--ios-green)' : 'var(--ios-red)',
                    }}
                  />
                </div>
              </div>
            );
          })}
        </div>

        {sym.alerts.length === 0 && (
          <div
            className="metric-tile"
            style={{ marginTop: 16, fontSize: 12, color: 'var(--text-secondary)' }}
          >
            Критических микроструктурных аномалий не зафиксировано.
          </div>
        )}
      </section>

      {/* Interactive Pinned Home Widgets Strip */}
      <section className="glass-card col-12">
        <div className="card-header" style={{ marginBottom: 10 }}>
          <span className="kicker">Закреплённые мини-виджеты ({widgets.length})</span>
          <button
            type="button"
            className="pill-btn"
            style={{ minBlockSize: 32, padding: '4px 10px', fontSize: 11.5 }}
            onClick={onNavigateWidgets}
          >
            <span>Настроить</span>
            <ArrowUpRight size={13} />
          </button>
        </div>

        <div className="pinned-widgets-grid">
          {widgets.map((w) => {
            const target = allSymbols.find((x) => x.symbol === w.symbol) ?? sym;
            return (
              <button
                key={w.id}
                type="button"
                className="mini-widget-tile"
                onClick={() => onNavigate(KIND_TO_TAB[w.kind], target.symbol as SymbolCode)}
              >
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    width: '100%',
                    fontSize: 11,
                    color: 'var(--text-secondary)',
                  }}
                >
                  <span>
                    {shortSymbolName(target.symbol)} · {w.kind.toUpperCase()}
                  </span>
                  <span className="tabular">{SIZE_LABEL_RU[w.size]}</span>
                </div>
                <div className="tabular" style={{ fontSize: 19, fontWeight: 800, marginTop: 4 }}>
                  {w.kind === 'price' && (
                    <AnimatedNumber
                      value={target.price}
                      format={(v) => fmtPrice(v, target.pricePrecision)}
                      resetKey={w.id}
                    />
                  )}
                  {w.kind === 'vpin' && (
                    <AnimatedNumber
                      value={target.orderflow.vpin * 100}
                      format={fmtVpin}
                      resetKey={w.id}
                    />
                  )}
                  {w.kind === 'regime' && (
                    <AnimatedNumber
                      value={target.regime.hurstRs}
                      format={fmtHurst}
                      resetKey={w.id}
                    />
                  )}
                  {w.kind === 'risk' && (
                    <AnimatedNumber
                      value={target.tailRisk.cvar99Pct}
                      format={fmtCvar}
                      resetKey={w.id}
                    />
                  )}
                  {w.kind === 'statarb' && (
                    <AnimatedNumber
                      value={crossAsset.pairs[0]?.spreadZScore ?? 0}
                      format={fmtStatArbZ}
                      resetKey={w.id}
                    />
                  )}
                </div>
                <div
                  style={{
                    fontSize: 11,
                    color: 'var(--text-secondary)',
                    marginTop: 3,
                    display: 'flex',
                    justifyContent: 'space-between',
                    width: '100%',
                  }}
                >
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {target.regimeLabel}
                  </span>
                  <ArrowUpRight size={13} style={{ flexShrink: 0, opacity: 0.65 }} />
                </div>
              </button>
            );
          })}
        </div>
      </section>
    </div>
  );
});
