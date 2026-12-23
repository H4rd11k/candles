import React, { useMemo, useState } from 'react';
import { Flame, Layers, Radar } from 'lucide-react';
import type { SymbolAnalytics } from '../types/quant';
import { fmtCompact, fmtSigned, fmtUsd } from '../utils/format';
import { triggerHaptic } from '../utils/motion';
import { AnimatedNumber } from './AnimatedNumber';
import { CvdSparkCanvas, OrderBookCanvas } from './canvases';

interface Props {
  sym: SymbolAnalytics;
  vpinThreshold?: number;
}

export const MicrostructureTab: React.FC<Props> = React.memo(({ sym, vpinThreshold = 0.65 }) => {
  const [whaleFilter, setWhaleFilter] = useState<'all' | 'buy' | 'sell'>('all');
  const [showAllWhales, setShowAllWhales] = useState(false);

  const { orderbook: ob, orderflow: of } = sym;
  const priceDigits = sym.price > 100 ? 2 : 3;

  const { filteredWhales, buyNotional, sellNotional, maxNotional } = useMemo(() => {
    let buySum = 0;
    let sellSum = 0;
    let maxN = 5000;
    for (const w of of.whaleTrades) {
      if (w.isBuy) buySum += w.notionalUsd;
      else sellSum += w.notionalUsd;
      if (w.notionalUsd > maxN) maxN = w.notionalUsd;
    }
    const list = of.whaleTrades.filter((w) =>
      whaleFilter === 'all' ? true : whaleFilter === 'buy' ? w.isBuy : !w.isBuy
    );
    return {
      filteredWhales: list,
      buyNotional: buySum,
      sellNotional: sellSum,
      maxNotional: maxN,
    };
  }, [of.whaleTrades, whaleFilter]);

  const totalWhale = buyNotional + sellNotional;
  const buySharePct = totalWhale > 0 ? (buyNotional / totalWhale) * 100 : 50;
  const vpinColor =
    of.vpin >= vpinThreshold
      ? 'var(--ios-red)'
      : of.vpin >= 0.45
      ? 'var(--ios-amber)'
      : 'var(--ios-cyan)';

  const visibleWhales = showAllWhales ? filteredWhales.slice(0, 16) : filteredWhales.slice(0, 8);

  return (
    <div className="bento-grid">
      {/* L2 Depth & Live Quote Strip */}
      <section className="glass-card col-8">
        <div className="card-header">
          <div className="card-title-group">
            <Layers size={16} color="var(--ios-green)" />
            <h2 className="card-title">L2 Стакан & Stoikov Microprice ({sym.symbol.replace('USDT', '')})</h2>
          </div>
          <span className="signal-badge tabular">
            Спред {ob.spreadBps.toFixed(2)} bps
          </span>
        </div>

        {/* Live Best Bid / Ask / Microprice Strip (surfacing previously unused backend fields!) */}
        <div className="metric-row-3" style={{ marginBottom: 10 }}>
          <div className="metric-tile tone-bull" style={{ padding: '7px 10px' }}>
            <div className="kicker">Best Bid</div>
            <div className="tabular" style={{ fontSize: 14, fontWeight: 800, color: 'var(--ios-green)' }}>
              {fmtUsd(ob.bestBid, priceDigits)}
            </div>
          </div>
          <div className="metric-tile tone-bear" style={{ padding: '7px 10px' }}>
            <div className="kicker">Best Ask</div>
            <div className="tabular" style={{ fontSize: 14, fontWeight: 800, color: 'var(--ios-red)' }}>
              {fmtUsd(ob.bestAsk, priceDigits)}
            </div>
          </div>
          <div className="metric-tile tone-cyan" style={{ padding: '7px 10px' }}>
            <div className="kicker">Skew μ-price</div>
            <div className="tabular" style={{ fontSize: 14, fontWeight: 800, color: 'var(--ios-cyan)' }}>
              {fmtSigned(ob.micropriceSkewBps, 2)} bps
            </div>
          </div>
        </div>

        <OrderBookCanvas symbol={sym.symbol} book={ob} />

        {/* OBI L5 / L20 / L50 with Mini Bipolar Bars */}
        <div className="metric-row-3" style={{ marginTop: 12 }}>
          {[
            ['OBI L5', ob.obiL5],
            ['OBI L20', ob.obiL20],
            ['OBI L50', ob.obiL50],
          ].map(([label, val]) => {
            const v = val as number;
            const col = v >= 0 ? 'var(--ios-green)' : 'var(--ios-red)';
            return (
              <div key={label as string} className="metric-tile">
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', marginBottom: 5 }}>
                  <span style={{ fontSize: 11, color: 'var(--text-secondary)', fontWeight: 600 }}>
                    {label}
                  </span>
                  <span style={{ fontSize: 16, fontWeight: 800, color: col }}>
                    <AnimatedNumber
                      value={v * 100}
                      format={(n) => `${fmtSigned(n, 1)}%`}
                      resetKey={sym.symbol}
                    />
                  </span>
                </div>
                <div className="bar-track" style={{ height: 5 }}>
                  <div className="bar-zero-axis" />
                  <div
                    className="xai-bar-fill"
                    style={{
                      transform: `scaleX(${Math.max(-1, Math.min(1, v))})`,
                      backgroundColor: col,
                    }}
                  />
                </div>
              </div>
            );
          })}
        </div>
      </section>

      {/* Toxicity (VPIN) + CVD + Microstructure Telemetry */}
      <section className="glass-card col-4">
        <div className="card-header">
          <div className="card-title-group">
            <Flame size={16} color="var(--ios-red)" />
            <h2 className="card-title">Токсичность потока (VPIN)</h2>
          </div>
          <span className={`signal-badge tabular ${of.vpin >= vpinThreshold ? 'bear' : ''}`}>
            {of.vpinCdfPct.toFixed(0)}-й перц.
          </span>
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: 13 }}>
          <div>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline' }}>
              <div style={{ fontSize: 28, fontWeight: 800, color: vpinColor, transition: 'color 220ms ease' }}>
                <AnimatedNumber
                  value={of.vpin * 100}
                  format={(n) => `${n.toFixed(1)}%`}
                  resetKey={sym.symbol}
                />
              </div>
              <span className="tabular" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                порог {(vpinThreshold * 100).toFixed(0)}%
              </span>
            </div>
            <div className="vpin-gauge-track">
              <div
                className="vpin-gauge-fill"
                style={{
                  transform: `scaleX(${Math.max(0.02, Math.min(1, of.vpin))})`,
                  backgroundColor: vpinColor,
                }}
              />
              <div
                className="vpin-threshold-marker"
                style={{ left: `${Math.min(98, Math.max(5, vpinThreshold * 100))}%` }}
                title={`Порог алерта: ${(vpinThreshold * 100).toFixed(0)}%`}
              />
            </div>
          </div>

          <div>
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 6,
                marginBottom: 5,
              }}
            >
              <span className="kicker">Кумулятивная дельта (CVD)</span>
              <span className="tabular" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                1m{' '}
                <strong style={{ color: of.cvd1m >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                  {fmtCompact(of.cvd1m, 1)}
                </strong>{' '}
                · 5m{' '}
                <strong style={{ color: of.cvd5m >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                  {fmtCompact(of.cvd5m, 1)}
                </strong>
              </span>
            </div>
            <CvdSparkCanvas symbol={sym.symbol} history={of.cvdHistory} />
          </div>

          <div className="metric-row-2">
            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Hawkes Buy / Sell</div>
              <div className="tabular" style={{ fontSize: 14, fontWeight: 700, marginTop: 2 }}>
                <AnimatedNumber value={of.hawkesBuy} format={(n) => n.toFixed(2)} resetKey={sym.symbol} /> /{' '}
                <AnimatedNumber value={of.hawkesSell} format={(n) => n.toFixed(2)} resetKey={sym.symbol} />
              </div>
            </div>
            <div className={`metric-tile ${of.cascadeBurstRatio >= 2.0 ? 'tone-warn' : ''}`}>
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Всплеск Hawkes</div>
              <div
                style={{
                  fontSize: 14,
                  fontWeight: 800,
                  marginTop: 2,
                  color: of.cascadeBurstRatio >= 2.0 ? 'var(--ios-amber)' : 'var(--text-primary)',
                }}
              >
                <AnimatedNumber
                  value={of.cascadeBurstRatio}
                  format={(n) => `${n.toFixed(2)}x`}
                  resetKey={sym.symbol}
                />
              </div>
            </div>
            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Kyle&apos;s λ (bps/$1M)</div>
              <div style={{ fontSize: 14, fontWeight: 700, marginTop: 2 }}>
                <AnimatedNumber
                  value={of.kyleLambdaBpsPerM}
                  format={(n) => n.toFixed(2)}
                  resetKey={sym.symbol}
                />
              </div>
            </div>
            <div className="metric-tile">
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Эфф. спред Roll</div>
              <div style={{ fontSize: 14, fontWeight: 700, marginTop: 2 }}>
                <AnimatedNumber
                  value={of.rollSpreadBps}
                  format={(n) => `${n.toFixed(2)} bps`}
                  resetKey={sym.symbol}
                />
              </div>
            </div>
            <div className={`metric-tile ${of.absorptionScore >= 0.6 ? 'tone-cyan' : ''}`}>
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Поглощение</div>
              <div
                style={{
                  fontSize: 14,
                  fontWeight: 800,
                  marginTop: 2,
                  color: of.absorptionScore >= 0.6 ? 'var(--ios-cyan)' : 'var(--text-primary)',
                }}
              >
                <AnimatedNumber
                  value={of.absorptionScore * 100}
                  format={(n) => `${n.toFixed(0)}%`}
                  resetKey={sym.symbol}
                />
              </div>
            </div>
            <div className={`metric-tile ${ob.spoofingChurnScore >= 0.58 ? 'tone-bear' : ''}`}>
              <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>Отмены / Спуфинг</div>
              <div
                style={{
                  fontSize: 14,
                  fontWeight: 800,
                  marginTop: 2,
                  color: ob.spoofingChurnScore >= 0.58 ? 'var(--ios-red)' : 'var(--text-primary)',
                }}
              >
                <AnimatedNumber
                  value={ob.spoofingChurnScore * 100}
                  format={(n) => `${n.toFixed(0)}%`}
                  resetKey={sym.symbol}
                />
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Live Institutional Whale Prints Tape (Deterministic keys + Buy/Sell Split + Filter) */}
      <section className="glass-card col-12">
        <div className="card-header">
          <div className="card-title-group">
            <Radar size={16} color="var(--ios-cyan)" />
            <h2 className="card-title">Лента крупных сделок (Whale Tape)</h2>
          </div>

          <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 6 }}>
            {(
              [
                ['all', 'Все'],
                ['buy', 'Покупки'],
                ['sell', 'Продажи'],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={`pill-btn ${whaleFilter === id ? 'primary' : ''}`}
                style={{ minBlockSize: 34, padding: '4px 11px', fontSize: 11.5 }}
                onClick={() => {
                  triggerHaptic('selection');
                  setWhaleFilter(id);
                }}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {/* Whale Net Buy / Sell Notional Split Bar */}
        {totalWhale > 0 && (
          <div style={{ marginBottom: 12 }}>
            <div
              className="tabular"
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                fontSize: 11,
                fontWeight: 700,
                marginBottom: 4,
              }}
            >
              <span style={{ color: 'var(--ios-green)' }}>
                Покупки {buySharePct.toFixed(0)}% ({fmtUsd(buyNotional, 0)})
              </span>
              <span style={{ color: 'var(--ios-red)' }}>
                Продажи {(100 - buySharePct).toFixed(0)}% ({fmtUsd(sellNotional, 0)})
              </span>
            </div>
            <div className="hmm-stacked-track" style={{ height: 6, marginBottom: 0 }}>
              <div
                className="hmm-stacked-seg"
                style={{ flexGrow: Math.max(0.02, buySharePct), background: 'var(--ios-green)' }}
              />
              <div
                className="hmm-stacked-seg"
                style={{ flexGrow: Math.max(0.02, 100 - buySharePct), background: 'var(--ios-red)' }}
              />
            </div>
          </div>
        )}

        {visibleWhales.length === 0 ? (
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            Ожидание крупных рыночных принтов (≥ $2,500 и ≥ 3.5× EWMA)…
          </div>
        ) : (
          <>
            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(230px, 1fr))', gap: 8 }}>
              {visibleWhales.map((w) => {
                const barScale = Math.min(1, w.notionalUsd / maxNotional);
                const tStr = new Date(w.timestampMs).toLocaleTimeString('ru-RU', {
                  hour: '2-digit',
                  minute: '2-digit',
                  second: '2-digit',
                });
                return (
                  <div
                    key={`${w.timestampMs}-${w.price}-${w.qty}-${w.isBuy ? 'b' : 's'}`}
                    className="tabular whale-item-card"
                  >
                    <div
                      className="whale-bar-fill"
                      style={{
                        transform: `scaleX(${barScale})`,
                        background: w.isBuy
                          ? 'color-mix(in srgb, var(--ios-green) 14%, transparent)'
                          : 'color-mix(in srgb, var(--ios-red) 14%, transparent)',
                      }}
                    />
                    <div style={{ position: 'relative', display: 'flex', justifyContent: 'space-between', fontWeight: 700 }}>
                      <span style={{ color: w.isBuy ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                        {w.isBuy ? 'ПОКУПКА' : 'ПРОДАЖА'} {fmtUsd(w.notionalUsd, 0)}
                      </span>
                      <span style={{ color: 'var(--text-secondary)', fontWeight: 500 }}>{tStr}</span>
                    </div>
                    <div
                      style={{
                        position: 'relative',
                        display: 'flex',
                        justifyContent: 'space-between',
                        fontSize: 11,
                        color: 'var(--text-secondary)',
                        marginTop: 2,
                      }}
                    >
                      <span>@ {fmtUsd(w.price, priceDigits)}</span>
                      <span>
                        {w.qty.toFixed(4)} {sym.symbol.replace('USDT', '')}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
            {filteredWhales.length > 8 && (
              <button
                type="button"
                className="pill-btn"
                style={{ marginTop: 10 }}
                onClick={() => setShowAllWhales((v) => !v)}
              >
                {showAllWhales ? 'Свернуть ленту' : `Показать ещё (${Math.min(16, filteredWhales.length) - 8})`}
              </button>
            )}
          </>
        )}
      </section>
    </div>
  );
});
