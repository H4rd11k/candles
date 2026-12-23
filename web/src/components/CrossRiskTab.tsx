import React, { useRef, useState } from 'react';
import { GitCompare, ShieldAlert } from 'lucide-react';
import type { CrossAssetMetrics, SymbolAnalytics } from '../types/quant';
import { fmtSigned } from '../utils/format';
import { triggerHaptic } from '../utils/motion';
import { AnimatedNumber, useSlidingPill } from './AnimatedNumber';
import { SpreadZCanvas } from './canvases';

export const CrossRiskTab: React.FC<{
  sym: SymbolAnalytics;
  crossAsset: CrossAssetMetrics;
}> = React.memo(({ sym, crossAsset }) => {
  const [pairIdx, setPairIdx] = useState(0);
  const [focusedCell, setFocusedCell] = useState<{ r: number; c: number } | null>(null);
  const segRef = useRef<HTMLDivElement | null>(null);
  const pill = useSlidingPill(segRef, pairIdx);
  const activePair = crossAsset.pairs[pairIdx] ?? crossAsset.pairs[0];
  const tr = sym.tailRisk;

  const activeSignal =
    activePair && Math.abs(activePair.spreadZScore) >= 2.0
      ? activePair.spreadZScore > 0
        ? 'Шорт спреда'
        : 'Лонг спреда'
      : null;

  return (
    <div className="bento-grid">
      {/* StatArb Cointegration Pair Card */}
      <section className="glass-card col-8">
        <div className="card-header">
          <div className="card-title-group">
            <GitCompare size={16} color="var(--ios-cyan)" />
            <h2 className="card-title">Коинтеграция пар (Engle-Granger + OU)</h2>
          </div>

          {activePair && (
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
              <span className={`signal-badge ${activePair.isCointegrated ? 'bull' : 'muted'}`}>
                {activePair.isCointegrated ? 'Коинтегрирована' : 'Нестационарна'}
              </span>
              {activeSignal && <span className="signal-badge warn">{activeSignal}</span>}
            </div>
          )}
        </div>

        {/* Full-width touch-friendly pair switcher with pure GPU scaleX sliding capsule */}
        <div style={{ overflowX: 'auto', marginBottom: 10, scrollbarWidth: 'none' }}>
          <div
            ref={segRef}
            className={`segmented-control full-width ${pill.ready ? 'has-slider' : ''}`}
            role="group"
            aria-label="Выбор пары коинтеграции"
          >
            {pill.ready && (
              <span
                className="segmented-indicator"
                aria-hidden="true"
                style={{
                  transform: `translate3d(${pill.left}px, 0, 0) scaleX(${pill.width})`,
                }}
              />
            )}
            {crossAsset.pairs.map((p, i) => (
              <button
                key={p.pairName}
                type="button"
                className={`segmented-btn ${i === pairIdx ? 'active' : ''}`}
                aria-pressed={i === pairIdx}
                onClick={() => {
                  triggerHaptic('selection');
                  setPairIdx(i);
                }}
              >
                {p.pairName}
              </button>
            ))}
          </div>
        </div>

        {activePair && (
          <>
            <SpreadZCanvas pairKey={activePair.pairName} zHistory={activePair.zHistory} />
            <div className="metric-row-4" style={{ marginTop: 10 }}>
              <div className={`metric-tile ${Math.abs(activePair.spreadZScore) >= 2.0 ? 'tone-warn' : ''}`}>
                <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Z-Score спреда</div>
                <div
                  style={{
                    fontSize: 17,
                    fontWeight: 800,
                    marginTop: 2,
                    color: Math.abs(activePair.spreadZScore) >= 2.0 ? 'var(--ios-amber)' : 'var(--text-primary)',
                  }}
                >
                  <AnimatedNumber
                    value={activePair.spreadZScore}
                    format={(v) => `${fmtSigned(v, 2)}σ`}
                    resetKey={activePair.pairName}
                  />
                </div>
              </div>
              <div className={`metric-tile ${activePair.isCointegrated ? 'tone-bull' : ''}`}>
                <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>ADF t-стат.</div>
                <div
                  style={{
                    fontSize: 17,
                    fontWeight: 800,
                    marginTop: 2,
                    color: activePair.isCointegrated ? 'var(--ios-green)' : 'var(--text-primary)',
                  }}
                >
                  <AnimatedNumber
                    value={activePair.adfTStat}
                    format={(v) => v.toFixed(2)}
                    resetKey={activePair.pairName}
                  />
                </div>
              </div>
              <div className="metric-tile">
                <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>OU Полураспад</div>
                <div style={{ fontSize: 17, fontWeight: 800, marginTop: 2 }}>
                  <AnimatedNumber
                    value={activePair.ouHalfLifeBars}
                    format={(v) => `${v.toFixed(1)} бар`}
                    resetKey={activePair.pairName}
                  />
                </div>
              </div>
              <div className="metric-tile">
                <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Хедж-β</div>
                <div style={{ fontSize: 17, fontWeight: 800, marginTop: 2 }}>
                  <AnimatedNumber
                    value={activePair.hedgeRatioBeta}
                    format={(v) => v.toFixed(3)}
                    resetKey={activePair.pairName}
                  />
                </div>
              </div>
            </div>
          </>
        )}
      </section>

      {/* Tail Risk Card (Now surfacing Skewness & Excess Kurtosis + Safe Exposure Bar!) */}
      <section className="glass-card col-4">
        <div className="card-header">
          <div className="card-title-group">
            <ShieldAlert size={16} color="var(--ios-amber)" />
            <h2 className="card-title">Хвостовой риск ({sym.symbol.replace('USDT', '')})</h2>
          </div>
        </div>

        <div className="metric-row-2" style={{ marginBottom: 10 }}>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>CF VaR 95% (1ч)</div>
            <div style={{ fontSize: 17, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={tr.var95Pct} format={(v) => `${v.toFixed(2)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>CF VaR 99% (1ч)</div>
            <div style={{ fontSize: 17, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={tr.var99Pct} format={(v) => `${v.toFixed(2)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile tone-bear">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>CVaR 99% (ES)</div>
            <div style={{ fontSize: 17, fontWeight: 800, color: 'var(--ios-red)', marginTop: 2 }}>
              <AnimatedNumber value={tr.cvar99Pct} format={(v) => `${v.toFixed(2)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile tone-bull">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Макс. экспозиция</div>
            <div style={{ fontSize: 17, fontWeight: 800, color: 'var(--ios-green)', marginTop: 2 }}>
              <AnimatedNumber value={tr.maxSafeExposurePct} format={(v) => `${v.toFixed(0)}%`} resetKey={sym.symbol} />
            </div>
          </div>
        </div>

        {/* Visual Risk Budget Fill Bar */}
        <div style={{ marginBottom: 12 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)', marginBottom: 4 }}>
            <span>Безопасный лимит позиции</span>
            <strong className="tabular" style={{ color: 'var(--ios-green)' }}>
              {tr.maxSafeExposurePct.toFixed(0)}%
            </strong>
          </div>
          <div className="bar-track" style={{ height: 7 }}>
            <div
              className="hmm-bar-fill"
              style={{
                transform: `scaleX(${Math.max(0.05, Math.min(1, tr.maxSafeExposurePct / 100))})`,
                background: 'var(--ios-green)',
              }}
            />
          </div>
        </div>

        {/* Distribution Moments (Cornish-Fisher Inputs) */}
        <div className="metric-row-2">
          <div className="metric-tile" style={{ padding: '8px 10px' }}>
            <div className="kicker">Асимметрия (Skew)</div>
            <div className="tabular" style={{ fontSize: 14, fontWeight: 700, marginTop: 2 }}>
              {fmtSigned(tr.skewness, 2)}
            </div>
          </div>
          <div className="metric-tile" style={{ padding: '8px 10px' }}>
            <div className="kicker">Эксцесс (Kurt)</div>
            <div className="tabular" style={{ fontSize: 14, fontWeight: 700, marginTop: 2 }}>
              {fmtSigned(tr.excessKurtosis, 2)}
            </div>
          </div>
        </div>
      </section>

      {/* Interactive 4x4 Correlation Matrix */}
      <section className="glass-card col-12">
        <div className="card-header">
          <h2 className="card-title">Матрица корреляций доходностей (4×4)</h2>
          <span style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
            Нажмите на ячейку для подсветки пары
          </span>
        </div>

        <div style={{ overflowX: 'auto' }}>
          <table
            style={{
              width: '100%',
              minInlineSize: 310,
              tableLayout: 'fixed',
              borderCollapse: 'separate',
              borderSpacing: '6px',
              fontSize: 13,
            }}
            className="tabular"
          >
            <caption className="sr-only">Корреляция логарифмических доходностей активов</caption>
            <thead>
              <tr>
                <th scope="col" style={{ textAlign: 'left', padding: '6px 8px', color: 'var(--text-secondary)' }}>
                  Актив
                </th>
                {crossAsset.correlationSymbols.map((s, cIdx) => (
                  <th
                    key={s}
                    scope="col"
                    className={focusedCell?.c === cIdx ? 'corr-head-focus' : ''}
                    style={{ textAlign: 'center', padding: '6px 8px', color: 'var(--text-secondary)' }}
                  >
                    {s}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {crossAsset.correlationMatrix.map((row, i) => (
                <tr key={crossAsset.correlationSymbols[i]}>
                  <th
                    scope="row"
                    className={focusedCell?.r === i ? 'corr-head-focus' : ''}
                    style={{ textAlign: 'left', padding: '8px', fontWeight: 700 }}
                  >
                    {crossAsset.correlationSymbols[i]}
                  </th>
                  {row.map((val, j) => {
                    const intensity = Math.min(0.46, Math.abs(val) * 0.44);
                    const bg =
                      i === j
                        ? 'var(--surface-well)'
                        : val >= 0
                        ? `color-mix(in srgb, var(--ios-blue) ${Math.round(intensity * 100)}%, var(--surface-well))`
                        : `color-mix(in srgb, var(--ios-red) ${Math.round(intensity * 100)}%, var(--surface-well))`;
                    const isFocused = focusedCell?.r === i && focusedCell?.c === j;
                    return (
                      <td
                        key={j}
                        className={`corr-cell ${isFocused ? 'is-focus' : ''}`}
                        style={{
                          background: bg,
                          fontWeight: i === j ? 600 : 700,
                        }}
                        onClick={() => {
                          triggerHaptic('selection');
                          setFocusedCell((cur) => (cur?.r === i && cur?.c === j ? null : { r: i, c: j }));
                        }}
                      >
                        {val.toFixed(2)}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
});
