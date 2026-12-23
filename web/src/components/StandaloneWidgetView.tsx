import React, { useEffect, useState } from 'react';
import { ArrowUpRight } from 'lucide-react';
import type { WidgetKind, WidgetSize } from '../types/quant';
import { fmtSigned, fmtUsd } from '../utils/format';
import { AnimatedNumber, SlotNumber } from './AnimatedNumber';

interface WidgetPayload {
  symbol: string;
  shortName: string;
  price: number;
  change24hPct: number;
  regime: string;
  directionalPressure?: number;
  stressIndex?: number;
  vpin: number;
  hurst: number;
  garchSigmaPct: number;
  cvar99Pct: number;
  feedStatus?: string;
}

const KIND_TO_TAB: Record<string, string> = {
  price: 'overview',
  vpin: 'microstructure',
  regime: 'regime',
  risk: 'statarb',
  statarb: 'statarb',
};

export const StandaloneWidgetView: React.FC = () => {
  const params = new URLSearchParams(window.location.search);
  const symbol = params.get('symbol') || 'BTCUSDT';
  const kind = (params.get('kind') || 'price') as WidgetKind;
  const size = (params.get('size') || 'medium') as WidgetSize;
  const [data, setData] = useState<WidgetPayload | null>(null);
  const [online, setOnline] = useState(true);

  useEffect(() => {
    let active = true;
    const load = () => {
      if (document.hidden) return;
      fetch(`/api/v1/widget/${encodeURIComponent(symbol)}`)
        .then((r) => (r.ok ? r.json() : null))
        .then((d: WidgetPayload | null) => {
          if (!active) return;
          if (d) {
            setData(d);
            setOnline(true);
          } else {
            setOnline(false);
          }
        })
        .catch(() => {
          if (active) setOnline(false);
        });
    };

    load();
    const id = window.setInterval(load, 2000);
    const onVis = () => {
      if (document.visibilityState === 'visible') load();
    };
    document.addEventListener('visibilitychange', onVis);
    return () => {
      active = false;
      window.clearInterval(id);
      document.removeEventListener('visibilitychange', onVis);
    };
  }, [symbol]);

  const maxW = size === 'small' ? 210 : size === 'large' ? 400 : 350;
  const targetTab = KIND_TO_TAB[kind] ?? 'overview';

  return (
    <main
      style={{
        minBlockSize: '100dvh',
        display: 'grid',
        placeItems: 'center',
        paddingTop: 'max(16px, env(safe-area-inset-top, 0px))',
        paddingBottom: 'max(16px, env(safe-area-inset-bottom, 0px))',
        paddingLeft: 'max(16px, env(safe-area-inset-left, 0px))',
        paddingRight: 'max(16px, env(safe-area-inset-right, 0px))',
      }}
    >
      <div className="glass-card hero-card" style={{ maxInlineSize: maxW, inlineSize: '100%' }}>
        {!data ? (
          <div style={{ fontSize: 13, color: 'var(--text-secondary)' }}>Загрузка виджета…</div>
        ) : (
          <>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
              <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                <span
                  className={`pulse-dot ${online ? 'live' : ''}`}
                  style={{
                    background: online ? 'var(--ios-green)' : 'var(--ios-amber)',
                    color: online ? 'var(--ios-green)' : 'var(--ios-amber)',
                  }}
                />
                <strong>QP · {data.shortName}</strong>
              </div>
              <span
                className={`signal-badge tabular ${data.change24hPct >= 0 ? 'bull' : 'bear'}`}
                style={{ padding: '2px 8px', fontSize: 11 }}
              >
                <AnimatedNumber
                  value={data.change24hPct}
                  format={(v) => `${fmtSigned(v, 2)}%`}
                  resetKey={data.symbol}
                />
              </span>
            </div>

            {/* Kind-aware Hero Metric */}
            <div style={{ fontSize: size === 'small' ? 24 : 30, fontWeight: 800, marginTop: 8, letterSpacing: '-0.03em' }}>
              {kind === 'vpin' ? (
                <SlotNumber
                  value={data.vpin * 100}
                  format={(v) => `VPIN ${v.toFixed(1)}%`}
                  resetKey={data.symbol}
                />
              ) : kind === 'regime' ? (
                <SlotNumber
                  value={data.hurst}
                  format={(v) => `H ${v.toFixed(3)}`}
                  resetKey={data.symbol}
                />
              ) : kind === 'risk' ? (
                <SlotNumber
                  value={data.cvar99Pct}
                  format={(v) => `CVaR ${v.toFixed(2)}%`}
                  resetKey={data.symbol}
                />
              ) : (
                <SlotNumber
                  value={data.price}
                  format={(v) => fmtUsd(v, data.price > 100 ? 2 : 3)}
                  resetKey={data.symbol}
                />
              )}
            </div>

            <div style={{ fontSize: 12, color: 'var(--ios-cyan)', fontWeight: 600, marginTop: 4 }}>
              {data.regime}
            </div>

            {size === 'large' && (
              <div className="metric-row-2" style={{ marginTop: 12 }}>
                <div className="metric-tile" style={{ padding: '8px 10px' }}>
                  <div className="kicker">Цена</div>
                  <div className="tabular" style={{ fontSize: 14, fontWeight: 800 }}>
                    {fmtUsd(data.price, data.price > 100 ? 1 : 3)}
                  </div>
                </div>
                <div className="metric-tile" style={{ padding: '8px 10px' }}>
                  <div className="kicker">Стресс</div>
                  <div className="tabular" style={{ fontSize: 14, fontWeight: 800 }}>
                    {(data.stressIndex ?? 0).toFixed(0)} / 100
                  </div>
                </div>
              </div>
            )}

            <div
              className="tabular"
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 6,
                marginTop: 12,
                paddingTop: 10,
                borderTop: '1px solid var(--hairline-border)',
                fontSize: 11,
                color: 'var(--text-secondary)',
              }}
            >
              <span>
                VPIN <strong style={{ color: 'var(--text-primary)' }}>{(data.vpin * 100).toFixed(0)}%</strong>
              </span>
              <span>
                σ <strong style={{ color: 'var(--text-primary)' }}>{data.garchSigmaPct.toFixed(1)}%</strong>
              </span>
              <a
                href={`/?tab=${targetTab}&symbol=${encodeURIComponent(data.symbol)}`}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 3,
                  color: 'var(--ios-blue)',
                  fontWeight: 700,
                  textDecoration: 'none',
                }}
              >
                <span>Терминал</span>
                <ArrowUpRight size={13} />
              </a>
            </div>
          </>
        )}
      </div>
    </main>
  );
};
