import React from 'react';
import { BrainCircuit, Waves } from 'lucide-react';
import type { SymbolAnalytics } from '../types/quant';
import { fmtSigned } from '../utils/format';
import { AnimatedNumber } from './AnimatedNumber';
import { FftSpectrumCanvas } from './canvases';

const QUADRANT_CELLS: {
  id: SymbolAnalytics['derivatives']['quadrant'];
  label: string;
  hint: string;
  tone: 'bull' | 'bear' | 'neutral';
}[] = [
  { id: 'LongBuildUp', label: 'Набор лонгов', hint: 'Цена ↑ · OI ↑', tone: 'bull' },
  { id: 'ShortSqueeze', label: 'Шорт-сквиз', hint: 'Цена ↑ · OI ↓', tone: 'bull' },
  { id: 'ShortBuildUp', label: 'Набор шортов', hint: 'Цена ↓ · OI ↑', tone: 'bear' },
  { id: 'LongLiquidation', label: 'Ликвидации', hint: 'Цена ↓ · OI ↓', tone: 'bear' },
];

export const QuantRegimeTab: React.FC<{ sym: SymbolAnalytics }> = React.memo(({ sym }) => {
  const { regime: r, derivatives: d } = sym;
  const hmmLabels = [
    ['Флэт / Возврат к среднему', r.hmmProbs[0], 'var(--ios-cyan)'],
    ['Направленный тренд', r.hmmProbs[1], 'var(--ios-green)'],
    ['Паника / Высокая вол.', r.hmmProbs[2], 'var(--ios-red)'],
  ] as const;

  const hurstCue = r.hurstRs > 0.55 ? 'Тренд' : r.hurstRs < 0.45 ? 'Возврат' : 'Шум';
  const vrCue = r.varianceRatio5 > 1.08 ? 'Импульс' : r.varianceRatio5 < 0.92 ? 'Откат' : 'Баланс';
  const entCue = r.permutationEntropy < 0.72 ? 'Структура' : 'Хаос';
  const garchPersist = Math.min(0.999, Math.max(0, r.garchAlpha + r.garchBeta));

  const domBadgeClass =
    r.hmmState === 'DirectionalTrend'
      ? 'signal-badge bull'
      : r.hmmState === 'HighVolPanic'
      ? 'signal-badge bear'
      : 'signal-badge';

  return (
    <div className="bento-grid">
      {/* 3-State HMM & Fractal Memory */}
      <section className="glass-card col-6">
        <div className="card-header">
          <div className="card-title-group">
            <BrainCircuit size={16} color="var(--ios-indigo)" />
            <h2 className="card-title">3-State HMM & Фрактальная память</h2>
          </div>
          <span className={domBadgeClass}>{sym.regimeLabel}</span>
        </div>

        {/* Unified 100% Stacked Regime Bar */}
        <div className="hmm-stacked-track" aria-hidden="true">
          <div
            className="hmm-stacked-seg"
            style={{ flexGrow: Math.max(0.02, r.hmmProbs[0]), background: 'var(--ios-cyan)' }}
          />
          <div
            className="hmm-stacked-seg"
            style={{ flexGrow: Math.max(0.02, r.hmmProbs[1]), background: 'var(--ios-green)' }}
          />
          <div
            className="hmm-stacked-seg"
            style={{ flexGrow: Math.max(0.02, r.hmmProbs[2]), background: 'var(--ios-red)' }}
          />
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: 10, marginBottom: 14 }}>
          {hmmLabels.map(([name, prob, color]) => (
            <div key={name}>
              <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12, marginBottom: 4 }}>
                <span style={{ fontWeight: 600 }}>{name}</span>
                <span style={{ fontWeight: 700 }}>
                  <AnimatedNumber
                    value={prob * 100}
                    format={(v) => `${v.toFixed(1)}%`}
                    resetKey={sym.symbol}
                  />
                </span>
              </div>
              <div className="bar-track" style={{ height: 7 }}>
                <div
                  className="hmm-bar-fill"
                  style={{
                    transform: `scaleX(${Math.max(0, Math.min(1, prob))})`,
                    background: color,
                  }}
                />
              </div>
            </div>
          ))}
        </div>

        <div className="metric-row-3">
          <div className="metric-tile">
            <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
              <span>Hurst (R/S)</span>
              <strong style={{ color: 'var(--ios-cyan)' }}>{hurstCue}</strong>
            </div>
            <div style={{ fontSize: 18, fontWeight: 800, marginTop: 3 }}>
              <AnimatedNumber value={r.hurstRs} format={(v) => v.toFixed(3)} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
              <span>VR(5)</span>
              <strong style={{ color: 'var(--ios-indigo)' }}>{vrCue}</strong>
            </div>
            <div style={{ fontSize: 18, fontWeight: 800, marginTop: 3 }}>
              <AnimatedNumber value={r.varianceRatio5} format={(v) => v.toFixed(2)} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
              <span>Энтропия</span>
              <strong style={{ color: r.permutationEntropy < 0.72 ? 'var(--ios-green)' : 'var(--text-secondary)' }}>
                {entCue}
              </strong>
            </div>
            <div style={{ fontSize: 18, fontWeight: 800, marginTop: 3 }}>
              <AnimatedNumber value={r.permutationEntropy} format={(v) => v.toFixed(3)} resetKey={sym.symbol} />
            </div>
          </div>
        </div>
      </section>

      {/* FFT Spectrum & Volatility Estimators */}
      <section className="glass-card col-6">
        <div className="card-header">
          <div className="card-title-group">
            <Waves size={16} color="var(--ios-cyan)" />
            <h2 className="card-title">FFT-спектр циклов и волатильность</h2>
          </div>
          <span className="signal-badge muted tabular">
            α+β {garchPersist.toFixed(2)}
          </span>
        </div>

        <FftSpectrumCanvas symbol={sym.symbol} bins={r.fftBins} />

        <div className="metric-row-4" style={{ marginTop: 10 }}>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Yang-Zhang</div>
            <div style={{ fontSize: 15, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={r.yangZhangVolPct} format={(v) => `${v.toFixed(1)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Garman-Klass</div>
            <div style={{ fontSize: 15, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={r.garmanKlassVolPct} format={(v) => `${v.toFixed(1)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>GARCH(1,1) σ</div>
            <div style={{ fontSize: 15, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={r.garchSigmaPct} format={(v) => `${v.toFixed(1)}%`} resetKey={sym.symbol} />
            </div>
          </div>
          <div className="metric-tile">
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Цикл FFT</div>
            <div style={{ fontSize: 15, fontWeight: 800, marginTop: 2 }}>
              <AnimatedNumber value={r.dominantCycleBars} format={(v) => `${v.toFixed(1)}m`} resetKey={sym.symbol} />
            </div>
          </div>
        </div>
      </section>

      {/* Derivatives & Positioning 2x2 Quadrant Matrix */}
      <section className="glass-card col-12">
        <div className="card-header">
          <h2 className="card-title">Деривативы и позиционирование (Price × OI × CVD)</h2>
          <span className="signal-badge muted">
            {d.quadrant === 'NeutralRotation' ? 'Нейтральная ротация' : QUADRANT_CELLS.find((q) => q.id === d.quadrant)?.label ?? d.quadrant}
          </span>
        </div>

        <div className="bento-grid" style={{ gap: 10 }}>
          <div className="col-6">
            <div className="quadrant-grid">
              {QUADRANT_CELLS.map((cell) => {
                const isActive = d.quadrant === cell.id;
                return (
                  <div
                    key={cell.id}
                    className={`quadrant-cell ${isActive ? `active ${cell.tone}` : ''}`}
                  >
                    <div>{cell.label}</div>
                    <div style={{ fontSize: 10, opacity: 0.72, marginTop: 2 }}>{cell.hint}</div>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="col-6 metric-row-3" style={{ alignContent: 'stretch' }}>
            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Базис Spot-Perp</div>
              <div
                style={{
                  fontSize: 16,
                  fontWeight: 800,
                  marginTop: 4,
                  color: d.basisBps >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                }}
              >
                <AnimatedNumber
                  value={d.basisBps}
                  format={(v) => `${fmtSigned(v, 2)} bps`}
                  resetKey={sym.symbol}
                />
              </div>
              <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)', marginTop: 2 }}>
                год. {fmtSigned(d.annualizedBasisPct, 1)}%
              </div>
            </div>

            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Фандинг (8ч)</div>
              <div className="tabular" style={{ fontSize: 16, fontWeight: 800, marginTop: 4 }}>
                {d.fundingRatePct.toFixed(4)}%
              </div>
              <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)', marginTop: 2 }}>
                год. {fmtSigned(d.annualizedFundingPct, 1)}% · z={fmtSigned(d.fundingZScore, 1)}
              </div>
            </div>

            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Open Interest Δ</div>
              <div
                style={{
                  fontSize: 16,
                  fontWeight: 800,
                  marginTop: 4,
                  color: d.oiChangePct >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                }}
              >
                <AnimatedNumber
                  value={d.oiChangePct}
                  format={(v) => `${fmtSigned(v, 2)}%`}
                  resetKey={sym.symbol}
                />
              </div>
              <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)', marginTop: 2 }}>
                OI {d.openInterest.toFixed(0)}
              </div>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
});
