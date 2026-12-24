import React, { useEffect, useState } from 'react';
import {
  Bot,
  Check,
  Copy,
  PlayCircle,
  RotateCcw,
  ShieldAlert,
  Target,
  Wallet,
  XCircle,
} from 'lucide-react';
import type {
  ExecutionProfile,
  PaperLedgerSnapshot,
  SymbolAnalytics,
  VenueId,
} from '../types/quant';
import { fmtPrice, fmtSigned, fmtUsd, priceDecimals, shortSymbolName } from '../utils/format';
import { AnimatedNumber } from './AnimatedNumber';

const PROFILE_OPTIONS: { value: ExecutionProfile; label: string }[] = [
  { value: 'BybitPerp', label: 'Bybit Perp (5.5 bps · 15м)' },
  { value: 'BybitPerpMaker', label: 'Bybit Maker (2.0 bps · 2ч Limit)' },
  { value: 'OkxSwap', label: 'OKX Swap (5.0 bps · 15м)' },
  { value: 'OkxSwapMaker', label: 'OKX Maker (2.0 bps · 2ч Limit)' },
  { value: 'BinanceSpot', label: 'Binance Spot (10 bps · 60м)' },
  { value: 'TelegramWalletSpot', label: 'TG Wallet (80 bps · 4ч Long)' },
];

const fmtEvNetBps = (v: number) => `${fmtSigned(v, 1)} bps`;
const fmtUsdDefault = (v: number) => fmtUsd(v);

function venueShortBadge(venue?: VenueId): string | null {
  if (!venue || venue === 'BinanceSpot') return null;
  if (venue === 'BybitLinear') return 'BYBIT';
  if (venue === 'OkxSwap') return 'OKX';
  if (venue === 'BybitSpot') return 'BYBIT SPOT';
  if (venue === 'BinancePerp') return 'BINANCE PERP';
  if (venue === 'TonDex') return 'TON DEX';
  return venue;
}

function extractPaperSnapshot(payload: unknown): PaperLedgerSnapshot | null {
  if (!payload || typeof payload !== 'object') return null;
  const obj = payload as Record<string, unknown>;
  const candidate =
    typeof obj.equityUsd === 'number' && Array.isArray(obj.openPositions)
      ? obj
      : obj.ledger && typeof obj.ledger === 'object'
      ? (obj.ledger as Record<string, unknown>)
      : obj.snapshot && typeof obj.snapshot === 'object'
      ? (obj.snapshot as Record<string, unknown>)
      : null;
  if (candidate && typeof candidate.equityUsd === 'number' && Array.isArray(candidate.openPositions)) {
    return candidate as unknown as PaperLedgerSnapshot;
  }
  return null;
}

export const DecisionPaperPanel: React.FC<{ sym: SymbolAnalytics }> = React.memo(({ sym }) => {
  const d = sym.decision;
  const [paper, setPaper] = useState<PaperLedgerSnapshot | null>(null);
  const [copied, setCopied] = useState(false);
  const [actionMsg, setActionMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let alive = true;
    const poll = () => {
      if (!alive || document.hidden) return;
      fetch('/api/v1/paper')
        .then((r) => (r.ok ? r.json() : null))
        .then((data: PaperLedgerSnapshot | null) => {
          if (alive && data) setPaper(data);
        })
        .catch(() => {});
    };
    poll();
    const id = window.setInterval(poll, 1500);
    return () => {
      alive = false;
      window.clearInterval(id);
    };
  }, []);

  if (!d) return null;

  const isPaperSupported = sym.venue !== 'TonDex';

  async function handleProfileChange(profile: ExecutionProfile) {
    setActionMsg(null);
    await fetch('/api/v1/decision/profile', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ profile }),
    }).catch(() => {});
  }

  async function handleCopyPlan() {
    const sideRu = d.action === 'Long' ? 'LONG' : d.action === 'Short' ? 'SHORT' : 'NO TRADE';
    const qp = sym.positionPlan;
    const qpLine = qp && qp.notionalUsd > 0
      ? `\nQP Size: ${fmtUsd(qp.notionalUsd, 0)} (${qp.allocationPct.toFixed(1)}% · Risk ${fmtUsd(qp.riskToStopUsd, 0)} · Cap: ${qp.bindingConstraint})`
      : '';
    const text =
      `${sym.symbol}${sym.venueLabel ? ` [${sym.venueLabel}]` : ''} ${sideRu} (${d.profile}, ${d.horizonMins}m)\n` +
      `Entry: ${fmtPrice(d.entryPrice, sym.pricePrecision)} | SL: ${fmtPrice(d.stopLossPrice, sym.pricePrecision)} | TP: ${fmtPrice(d.takeProfitPrice, sym.pricePrecision)}\n` +
      `P(win): ${(d.pWin * 100).toFixed(1)}% | R:R: ${d.rewardRiskRatio.toFixed(2)} | EV_net: ${fmtSigned(d.evNetBps, 1)} bps (Costs: ${d.cost.totalCostBps.toFixed(1)} bps)${qpLine}`;
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      setActionMsg('Буфер обмена недоступен');
    }
  }

  async function handleOpenPaper() {
    setBusy(true);
    setActionMsg(null);
    try {
      const res = await fetch('/api/v1/paper/open', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(
          sym.venue ? { symbol: sym.symbol, venue: sym.venue } : { symbol: sym.symbol }
        ),
      });
      const json: Record<string, unknown> | null = await res.json().catch(() => null);
      if (res.ok) {
        const snapshot = extractPaperSnapshot(json);
        if (snapshot) setPaper(snapshot);
        const serverMsg = typeof json?.message === 'string' ? json.message : null;
        setActionMsg(serverMsg ?? `Открыта Paper-позиция ${shortSymbolName(sym.symbol)} (${d.action})`);
      } else {
        const errMsg =
          typeof json?.error === 'string'
            ? json.error
            : typeof json?.message === 'string'
            ? json.message
            : res.status === 401
            ? 'Требуется авторизация Passkey для открытия Paper-позиции'
            : `Вход отклонён сервером (HTTP ${res.status})`;
        setActionMsg(errMsg);
      }
    } catch {
      setActionMsg('Ошибка сети при открытии Paper-сделки');
    } finally {
      setBusy(false);
    }
  }

  async function handleClosePaper(id: number) {
    try {
      const res = await fetch('/api/v1/paper/close', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id }),
      });
      if (res.ok) setPaper(await res.json());
    } catch {
      // ignore
    }
  }

  async function handleToggleAuto() {
    if (!paper) return;
    try {
      const res = await fetch('/api/v1/paper/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ autoTrade: !paper.autoTrade }),
      });
      if (res.ok) setPaper(await res.json());
    } catch {
      // ignore
    }
  }

  async function handleResetPaper() {
    try {
      const res = await fetch('/api/v1/paper/reset', { method: 'POST' });
      if (res.ok) {
        setPaper(await res.json());
        setActionMsg('Виртуальный депозит сброшен до $10,000');
      }
    } catch {
      // ignore
    }
  }

  const verdictStyle =
    d.action === 'Long'
      ? { bg: 'rgba(21, 128, 61, 0.18)', color: 'var(--ios-green)', label: 'LONG · ВХОД РАЗРЕШЁН' }
      : d.action === 'Short'
      ? { bg: 'rgba(220, 38, 38, 0.18)', color: 'var(--ios-red)', label: 'SHORT · ВХОД РАЗРЕШЁН' }
      : { bg: 'rgba(180, 83, 9, 0.16)', color: 'var(--ios-amber)', label: 'ВНЕ РЫНКА (NO TRADE)' };

  const totalPnl = paper ? paper.realizedPnlUsd + paper.unrealizedPnlUsd : 0;

  return (
    <>
      {/* 1. Action Engine & Fee-Aware EV_net Card */}
      <section className="glass-card col-7">
        <div
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 8,
            marginBottom: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <Target size={16} color="var(--ios-blue)" />
            <h2 style={{ margin: 0, fontSize: 15 }}>Центр Решений (EV_net & Veto)</h2>
            <span
              style={{
                fontSize: 11,
                fontWeight: 800,
                padding: '3px 10px',
                borderRadius: 999,
                background: verdictStyle.bg,
                color: verdictStyle.color,
                letterSpacing: '0.01em',
              }}
            >
              {verdictStyle.label}
            </span>
          </div>

          <select
            aria-label="Профиль площадки исполнения"
            value={d.profile}
            onChange={(e) => handleProfileChange(e.target.value as ExecutionProfile)}
            className="mode-select"
          >
            {PROFILE_OPTIONS.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>

        {/* Core EV & Geometry Strip */}
        <div className="metric-row-4" style={{ marginBottom: 10 }}>
          <div className="metric-tile">
            <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>Чистый EV_net ({d.horizonMins}м)</div>
            <div
              style={{
                fontSize: 17,
                fontWeight: 800,
                color: d.evNetBps >= 5 ? 'var(--ios-green)' : d.evNetBps >= 0 ? 'var(--ios-amber)' : 'var(--ios-red)',
              }}
            >
              <AnimatedNumber
                value={d.evNetBps}
                format={fmtEvNetBps}
                resetKey={`${sym.symbol}-${d.profile}`}
              />
            </div>
            <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
              брутто {fmtSigned(d.expectedGrossBps, 1)} bps
            </div>
          </div>

          <div className="metric-tile">
            <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>Издержки (Раунд-трип)</div>
            <div className="tabular" style={{ fontSize: 17, fontWeight: 800 }}>
              {d.cost.totalCostBps.toFixed(1)} bps
            </div>
            <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
              fee {d.cost.feeBps.toFixed(0)} · spr {d.cost.spreadBps.toFixed(1)} · λ {d.cost.impactBps.toFixed(1)}
            </div>
            <div className="tabular" style={{ fontSize: 10, color: 'var(--ios-cyan)', marginTop: 2 }}>
              BE ≥ {d.cost.totalCostBps.toFixed(1)} bps ·{' '}
              {d.profile === 'TelegramWalletSpot'
                ? 'Swap'
                : d.profile === 'BybitPerpMaker' || d.profile === 'OkxSwapMaker'
                ? 'Limit Maker (4 bps RT)'
                : 'Taker (Maker ≤ 4 bps)'}
            </div>
          </div>

          <div className="metric-tile">
            <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>P(win) · R:R</div>
            <div className="tabular" style={{ fontSize: 17, fontWeight: 800, color: 'var(--ios-cyan)' }}>
              {(d.pWin * 100).toFixed(1)}% · {d.rewardRiskRatio.toFixed(2)}
            </div>
            <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
              1σ({d.horizonMins}м) = {d.horizonSigmaBps.toFixed(1)} bps
            </div>
          </div>

          <div className="metric-tile">
            <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>QP-сайзер (ADMM)</div>
            <div className="tabular" style={{ fontSize: 15, fontWeight: 800, color: sym.positionPlan && sym.positionPlan.notionalUsd > 0 ? 'var(--ios-green)' : 'var(--text-primary)' }}>
              {sym.positionPlan && sym.positionPlan.notionalUsd > 0
                ? `${fmtUsd(sym.positionPlan.notionalUsd, 0)} (${sym.positionPlan.allocationPct.toFixed(1)}%)`
                : '$0 (0.0%)'}
            </div>
            <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
              {sym.positionPlan
                ? `риск ${fmtUsd(sym.positionPlan.riskToStopUsd, 0)} · ${sym.positionPlan.bindingConstraint}`
                : 'Kelly / CVaR'}
            </div>
          </div>
        </div>

        {/* Price Entry/SL/TP + Causal Structure Strip (POC / VAH / VAL / Squeeze / Sweep) */}
        <div
          className="tabular"
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 8,
            padding: '7px 10px',
            borderRadius: 12,
            background: 'rgba(120,130,150,0.09)',
            fontSize: 11.5,
            marginBottom: 10,
          }}
        >
          <span>
            Вход <strong>{fmtPrice(d.entryPrice, sym.pricePrecision)}</strong> ·{' '}
            <span style={{ color: 'var(--ios-red)' }}>SL {fmtPrice(d.stopLossPrice, sym.pricePrecision)}</span> ·{' '}
            <span style={{ color: 'var(--ios-green)' }}>TP {fmtPrice(d.takeProfitPrice, sym.pricePrecision)}</span>
          </span>
          {sym.structure && sym.structure.volumeProfile.poc > 0 && (
            <span style={{ color: 'var(--text-secondary)' }}>
              POC <strong style={{ color: 'var(--ios-indigo)' }}>{fmtPrice(sym.structure.volumeProfile.poc, sym.pricePrecision)}</strong> · VA [
              {fmtPrice(sym.structure.volumeProfile.val, sym.pricePrecision)}..{fmtPrice(sym.structure.volumeProfile.vah, sym.pricePrecision)}]
              {sym.structure.isSqueeze && (
                <strong style={{ color: 'var(--ios-amber)', marginLeft: 6 }}>
                  · SQUEEZE {(sym.structure.squeezeIntensity * 100).toFixed(0)}%
                </strong>
              )}
              {sym.structure.sweep.direction !== 'None' && (
                <strong
                  style={{
                    color:
                      sym.structure.sweep.direction === 'BullishSweep'
                        ? 'var(--ios-green)'
                        : 'var(--ios-red)',
                    marginLeft: 6,
                  }}
                >
                  · {sym.structure.sweep.direction === 'BullishSweep' ? 'BULL SWEEP' : 'BEAR SWEEP'}
                </strong>
              )}
            </span>
          )}
        </div>

        {/* Veto reasons or Rationale */}
        {d.vetoReasons.length > 0 ? (
          <div
            className="alert-pill-card"
            style={{
              background: 'rgba(180, 83, 9, 0.12)',
              border: '0.5px solid rgba(180, 83, 9, 0.28)',
              marginBottom: 10,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontWeight: 700, marginBottom: 4 }}>
              <ShieldAlert size={14} color="var(--ios-amber)" />
              <span>Причины блокировки входа (Veto Gates):</span>
            </div>
            <ul style={{ margin: 0, paddingLeft: 16, fontSize: 11.5, color: 'var(--text-secondary)', lineHeight: 1.45 }}>
              {d.vetoReasons.map((r, i) => (
                <li key={i}>{r}</li>
              ))}
            </ul>
          </div>
        ) : (
          <div
            className="alert-pill-card"
            style={{
              background: 'rgba(21, 128, 61, 0.10)',
              border: '0.5px solid rgba(21, 128, 61, 0.25)',
              marginBottom: 10,
              fontSize: 11.5,
              lineHeight: 1.45,
            }}
          >
            {d.rationale.join(' · ')}
          </div>
        )}

        {/* Action buttons & Online ML status */}
        <div
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 8,
          }}
        >
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            <button type="button" className="pill-btn" onClick={handleCopyPlan}>
              {copied ? <Check size={13} color="var(--ios-green)" /> : <Copy size={13} />}
              <span>{copied ? 'План скопирован' : 'Копировать план'}</span>
            </button>
            <button
              type="button"
              className="pill-btn primary"
              disabled={!isPaperSupported || d.action === 'NoTrade' || busy}
              onClick={handleOpenPaper}
              title={
                !isPaperSupported
                  ? 'Paper-портфель не поддерживается для TON DEX. Используйте «Копировать план».'
                  : d.action === 'NoTrade'
                  ? 'Заблокировано Veto-фильтрами: дождитесь положительного EV_net'
                  : 'Открыть виртуальную Paper-сделку'
              }
            >
              <PlayCircle size={13} />
              <span>
                Открыть Paper (
                {sym.positionPlan && sym.positionPlan.notionalUsd >= 50
                  ? fmtUsd(sym.positionPlan.notionalUsd, 0)
                  : '$1,000'}
                )
              </span>
            </button>
          </div>

          <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
            ML: <strong>{d.modelName}</strong> · окон: {d.onlineSamples} · Brier {d.onlineBrier.toFixed(3)} · веса [
            {d.onlineWeights.map((w) => (w * 100).toFixed(0)).join('/')}%]
          </div>
        </div>

        {actionMsg && (
          <div style={{ marginTop: 8, fontSize: 11.5, color: 'var(--ios-cyan)', fontWeight: 600 }}>
            {actionMsg}
          </div>
        )}
      </section>

      {/* 2. Server-Side Paper Trading Ledger Card */}
      <section className="glass-card col-5">
        <div
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 6,
            marginBottom: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', gap: 7 }}>
            <Wallet size={16} color="var(--ios-green)" />
            <h2 style={{ margin: 0, fontSize: 15 }}>Paper Trading ($10k)</h2>
          </div>

          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className={`pill-btn ${paper?.autoTrade ? 'primary' : ''}`}
              onClick={handleToggleAuto}
              title="Автоматически открывать Paper-сделки при прохождении всех Veto-фильтров"
            >
              <Bot size={13} />
              <span>{paper?.autoTrade ? 'Авто ВКЛ' : 'Авто ВЫКЛ'}</span>
            </button>
            <button
              type="button"
              className="pill-btn"
              onClick={handleResetPaper}
              aria-label="Сбросить Paper депозит"
              title="Сбросить Paper-депозит до $10,000"
            >
              <RotateCcw size={13} />
            </button>
          </div>
        </div>

        {!paper ? (
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>Загрузка Paper-портфеля…</div>
        ) : (
          <>
            <div className="metric-row-3" style={{ marginBottom: 10 }}>
              <div className="metric-tile">
                <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>Эквити</div>
                <div style={{ fontSize: 15, fontWeight: 800 }}>
                  <AnimatedNumber value={paper.equityUsd} format={fmtUsdDefault} />
                </div>
                <div
                  className="tabular"
                  style={{
                    fontSize: 10.5,
                    fontWeight: 700,
                    color: totalPnl >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                  }}
                >
                  {fmtSigned(totalPnl, 2)}$
                </div>
              </div>

              <div className="metric-tile">
                <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>WinRate · PF</div>
                <div className="tabular" style={{ fontSize: 15, fontWeight: 800 }}>
                  {paper.winRatePct.toFixed(0)}% · {paper.profitFactor.toFixed(2)}
                </div>
                <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
                  W {paper.winCount} / L {paper.lossCount}
                </div>
              </div>

              <div className="metric-tile">
                <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>Просадка · Fee</div>
                <div className="tabular" style={{ fontSize: 15, fontWeight: 800 }}>
                  {paper.maxDrawdownPct > 0.005 ? `-${paper.maxDrawdownPct.toFixed(2)}%` : '0.00%'}
                </div>
                <div className="tabular" style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
                  комиссии {fmtUsd(paper.totalFeesUsd)}
                </div>
              </div>
            </div>

            {/* Open Paper Positions */}
            {paper.openPositions.length > 0 ? (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginBottom: 8 }}>
                {paper.openPositions.map((pos) => {
                  const vBadge = venueShortBadge(pos.venue);
                  const entryDigits = priceDecimals(pos.entryPrice);
                  return (
                    <div
                      key={pos.id}
                      className="metric-tile tabular"
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        fontSize: 11.5,
                        padding: '7px 10px',
                      }}
                    >
                      <div>
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5, flexWrap: 'wrap' }}>
                          <strong style={{ color: pos.side === 'Long' ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                            {pos.side === 'Long' ? 'LONG' : 'SHORT'} {shortSymbolName(pos.symbol)}
                          </strong>
                          {vBadge && (
                            <span
                              style={{
                                fontSize: 9.5,
                                fontWeight: 800,
                                padding: '1px 5px',
                                borderRadius: 999,
                                background: 'rgba(10, 132, 255, 0.16)',
                                color: 'var(--ios-cyan)',
                              }}
                            >
                              {vBadge}
                            </span>
                          )}
                          <span>@ {fmtPrice(pos.entryPrice, entryDigits)}</span>
                        </span>
                        <div style={{ fontSize: 10.5, color: 'var(--text-secondary)' }}>
                          SL {fmtPrice(pos.stopLossPrice, priceDecimals(pos.stopLossPrice))} · TP{' '}
                          {fmtPrice(pos.takeProfitPrice, priceDecimals(pos.takeProfitPrice))}
                        </div>
                      </div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <span
                          style={{
                            fontWeight: 800,
                            color: pos.unrealizedPnlUsd >= 0 ? 'var(--ios-green)' : 'var(--ios-red)',
                          }}
                        >
                          {fmtSigned(pos.unrealizedPnlUsd, 2)}$ ({fmtSigned(pos.unrealizedPnlBps, 0)} bps)
                        </span>
                        <button
                          type="button"
                          className="pill-btn danger"
                          style={{ padding: '4px 7px' }}
                          onClick={() => handleClosePaper(pos.id)}
                          aria-label="Закрыть позицию"
                        >
                          <XCircle size={12} />
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : (
              <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', marginBottom: 8 }}>
                Нет открытых Paper-позиций. Включите «Авто» или откройте вручную при сигнале.
              </div>
            )}

            {/* Recent Closed Trades */}
            {paper.closedTrades.length > 0 && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                <div style={{ fontSize: 10.5, fontWeight: 700, color: 'var(--text-secondary)' }}>
                  ПОСЛЕДНИЕ ЗАКРЫТЫЕ ({paper.closedTrades.length})
                </div>
                {paper.closedTrades.slice(0, 3).map((tr) => {
                  const vBadge = venueShortBadge(tr.venue);
                  return (
                    <div
                      key={tr.id}
                      className="tabular"
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 6,
                        fontSize: 11,
                        padding: '4px 8px',
                        borderRadius: 8,
                        background: 'rgba(120,130,150,0.08)',
                      }}
                    >
                      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4, flexWrap: 'wrap' }}>
                        <span>
                          {shortSymbolName(tr.symbol)} {tr.side}
                        </span>
                        {vBadge && (
                          <span
                            style={{
                              fontSize: 9,
                              fontWeight: 800,
                              padding: '1px 5px',
                              borderRadius: 999,
                              background: 'rgba(10, 132, 255, 0.16)',
                              color: 'var(--ios-cyan)',
                            }}
                          >
                            {vBadge}
                          </span>
                        )}
                        <span>
                          · <strong>{tr.exitReason}</strong>
                        </span>
                      </span>
                      <span style={{ fontWeight: 700, color: tr.netPnlUsd >= 0 ? 'var(--ios-green)' : 'var(--ios-red)' }}>
                        {fmtSigned(tr.netPnlUsd, 2)}$ ({fmtSigned(tr.netPnlBps, 1)} bps)
                      </span>
                    </div>
                  );
                })}
              </div>
            )}
          </>
        )}
      </section>
    </>
  );
});
