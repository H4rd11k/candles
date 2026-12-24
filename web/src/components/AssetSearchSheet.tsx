import React, { useEffect, useState } from 'react';
import { Globe, Search, Sparkles, X } from 'lucide-react';
import type { InstrumentKey, InstrumentMeta } from '../types/quant';
import { closeTopLayerDialog, triggerHaptic } from '../utils/motion';

interface Props {
  dialogRef: React.RefObject<HTMLDialogElement | null>;
  activeDynamicKey: InstrumentKey | null;
  onSelectInstrument: (meta: InstrumentMeta) => void;
  onClearDynamic: () => void;
}

const POPULAR_PICKS = [
  'SUI-USDT',
  'DOGE-USDT',
  'XRP-USDT',
  'ARB-USDT',
  '1000PEPE-USDT',
  'LINK-USDT',
  'AVAX-USDT',
];

export const AssetSearchSheet: React.FC<Props> = ({
  dialogRef,
  activeDynamicKey,
  onSelectInstrument,
  onClearDynamic,
}) => {
  const [query, setQuery] = useState('');
  const [items, setItems] = useState<InstrumentMeta[]>([]);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onCancel = (e: Event) => {
      e.preventDefault();
      void closeTopLayerDialog(dialog);
    };
    dialog.addEventListener('cancel', onCancel);
    return () => dialog.removeEventListener('cancel', onCancel);
  }, [dialogRef]);

  useEffect(() => {
    let alive = true;
    const timer = window.setTimeout(() => {
      setLoading(true);
      const q = encodeURIComponent(query.trim());
      fetch(`/api/v1/instruments?q=${q}&venue=BybitLinear&limit=40`)
        .then((r) => (r.ok ? r.json() : []))
        .then((list: InstrumentMeta[]) => {
          if (alive) setItems(list);
        })
        .catch(() => {})
        .finally(() => {
          if (alive) setLoading(false);
        });
    }, 120);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [query]);

  function pick(meta: InstrumentMeta) {
    triggerHaptic('selection');
    onSelectInstrument(meta);
    void closeTopLayerDialog(dialogRef.current);
  }

  function pickQuickSymbol(sym: string) {
    const found = items.find((m) => m.key.symbol === sym);
    if (found) {
      pick(found);
      return;
    }
    setQuery(sym.replace('-USDT', ''));
    fetch(`/api/v1/instruments?q=${encodeURIComponent(sym)}&venue=BybitLinear&limit=5`)
      .then((r) => (r.ok ? r.json() : []))
      .then((list: InstrumentMeta[]) => {
        const match = list.find((m) => m.key.symbol === sym) ?? list[0];
        if (match) pick(match);
      })
      .catch(() => {});
  }

  return (
    <dialog ref={dialogRef} aria-labelledby="asset-search-title" closedby="any">
      <div className="sheet-grabber-wrap" aria-hidden="true">
        <div className="sheet-grabber" />
      </div>

      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 12 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Globe size={19} color="var(--ios-cyan)" />
          <div>
            <h1 id="asset-search-title" style={{ margin: 0, fontSize: 17 }}>
              Мультиактивный поиск (Bybit v5)
            </h1>
            <div style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
              Полный каталог USDT-фьючерсов · L2 стакан, сделки, OI и фандинг
            </div>
          </div>
        </div>
        <button
          type="button"
          className="pill-btn icon-only"
          aria-label="Закрыть поиск"
          onClick={() => void closeTopLayerDialog(dialogRef.current)}
        >
          <X size={15} />
        </button>
      </div>

      <div style={{ position: 'relative', marginBottom: 10 }}>
        <Search
          size={15}
          color="var(--text-secondary)"
          style={{ position: 'absolute', left: 12, top: '50%', transform: 'translateY(-50%)', pointerEvents: 'none' }}
        />
        <input
          type="search"
          aria-label="Поиск монеты"
          placeholder="Поиск тикера: SUI, DOGE, XRP, ARB, PEPE, LINK..."
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          autoFocus
          style={{
            width: '100%',
            padding: '10px 12px 10px 36px',
            borderRadius: 14,
            border: '0.5px solid var(--hairline-border)',
            background: 'rgba(120,130,150,0.12)',
            color: 'var(--text-primary)',
            fontSize: 14,
          }}
        />
      </div>

      {/* Popular 1-tap Altcoin Chips */}
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 12 }}>
        {POPULAR_PICKS.map((sym) => {
          const active = activeDynamicKey?.symbol === sym;
          return (
            <button
              key={sym}
              type="button"
              className={`pill-btn ${active ? 'primary' : ''}`}
              style={{ padding: '4px 10px', fontSize: 11.5 }}
              onClick={() => pickQuickSymbol(sym)}
            >
              <Sparkles size={11} />
              <span>{sym.replace('-USDT', '')}</span>
            </button>
          );
        })}
        {activeDynamicKey && (
          <button
            type="button"
            className="pill-btn"
            style={{ padding: '4px 10px', fontSize: 11.5 }}
            onClick={() => {
              onClearDynamic();
              void closeTopLayerDialog(dialogRef.current);
            }}
          >
            ← Базовые Binance (BTC/ETH/SOL/BNB)
          </button>
        )}
      </div>

      {/* Live Search Results */}
      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 6,
          maxBlockSize: 320,
          overflowY: 'auto',
          paddingRight: 2,
        }}
      >
        {loading && items.length === 0 ? (
          <div style={{ fontSize: 12, color: 'var(--text-secondary)', padding: 12, textAlign: 'center' }}>
            Загрузка каталога Bybit v5…
          </div>
        ) : items.length === 0 ? (
          <div style={{ fontSize: 12, color: 'var(--text-secondary)', padding: 12, textAlign: 'center' }}>
            Ничего не найдено по запросу «{query}»
          </div>
        ) : (
          items.map((meta) => {
            const isActive =
              activeDynamicKey?.venue === meta.key.venue &&
              activeDynamicKey?.symbol === meta.key.symbol;
            return (
              <button
                key={`${meta.key.venue}-${meta.key.symbol}`}
                type="button"
                className="metric-tile"
                onClick={() => pick(meta)}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  width: '100%',
                  textAlign: 'left',
                  cursor: 'pointer',
                  border: isActive
                    ? '1px solid var(--ios-blue)'
                    : '0.5px solid var(--hairline-border)',
                  background: isActive ? 'rgba(10, 132, 255, 0.14)' : 'rgba(120,130,150,0.09)',
                  color: 'var(--text-primary)',
                  padding: '9px 12px',
                }}
              >
                <div>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <strong style={{ fontSize: 13.5 }}>{meta.key.symbol}</strong>
                    <span
                      style={{
                        fontSize: 10,
                        fontWeight: 700,
                        padding: '2px 7px',
                        borderRadius: 999,
                        background: 'rgba(10, 132, 255, 0.16)',
                        color: 'var(--ios-cyan)',
                      }}
                    >
                      BYBIT PERP
                    </span>
                  </div>
                  <div className="tabular" style={{ fontSize: 11, color: 'var(--text-secondary)', marginTop: 2 }}>
                    Тик {meta.tickSize} · Знаков: {meta.capabilities.pricePrecision} · Фандинг {meta.capabilities.fundingIntervalHours}ч
                  </div>
                </div>
                <span style={{ fontSize: 11.5, fontWeight: 700, color: 'var(--ios-blue)' }}>
                  {isActive ? 'Активен' : 'Открыть →'}
                </span>
              </button>
            );
          })
        )}
      </div>
    </dialog>
  );
};
