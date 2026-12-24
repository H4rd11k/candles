import React, { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import type {
  Candle,
  FftBin,
  GarchConePoint,
  LiqCluster,
  OrderBookMetrics,
  StructureMetrics,
} from '../types/quant';
import { fmtCompact, fmtSigned, fmtUsd } from '../utils/format';
import { cancelSharedTween, startSharedTween, triggerHaptic } from '../utils/motion';

interface CanvasPalette {
  isDark: boolean;
  textSecondary: string;
  textPrimary: string;
  cyan: string;
  amber: string;
  green: string;
  greenSoft: string;
  greenFade: string;
  red: string;
  redSoft: string;
  redFade: string;
  blue: string;
  badgeText: string;
  gridLine: string;
}

function readCanvasPalette(): CanvasPalette {
  const root = document.documentElement;
  const attr = root.getAttribute('data-theme');
  const isDark =
    attr === 'dark' ||
    (attr !== 'light' &&
      typeof window !== 'undefined' &&
      window.matchMedia('(prefers-color-scheme: dark)').matches);

  const cs = typeof window !== 'undefined' ? getComputedStyle(root) : null;
  const cssVar = (name: string, fallback: string) => cs?.getPropertyValue(name).trim() || fallback;

  if (isDark) {
    return {
      isDark: true,
      textSecondary: cssVar('--text-secondary-dark', '#94a3b8'),
      textPrimary: cssVar('--text-primary-dark', '#f4f7fc'),
      cyan: cssVar('--ios-cyan-dark', '#4fd1ff'),
      amber: cssVar('--ios-amber-dark', '#ffca28'),
      green: cssVar('--ios-green-dark', '#2ee58d'),
      greenSoft: 'rgba(46, 229, 141, 0.28)',
      greenFade: 'rgba(46, 229, 141, 0.02)',
      red: cssVar('--ios-red-dark', '#ff5550'),
      redSoft: 'rgba(255, 85, 80, 0.28)',
      redFade: 'rgba(255, 85, 80, 0.02)',
      blue: cssVar('--ios-blue-dark', '#3898ff'),
      badgeText: '#ffffff',
      gridLine: 'rgba(148, 163, 184, 0.14)',
    };
  }

  return {
    isDark: false,
    textSecondary: cssVar('--text-secondary-light', '#475569'),
    textPrimary: cssVar('--text-primary-light', '#0b1220'),
    cyan: cssVar('--ios-cyan-light', '#0277a8'),
    amber: cssVar('--ios-amber-light', '#b55d08'),
    green: cssVar('--ios-green-light', '#0f8a4b'),
    greenSoft: 'rgba(15, 138, 75, 0.24)',
    greenFade: 'rgba(15, 138, 75, 0.02)',
    red: cssVar('--ios-red-light', '#d92d20'),
    redSoft: 'rgba(217, 45, 32, 0.24)',
    redFade: 'rgba(217, 45, 32, 0.02)',
    blue: cssVar('--ios-blue-light', '#0d6efd'),
    badgeText: '#ffffff',
    gridLine: 'rgba(15, 23, 42, 0.09)',
  };
}

interface CachedCanvasEnv {
  width: number;
  dpr: number;
  palette: CanvasPalette;
}

/**
 * Caches canvas geometry + resolved CSS palette outside rAF to guarantee
 * ZERO forced layout reads or matchMedia calls during 120Hz animations.
 * Also frees GPU backing stores on unmount.
 */
function useCanvasEnv(ref: React.RefObject<HTMLCanvasElement | null>): {
  envRef: React.MutableRefObject<CachedCanvasEnv>;
  tick: number;
} {
  const envRef = useRef<CachedCanvasEnv>({
    width: 320,
    dpr: typeof window !== 'undefined' ? Math.min(window.devicePixelRatio || 1, 3) : 1,
    palette: readCanvasPalette(),
  });
  const [tick, setTick] = useState(0);

  useLayoutEffect(() => {
    const el = ref.current;
    const refresh = () => {
      const nextW = el?.clientWidth || envRef.current.width || 320;
      const nextDpr = Math.min(window.devicePixelRatio || 1, 3);
      envRef.current = {
        width: nextW,
        dpr: nextDpr,
        palette: readCanvasPalette(),
      };
      setTick((t) => t + 1);
    };

    refresh();

    let ro: ResizeObserver | undefined;
    if (el && typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(refresh);
      ro.observe(el);
    }
    const mo = new MutationObserver(refresh);
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
    const mq = window.matchMedia?.('(prefers-color-scheme: dark)');
    mq?.addEventListener?.('change', refresh);

    return () => {
      ro?.disconnect();
      mo.disconnect();
      mq?.removeEventListener?.('change', refresh);
      if (el) {
        el.width = 0;
        el.height = 0;
      }
    };
  }, [ref]);

  return { envRef, tick };
}

function prepareCanvas(
  canvas: HTMLCanvasElement,
  widthCss: number,
  heightCss: number,
  dpr: number
): CanvasRenderingContext2D | null {
  const targetW = Math.max(1, Math.floor(widthCss * dpr));
  const targetH = Math.max(1, Math.floor(heightCss * dpr));
  if (canvas.width !== targetW || canvas.height !== targetH) {
    canvas.width = targetW;
    canvas.height = targetH;
  }
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  return ctx;
}

const AXIS_FONT = "600 10.5px 'JetBrains Mono', ui-monospace, 'SF Mono', system-ui, sans-serif";
const BADGE_FONT = "700 10px 'JetBrains Mono', ui-monospace, 'SF Mono', system-ui, sans-serif";

function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t;
}

function lerpArrayInto(from: number[], to: number[], t: number, out: number[]): number[] {
  const len = to.length;
  if (from.length !== len) {
    if (out.length !== len) out.length = len;
    for (let i = 0; i < len; i++) out[i] = to[i];
    return out;
  }
  if (out.length !== len) out.length = len;
  for (let i = 0; i < len; i++) {
    out[i] = from[i] + (to[i] - from[i]) * t;
  }
  return out;
}

const VP_BUCKETS = 16;
const vpScratch = new Float64Array(VP_BUCKETS);

function fillRoundedBar(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number
) {
  if (w <= 0 || h <= 0) return;
  const rad = Math.min(r, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x, y + h);
  ctx.lineTo(x, y + rad);
  ctx.quadraticCurveTo(x, y, x + rad, y);
  ctx.lineTo(x + w - rad, y);
  ctx.quadraticCurveTo(x + w, y, x + w, y + rad);
  ctx.lineTo(x + w, y + h);
  ctx.closePath();
  ctx.fill();
}

function fmtTimeHm(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

/**
 * Shared touch-vs-scroll gesture disambiguator for all 5 canvases:
 * - Mouse/pen: immediate zero-lag hover scrub
 * - Touch: yields vertical drags to native page scrolling; locks horizontal drag
 *   (|dx| > 8 && |dx| > 1.3 * |dy|) OR 145ms press-hold via setPointerCapture;
 *   cleans up reliably on pointerup/pointercancel so crosshairs NEVER stick!
 */
interface ScrubBindResult {
  onPointerDown: (e: React.PointerEvent<HTMLCanvasElement>) => void;
  onPointerMove: (e: React.PointerEvent<HTMLCanvasElement>) => void;
  onPointerUp: (e: React.PointerEvent<HTMLCanvasElement>) => void;
  onPointerCancel: (e: React.PointerEvent<HTMLCanvasElement>) => void;
  onPointerLeave: (e: React.PointerEvent<HTMLCanvasElement>) => void;
}

function useCanvasScrub(
  onScrubX: (localX: number | null, width: number, isTouch: boolean) => void
): ScrubBindResult {
  const cbRef = useRef(onScrubX);
  cbRef.current = onScrubX;

  const stRef = useRef<{
    pointerId: number | null;
    startX: number;
    startY: number;
    locked: boolean;
    abortedForScroll: boolean;
    holdTimer: number | undefined;
    rectLeft: number;
    rectWidth: number;
    canvas: HTMLCanvasElement | null;
  }>({
    pointerId: null,
    startX: 0,
    startY: 0,
    locked: false,
    abortedForScroll: false,
    holdTimer: undefined,
    rectLeft: 0,
    rectWidth: 320,
    canvas: null,
  });

  const clearHold = () => {
    if (stRef.current.holdTimer !== undefined) {
      window.clearTimeout(stRef.current.holdTimer);
      stRef.current.holdTimer = undefined;
    }
  };

  useEffect(() => () => clearHold(), []);

  const releaseTouch = useCallback((e?: React.PointerEvent<HTMLCanvasElement>) => {
    clearHold();
    const st = stRef.current;
    if (e && st.pointerId !== null && st.locked) {
      try {
        e.currentTarget.releasePointerCapture(st.pointerId);
      } catch {
        // Ignore if capture already released
      }
    }
    st.pointerId = null;
    st.locked = false;
    st.abortedForScroll = false;
    st.canvas = null;
    cbRef.current(null, st.rectWidth, false);
  }, []);

  const onPointerDown = useCallback((e: React.PointerEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const st = stRef.current;
    st.rectLeft = rect.left;
    st.rectWidth = Math.max(1, rect.width);
    st.canvas = e.currentTarget;

    if (e.pointerType !== 'touch') {
      cbRef.current(e.clientX - rect.left, st.rectWidth, false);
      return;
    }

    clearHold();
    st.pointerId = e.pointerId;
    st.startX = e.clientX;
    st.startY = e.clientY;
    st.locked = false;
    st.abortedForScroll = false;

    const initialX = e.clientX - rect.left;
    const pid = e.pointerId;
    const el = e.currentTarget;

    st.holdTimer = window.setTimeout(() => {
      if (st.pointerId === pid && !st.abortedForScroll) {
        st.locked = true;
        try {
          el.setPointerCapture(pid);
        } catch {
          // Ignore if detached
        }
        triggerHaptic('selection');
        cbRef.current(initialX, st.rectWidth, true);
      }
    }, 145);
  }, []);

  const onPointerMove = useCallback((e: React.PointerEvent<HTMLCanvasElement>) => {
    const st = stRef.current;
    if (e.pointerType !== 'touch') {
      const rect = e.currentTarget.getBoundingClientRect();
      st.rectLeft = rect.left;
      st.rectWidth = Math.max(1, rect.width);
      cbRef.current(e.clientX - rect.left, st.rectWidth, false);
      return;
    }

    if (st.pointerId !== e.pointerId || st.abortedForScroll) return;

    if (!st.locked) {
      const dx = Math.abs(e.clientX - st.startX);
      const dy = Math.abs(e.clientY - st.startY);
      if (dy > 9 && dy > dx * 1.1) {
        clearHold();
        st.abortedForScroll = true;
        return;
      }
      if (dx > 8 && dx > dy * 1.3) {
        clearHold();
        st.locked = true;
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // Ignore
        }
        triggerHaptic('selection');
      } else {
        return;
      }
    }

    cbRef.current(e.clientX - st.rectLeft, st.rectWidth, true);
  }, []);

  const onPointerUp = useCallback(
    (e: React.PointerEvent<HTMLCanvasElement>) => {
      if (e.pointerType === 'touch') {
        releaseTouch(e);
      }
    },
    [releaseTouch]
  );

  const onPointerCancel = useCallback(
    (e: React.PointerEvent<HTMLCanvasElement>) => {
      releaseTouch(e);
    },
    [releaseTouch]
  );

  const onPointerLeave = useCallback(
    (e: React.PointerEvent<HTMLCanvasElement>) => {
      if (e.pointerType !== 'touch') {
        cbRef.current(null, stRef.current.rectWidth, false);
      }
    },
    []
  );

  return { onPointerDown, onPointerMove, onPointerUp, onPointerCancel, onPointerLeave };
}

// ============================================================================
// 1. Price + GARCH(1,1) Cone + Volume Profile + Session VWAP Canvas
// ============================================================================

interface PriceAnimState {
  symbol?: string;
  minP: number;
  maxP: number;
  lastClose: number;
  lastHigh: number;
  lastLow: number;
  coneUpper1: number[];
  coneLower1: number[];
  coneUpper2: number[];
  coneLower2: number[];
}

export const PriceConeCanvas: React.FC<{
  symbol?: string;
  candles: Candle[];
  cone: GarchConePoint[];
  liqClusters: LiqCluster[];
  vwapSeries?: number[];
  showVwap?: boolean;
  structure?: StructureMetrics;
}> = React.memo(({ symbol, candles, cone, liqClusters, vwapSeries = [], showVwap = true, structure }) => {
  const id = useId();
  const ref = useRef<HTMLCanvasElement | null>(null);
  const { envRef, tick: resizeTick } = useCanvasEnv(ref);
  const prevRef = useRef<PriceAnimState | null>(null);
  const hoverIdxRef = useRef<number | null>(null);
  const drawLatestRef = useRef<(() => void) | null>(null);
  const [hud, setHud] = useState<{ text: string; alignRight: boolean } | null>(null);

  const visibleRef = useRef<Candle[]>([]);
  const coneLenRef = useRef(cone.length);
  coneLenRef.current = cone.length;

  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    const count = envRef.current.width < 460 ? 38 : 64;
    const visible = candles.slice(-count);
    visibleRef.current = visible;
    if (visible.length < 2) return;

    const visibleVwap = vwapSeries.slice(-visible.length);
    const h = 292;
    const padL = 8;
    const padR = 66;
    const padT = 18;
    const padB = 24;

    let targetMinP = Infinity;
    let targetMaxP = -Infinity;
    for (const c of visible) {
      if (c.low < targetMinP) targetMinP = c.low;
      if (c.high > targetMaxP) targetMaxP = c.high;
    }
    for (const pt of cone) {
      if (pt.lower2s < targetMinP) targetMinP = pt.lower2s;
      if (pt.upper2s > targetMaxP) targetMaxP = pt.upper2s;
    }

    const lastC = visible[visible.length - 1];
    const target: PriceAnimState = {
      symbol,
      minP: targetMinP,
      maxP: targetMaxP,
      lastClose: lastC.close,
      lastHigh: lastC.high,
      lastLow: lastC.low,
      coneUpper1: cone.map((p) => p.upper1s),
      coneLower1: cone.map((p) => p.lower1s),
      coneUpper2: cone.map((p) => p.upper2s),
      coneLower2: cone.map((p) => p.lower2s),
    };

    const prev = prevRef.current;
    const symbolSwitched =
      !prev ||
      prev.symbol !== symbol ||
      Math.abs(target.lastClose - prev.lastClose) / Math.max(1e-6, prev.lastClose) > 0.2;

    const from: PriceAnimState = symbolSwitched ? target : prev;
    const tickIdxs = [0, Math.floor(visible.length / 2), visible.length - 1];
    const timeLabels = tickIdxs.map((ti) => (visible[ti] ? fmtTimeHm(visible[ti].openTime) : ''));
    const u1Buf = new Array<number>(target.coneUpper1.length);
    const l1Buf = new Array<number>(target.coneLower1.length);
    const u2Buf = new Array<number>(target.coneUpper2.length);
    const l2Buf = new Array<number>(target.coneLower2.length);

    const drawFrame = (eased: number) => {
      const { width: w, dpr, palette: pal } = envRef.current;
      const ctx = prepareCanvas(canvas, w, h, dpr);
      if (!ctx) return;
      ctx.clearRect(0, 0, w, h);

      const plotW = Math.max(40, w - padL - padR);
      const plotH = h - padT - padB;
      const totalCols = visible.length + cone.length;
      const colW = plotW / Math.max(1, totalCols);

      const curMinP = lerp(from.minP, target.minP, eased);
      const curMaxP = lerp(from.maxP, target.maxP, eased);
      const curLastClose = lerp(from.lastClose, target.lastClose, eased);
      const curLastHigh = lerp(from.lastHigh, target.lastHigh, eased);
      const curLastLow = lerp(from.lastLow, target.lastLow, eased);
      const curU1 = lerpArrayInto(from.coneUpper1, target.coneUpper1, eased, u1Buf);
      const curL1 = lerpArrayInto(from.coneLower1, target.coneLower1, eased, l1Buf);
      const curU2 = lerpArrayInto(from.coneUpper2, target.coneUpper2, eased, u2Buf);
      const curL2 = lerpArrayInto(from.coneLower2, target.coneLower2, eased, l2Buf);

      const span = Math.max(1e-6, curMaxP - curMinP);
      const yOf = (p: number) => padT + ((curMaxP - p) / span) * plotH;

      // Grid lines & right price axis
      ctx.strokeStyle = pal.gridLine;
      ctx.lineWidth = 1;
      ctx.font = AXIS_FONT;
      for (let i = 0; i <= 4; i++) {
        const yy = padT + (plotH * i) / 4;
        ctx.beginPath();
        ctx.moveTo(padL, yy);
        ctx.lineTo(w - padR, yy);
        ctx.stroke();

        const priceLabel = curMaxP - (span * i) / 4;
        ctx.fillStyle = pal.textSecondary;
        ctx.fillText(priceLabel.toFixed(priceLabel > 100 ? 1 : 3), w - padR + 6, yy + 3.5);
      }

      // Bottom time axis (3 clean HH:MM labels, precomputed outside rAF)
      ctx.fillStyle = pal.textSecondary;
      ctx.font = AXIS_FONT;
      for (let k = 0; k < tickIdxs.length; k++) {
        const label = timeLabels[k];
        if (!label) continue;
        const tx = padL + tickIdxs[k] * colW + colW * 0.5;
        const tw = ctx.measureText(label).width;
        ctx.fillText(label, Math.max(padL, Math.min(w - padR - tw, tx - tw / 2)), h - 6);
      }

      // Volume Profile horizontal histogram (16 price buckets, zero-alloc Float64Array)
      vpScratch.fill(0);
      for (let i = 0; i < visible.length; i++) {
        const c = visible[i];
        const bIdx = Math.min(
          VP_BUCKETS - 1,
          Math.max(0, Math.floor(((c.close - curMinP) / span) * VP_BUCKETS))
        );
        vpScratch[bIdx] += c.volume;
      }
      let maxVp = 1e-6;
      for (let b = 0; b < VP_BUCKETS; b++) {
        if (vpScratch[b] > maxVp) maxVp = vpScratch[b];
      }
      const bucketH = plotH / VP_BUCKETS;
      ctx.fillStyle = pal.isDark ? 'rgba(148, 163, 184, 0.16)' : 'rgba(15, 23, 42, 0.10)';
      for (let b = 0; b < VP_BUCKETS; b++) {
        const bw = (vpScratch[b] / maxVp) * (plotW * 0.22);
        const by = padT + plotH - (b + 1) * bucketH;
        ctx.fillRect(w - padR - bw, by + 1, bw, Math.max(2, bucketH - 2));
      }

      // Causal Volume Profile Value Area (VAH/VAL) & POC overlay (Module B StructureEngine)
      if (structure && structure.volumeProfile.poc > 0) {
        const { poc, vah, val } = structure.volumeProfile;
        if (vah > val && vah >= curMinP && val <= curMaxP) {
          const yTop = Math.max(padT, yOf(Math.min(curMaxP, vah)));
          const yBot = Math.min(h - padB, yOf(Math.max(curMinP, val)));
          if (yBot > yTop) {
            ctx.fillStyle = pal.isDark
              ? 'rgba(124, 122, 255, 0.06)'
              : 'rgba(67, 56, 202, 0.05)';
            ctx.fillRect(padL, yTop, plotW, yBot - yTop);
          }
        }
        if (poc >= curMinP && poc <= curMaxP) {
          const py = yOf(poc);
          ctx.save();
          ctx.strokeStyle = pal.isDark ? '#7c7aff' : '#4338ca';
          ctx.globalAlpha = 0.72;
          ctx.lineWidth = 1.25;
          ctx.setLineDash([5, 4]);
          ctx.beginPath();
          ctx.moveTo(padL, py);
          ctx.lineTo(w - padR, py);
          ctx.stroke();
          ctx.restore();
        }
      }

      // Liquidation Magnet horizontal bands
      for (const liq of liqClusters) {
        if (liq.price < curMinP || liq.price > curMaxP) continue;
        const ly = yOf(liq.price);
        ctx.fillStyle =
          liq.side === 'short' ? 'rgba(217, 45, 32, 0.14)' : 'rgba(15, 138, 75, 0.14)';
        ctx.fillRect(padL, ly - 2, plotW, 4);
      }

      // GARCH(1,1) 2-sigma and 1-sigma forecast cone
      if (cone.length > 0 && curU2.length === cone.length) {
        const startX = padL + (visible.length - 1) * colW + colW * 0.5;
        const endX = startX + cone.length * colW;
        const coneGrad2 = ctx.createLinearGradient(startX, 0, endX, 0);
        coneGrad2.addColorStop(0, 'rgba(56, 152, 255, 0.22)');
        coneGrad2.addColorStop(1, 'rgba(56, 152, 255, 0.04)');

        ctx.beginPath();
        ctx.moveTo(startX, yOf(curLastClose));
        for (let idx = 0; idx < curU2.length; idx++) {
          ctx.lineTo(startX + (idx + 1) * colW, yOf(curU2[idx]));
        }
        for (let idx = curL2.length - 1; idx >= 0; idx--) {
          ctx.lineTo(startX + (idx + 1) * colW, yOf(curL2[idx]));
        }
        ctx.closePath();
        ctx.fillStyle = coneGrad2;
        ctx.fill();

        const coneGrad1 = ctx.createLinearGradient(startX, 0, endX, 0);
        coneGrad1.addColorStop(0, 'rgba(79, 209, 255, 0.26)');
        coneGrad1.addColorStop(1, 'rgba(79, 209, 255, 0.08)');

        ctx.beginPath();
        ctx.moveTo(startX, yOf(curLastClose));
        for (let idx = 0; idx < curU1.length; idx++) {
          ctx.lineTo(startX + (idx + 1) * colW, yOf(curU1[idx]));
        }
        for (let idx = curL1.length - 1; idx >= 0; idx--) {
          ctx.lineTo(startX + (idx + 1) * colW, yOf(curL1[idx]));
        }
        ctx.closePath();
        ctx.fillStyle = coneGrad1;
        ctx.fill();
      }

      // Candlesticks (rounded crisp bodies)
      for (let i = 0; i < visible.length; i++) {
        const c = visible[i];
        const isLast = i === visible.length - 1;
        const closeP = isLast ? curLastClose : c.close;
        const highP = isLast ? Math.max(curLastHigh, c.open, closeP) : c.high;
        const lowP = isLast ? Math.min(curLastLow, c.open, closeP) : c.low;

        const x = padL + i * colW + colW * 0.5;
        const isUp = closeP >= c.open;
        const color = isUp ? pal.green : pal.red;
        ctx.strokeStyle = color;
        ctx.fillStyle = color;
        ctx.lineWidth = 1.25;
        ctx.beginPath();
        ctx.moveTo(x, yOf(highP));
        ctx.lineTo(x, yOf(lowP));
        ctx.stroke();

        const top = yOf(Math.max(c.open, closeP));
        const bot = yOf(Math.min(c.open, closeP));
        const bodyW = Math.max(2.5, colW * 0.62);
        const bodyH = Math.max(1.8, bot - top);
        ctx.beginPath();
        ctx.roundRect(x - bodyW / 2, top, bodyW, bodyH, Math.min(1.5, bodyW * 0.3));
        ctx.fill();
      }

      // Live price laser + beacon + right-axis badge
      const liveX = padL + (visible.length - 1) * colW + colW * 0.5;
      const liveY = yOf(curLastClose);
      const liveColor = curLastClose >= lastC.open ? pal.green : pal.red;

      ctx.save();
      ctx.strokeStyle = liveColor;
      ctx.globalAlpha = 0.45;
      ctx.lineWidth = 1;
      ctx.setLineDash([2, 3]);
      ctx.beginPath();
      ctx.moveTo(liveX, liveY);
      ctx.lineTo(w - padR, liveY);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.restore();

      ctx.save();
      ctx.fillStyle = liveColor;
      ctx.globalAlpha = 0.25;
      ctx.beginPath();
      ctx.arc(liveX, liveY, 6, 0, Math.PI * 2);
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.beginPath();
      ctx.arc(liveX, liveY, 2.7, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      const liveTxt = curLastClose.toFixed(curLastClose > 100 ? 1 : 3);
      const pillY = Math.max(padT, Math.min(h - padB - 16, liveY - 8.5));
      ctx.fillStyle = liveColor;
      ctx.beginPath();
      ctx.roundRect(w - padR + 2, pillY, padR - 4, 17, 5);
      ctx.fill();
      ctx.fillStyle = pal.badgeText;
      ctx.font = BADGE_FONT;
      ctx.fillText(liveTxt, w - padR + 6, pillY + 12);

      // Session VWAP curve overlay
      if (showVwap && visibleVwap.length === visible.length) {
        ctx.beginPath();
        for (let i = 0; i < visibleVwap.length; i++) {
          const x = padL + i * colW + colW * 0.5;
          const y = yOf(visibleVwap[i]);
          if (i === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = pal.amber;
        ctx.lineWidth = 1.8;
        ctx.setLineDash([4, 3]);
        ctx.stroke();
        ctx.setLineDash([]);
      }

      // Zero-lag Crosshair Overlay
      const hIdx = hoverIdxRef.current;
      if (hIdx !== null && hIdx >= 0 && hIdx < visible.length) {
        const c = visible[hIdx];
        const cp = hIdx === visible.length - 1 ? curLastClose : c.close;
        const cx = padL + hIdx * colW + colW * 0.5;
        const cy = yOf(cp);

        ctx.save();
        ctx.globalAlpha = 0.6;
        ctx.strokeStyle = pal.textPrimary;
        ctx.lineWidth = 1;
        ctx.setLineDash([3, 3]);
        ctx.beginPath();
        ctx.moveTo(cx, padT);
        ctx.lineTo(cx, h - padB);
        ctx.moveTo(padL, cy);
        ctx.lineTo(w - padR, cy);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.globalAlpha = 1;
        ctx.fillStyle = pal.blue;
        ctx.beginPath();
        ctx.arc(cx, cy, 4, 0, Math.PI * 2);
        ctx.fill();

        // Right-axis scrub price badge
        const scrubPillY = Math.max(padT, Math.min(h - padB - 16, cy - 8.5));
        ctx.fillStyle = pal.blue;
        ctx.beginPath();
        ctx.roundRect(w - padR + 2, scrubPillY, padR - 4, 17, 5);
        ctx.fill();
        ctx.fillStyle = pal.badgeText;
        ctx.font = BADGE_FONT;
        ctx.fillText(cp.toFixed(cp > 100 ? 1 : 3), w - padR + 6, scrubPillY + 12);
        ctx.restore();
      }

      prevRef.current = {
        symbol,
        minP: curMinP,
        maxP: curMaxP,
        lastClose: curLastClose,
        lastHigh: curLastHigh,
        lastLow: curLastLow,
        coneUpper1: curU1,
        coneLower1: curL1,
        coneUpper2: curU2,
        coneLower2: curL2,
      };
    };

    drawLatestRef.current = () => drawFrame(1);

    // Synchronous initial draw on mount/symbol switch so View Transitions capture painted pixels
    if (symbolSwitched) {
      drawFrame(1);
    } else {
      startSharedTween(`price-${id}`, 175, drawFrame);
    }

    return () => cancelSharedTween(`price-${id}`);
  }, [symbol, candles, cone, liqClusters, vwapSeries, showVwap, structure, resizeTick, id, envRef]);

  const scrubBind = useCanvasScrub((localX, width, isTouch) => {
    const visible = visibleRef.current;
    if (localX === null || visible.length < 2) {
      if (hoverIdxRef.current !== null) {
        hoverIdxRef.current = null;
        setHud(null);
        drawLatestRef.current?.();
      }
      return;
    }
    const padL = 8;
    const padR = 66;
    const plotW = Math.max(40, width - padL - padR);
    const totalCols = visible.length + coneLenRef.current;
    const rawIdx = Math.floor(((localX - padL) / plotW) * totalCols);
    const idx = rawIdx >= 0 && rawIdx < visible.length ? rawIdx : null;

    if (idx !== hoverIdxRef.current) {
      if (isTouch && idx !== null && hoverIdxRef.current !== null) {
        triggerHaptic('selection');
      }
      hoverIdxRef.current = idx;
      if (idx !== null) {
        const c = visible[idx];
        const digits = c.close > 100 ? 1 : 3;
        const pct = c.open > 0 ? ((c.close - c.open) / c.open) * 100 : 0;
        setHud({
          text: `${fmtTimeHm(c.openTime)} · O ${c.open.toFixed(digits)} H ${c.high.toFixed(digits)} L ${c.low.toFixed(digits)} C ${c.close.toFixed(digits)} (${fmtSigned(pct, 2)}%)`,
          alignRight: localX < width * 0.45,
        });
      } else {
        setHud(null);
      }
      drawLatestRef.current?.();
    }
  });

  return (
    <div className="canvas-wrap">
      {hud && (
        <div className={`tabular chart-hud-pill ${hud.alignRight ? 'align-right' : ''}`}>
          {hud.text}
        </div>
      )}
      <canvas ref={ref} style={{ height: 292 }} {...scrubBind} />
    </div>
  );
});

// ============================================================================
// 2. Smooth L2 Order Book Depth & Stoikov Microprice Canvas (Interactive!)
// ============================================================================

interface DepthAnimState {
  symbol?: string;
  minP: number;
  maxP: number;
  maxQ: number;
  microprice: number;
  bidX: number[];
  bidQ: number[];
  askX: number[];
  askQ: number[];
}

function resampleDepth(
  levels: { price: number; cumQty: number }[],
  count: number
): { xs: number[]; qs: number[] } {
  const xs = new Array<number>(count);
  const qs = new Array<number>(count);
  const last = levels.length - 1;
  for (let i = 0; i < count; i++) {
    const pos = last <= 0 ? 0 : (i / (count - 1)) * last;
    const lo = Math.floor(pos);
    const hi = Math.min(last, Math.ceil(pos));
    const frac = pos - lo;
    xs[i] = lerp(levels[lo].price, levels[hi].price, frac);
    qs[i] = lerp(levels[lo].cumQty, levels[hi].cumQty, frac);
  }
  return { xs, qs };
}

export const OrderBookCanvas: React.FC<{ symbol?: string; book: OrderBookMetrics }> = React.memo(({
  symbol,
  book,
}) => {
  const id = useId();
  const ref = useRef<HTMLCanvasElement | null>(null);
  const { envRef, tick: resizeTick } = useCanvasEnv(ref);
  const prevRef = useRef<DepthAnimState | null>(null);
  const scrubXRef = useRef<number | null>(null);
  const drawLatestRef = useRef<(() => void) | null>(null);
  const [hud, setHud] = useState<{ text: string; alignRight: boolean } | null>(null);

  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    const bids = [...book.bidsCurve].reverse();
    const asks = book.asksCurve;
    if (bids.length === 0 || asks.length === 0) return;

    const SAMPLES = 28;
    const rb = resampleDepth(bids, SAMPLES);
    const ra = resampleDepth(asks, SAMPLES);
    const target: DepthAnimState = {
      symbol,
      minP: bids[0].price,
      maxP: asks[asks.length - 1].price,
      maxQ: Math.max(bids[0]?.cumQty || 1, asks[asks.length - 1]?.cumQty || 1, 1e-6),
      microprice: book.microprice,
      bidX: rb.xs,
      bidQ: rb.qs,
      askX: ra.xs,
      askQ: ra.qs,
    };

    const prev = prevRef.current;
    const snap = !prev || prev.symbol !== symbol;
    const from: DepthAnimState = snap ? target : prev;
    const h = 216;
    const bidXBuf = new Array<number>(SAMPLES);
    const bidQBuf = new Array<number>(SAMPLES);
    const askXBuf = new Array<number>(SAMPLES);
    const askQBuf = new Array<number>(SAMPLES);

    const drawFrame = (eased: number) => {
      const { width: w, dpr, palette: pal } = envRef.current;
      const ctx = prepareCanvas(canvas, w, h, dpr);
      if (!ctx) return;
      ctx.clearRect(0, 0, w, h);

      const curMinP = lerp(from.minP, target.minP, eased);
      const curMaxP = lerp(from.maxP, target.maxP, eased);
      const curMaxQ = lerp(from.maxQ, target.maxQ, eased);
      const curMicro = lerp(from.microprice, target.microprice, eased);
      const curBidX = lerpArrayInto(from.bidX, target.bidX, eased, bidXBuf);
      const curBidQ = lerpArrayInto(from.bidQ, target.bidQ, eased, bidQBuf);
      const curAskX = lerpArrayInto(from.askX, target.askX, eased, askXBuf);
      const curAskQ = lerpArrayInto(from.askQ, target.askQ, eased, askQBuf);

      const span = Math.max(1e-6, curMaxP - curMinP);
      const padB = 24;
      const padT = 18;
      const plotH = h - padB - padT;
      const xOf = (p: number) => ((p - curMinP) / span) * (w - 16) + 8;
      const yOf = (q: number) => padT + (1 - Math.min(1.04, q / Math.max(1e-6, curMaxQ))) * plotH;

      // Subtle depth grid & Y labels
      ctx.strokeStyle = pal.gridLine;
      ctx.lineWidth = 1;
      ctx.font = AXIS_FONT;
      for (let g = 0; g <= 2; g++) {
        const yy = padT + (plotH * g) / 2;
        ctx.beginPath();
        ctx.moveTo(8, yy);
        ctx.lineTo(w - 8, yy);
        ctx.stroke();
        const qVal = curMaxQ * (1 - g / 2);
        if (g < 2) {
          ctx.fillStyle = pal.textSecondary;
          ctx.fillText(fmtCompact(qVal, 1).replace(/^\+/, ''), 10, yy - 3);
        }
      }

      // Bids area
      const bidGrad = ctx.createLinearGradient(0, padT, 0, h - padB);
      bidGrad.addColorStop(0, pal.greenSoft);
      bidGrad.addColorStop(1, pal.greenFade);
      ctx.beginPath();
      ctx.moveTo(xOf(curBidX[0]), h - padB);
      for (let i = 0; i < curBidX.length; i++) ctx.lineTo(xOf(curBidX[i]), yOf(curBidQ[i]));
      ctx.lineTo(xOf(curBidX[curBidX.length - 1]), h - padB);
      ctx.closePath();
      ctx.fillStyle = bidGrad;
      ctx.fill();
      ctx.strokeStyle = pal.green;
      ctx.lineWidth = 2;
      ctx.stroke();

      // Asks area
      const askGrad = ctx.createLinearGradient(0, padT, 0, h - padB);
      askGrad.addColorStop(0, pal.redSoft);
      askGrad.addColorStop(1, pal.redFade);
      ctx.beginPath();
      ctx.moveTo(xOf(curAskX[0]), h - padB);
      for (let i = 0; i < curAskX.length; i++) ctx.lineTo(xOf(curAskX[i]), yOf(curAskQ[i]));
      ctx.lineTo(xOf(curAskX[curAskX.length - 1]), h - padB);
      ctx.closePath();
      ctx.fillStyle = askGrad;
      ctx.fill();
      ctx.strokeStyle = pal.red;
      ctx.lineWidth = 2;
      ctx.stroke();

      // Gliding Microprice laser line + spread badge
      const mx = Math.max(10, Math.min(w - 10, xOf(curMicro)));
      ctx.strokeStyle = pal.cyan;
      ctx.lineWidth = 1.5;
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(mx, padT);
      ctx.lineTo(mx, h - padB);
      ctx.stroke();
      ctx.setLineDash([]);

      ctx.fillStyle = pal.cyan;
      ctx.beginPath();
      ctx.arc(mx, h - padB, 3.2, 0, Math.PI * 2);
      ctx.fill();

      // Interactive scrub crosshair
      const sx = scrubXRef.current;
      if (sx !== null) {
        const clampedX = Math.max(8, Math.min(w - 8, sx));
        const priceAtX = curMinP + ((clampedX - 8) / Math.max(1, w - 16)) * span;
        const isBidSide = priceAtX <= curMicro;
        const arrX = isBidSide ? curBidX : curAskX;
        const arrQ = isBidSide ? curBidQ : curAskQ;
        let bestI = 0;
        let bestDist = Infinity;
        for (let i = 0; i < arrX.length; i++) {
          const d = Math.abs(arrX[i] - priceAtX);
          if (d < bestDist) {
            bestDist = d;
            bestI = i;
          }
        }
        const cy = yOf(arrQ[bestI]);
        ctx.save();
        ctx.strokeStyle = isBidSide ? pal.green : pal.red;
        ctx.globalAlpha = 0.65;
        ctx.setLineDash([3, 3]);
        ctx.beginPath();
        ctx.moveTo(clampedX, padT);
        ctx.lineTo(clampedX, h - padB);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.globalAlpha = 1;
        ctx.fillStyle = isBidSide ? pal.green : pal.red;
        ctx.beginPath();
        ctx.arc(clampedX, cy, 4.5, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      // Bottom price axis labels
      ctx.fillStyle = pal.textSecondary;
      ctx.font = AXIS_FONT;
      ctx.fillText(curMinP.toFixed(curMinP > 100 ? 1 : 3), 8, h - 6);
      const midStr = `μ ${curMicro.toFixed(curMicro > 100 ? 1 : 3)}`;
      ctx.fillStyle = pal.cyan;
      ctx.fillText(midStr, Math.min(w - 85, Math.max(58, mx - 28)), h - 6);
      ctx.fillStyle = pal.textSecondary;
      const maxStr = curMaxP.toFixed(curMaxP > 100 ? 1 : 3);
      ctx.fillText(maxStr, w - ctx.measureText(maxStr).width - 8, h - 6);

      prevRef.current = {
        symbol,
        minP: curMinP,
        maxP: curMaxP,
        maxQ: curMaxQ,
        microprice: curMicro,
        bidX: curBidX,
        bidQ: curBidQ,
        askX: curAskX,
        askQ: curAskQ,
      };
    };

    drawLatestRef.current = () => drawFrame(1);
    if (snap) drawFrame(1);
    else startSharedTween(`book-${id}`, 175, drawFrame);
    return () => cancelSharedTween(`book-${id}`);
  }, [symbol, book, resizeTick, id, envRef]);

  const scrubBind = useCanvasScrub((localX, width) => {
    const st = prevRef.current;
    if (localX === null || !st) {
      if (scrubXRef.current !== null) {
        scrubXRef.current = null;
        setHud(null);
        drawLatestRef.current?.();
      }
      return;
    }
    scrubXRef.current = localX;
    const clampedX = Math.max(8, Math.min(width - 8, localX));
    const span = Math.max(1e-6, st.maxP - st.minP);
    const priceAtX = st.minP + ((clampedX - 8) / Math.max(1, width - 16)) * span;
    const isBid = priceAtX <= st.microprice;
    const arrX = isBid ? st.bidX : st.askX;
    const arrQ = isBid ? st.bidQ : st.askQ;
    let bestI = 0;
    let bestD = Infinity;
    for (let i = 0; i < arrX.length; i++) {
      const d = Math.abs(arrX[i] - priceAtX);
      if (d < bestD) {
        bestD = d;
        bestI = i;
      }
    }
    const distBps = st.microprice > 0 ? ((arrX[bestI] - st.microprice) / st.microprice) * 10_000 : 0;
    setHud({
      text: `${isBid ? 'BID' : 'ASK'} ${fmtUsd(arrX[bestI], arrX[bestI] > 100 ? 1 : 3)} (${fmtSigned(distBps, 1)} bps) · Глуб. ${arrQ[bestI].toFixed(2)}`,
      alignRight: localX < width * 0.45,
    });
    drawLatestRef.current?.();
  });

  return (
    <div className="canvas-wrap">
      {hud && (
        <div className={`tabular chart-hud-pill ${hud.alignRight ? 'align-right' : ''}`}>
          {hud.text}
        </div>
      )}
      <canvas ref={ref} style={{ height: 216 }} {...scrubBind} />
    </div>
  );
});

// ============================================================================
// 3. Smooth FFT Spectral Density Bars Canvas (Interactive!)
// ============================================================================

export const FftSpectrumCanvas: React.FC<{ symbol?: string; bins: FftBin[] }> = React.memo(({
  symbol,
  bins,
}) => {
  const id = useId();
  const ref = useRef<HTMLCanvasElement | null>(null);
  const { envRef, tick: resizeTick } = useCanvasEnv(ref);
  const prevPowersRef = useRef<{ symbol?: string; norm: number[] }>({ symbol, norm: [] });
  const hoverBarRef = useRef<number | null>(null);
  const drawLatestRef = useRef<(() => void) | null>(null);
  const [hud, setHud] = useState<{ text: string; alignRight: boolean } | null>(null);

  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas || bins.length === 0) return;

    const maxP = Math.max(...bins.map((b) => b.power), 1e-6);
    const targetNorm = bins.map((b) => b.power / maxP);
    const snap =
      prevPowersRef.current.norm.length !== targetNorm.length ||
      prevPowersRef.current.symbol !== symbol;
    const fromNorm = snap ? targetNorm : prevPowersRef.current.norm;

    const h = 158;
    const curBuf = new Array<number>(targetNorm.length);
    const drawFrame = (eased: number) => {
      const { width: w, dpr, palette: pal } = envRef.current;
      const ctx = prepareCanvas(canvas, w, h, dpr);
      if (!ctx) return;
      ctx.clearRect(0, 0, w, h);

      const cur = lerpArrayInto(fromNorm, targetNorm, eased, curBuf);
      const barW = (w - 16) / bins.length;
      let peakIdx = 0;
      for (let i = 1; i < cur.length; i++) {
        if (cur[i] > cur[peakIdx]) peakIdx = i;
      }

      for (let i = 0; i < cur.length; i++) {
        const norm = cur[i];
        const bh = Math.max(2, norm * (h - 34));
        const x = 8 + i * barW;
        const bw = Math.max(2.5, barW - 3);
        const y = h - 20 - bh;
        const isHovered = hoverBarRef.current === i;
        const isPeak = i === peakIdx;
        ctx.fillStyle = isHovered ? pal.amber : isPeak || norm > 0.7 ? pal.cyan : pal.blue;
        ctx.globalAlpha = isHovered ? 1 : isPeak || norm > 0.7 ? 0.95 : 0.62;
        fillRoundedBar(ctx, x + 1, y, bw, bh, 3.5);
      }
      ctx.globalAlpha = 1;

      // Peak label
      const peakX = 8 + peakIdx * barW + barW * 0.5;
      const peakLabel = `★ ${bins[peakIdx].periodBars.toFixed(1)}m`;
      ctx.fillStyle = pal.cyan;
      ctx.font = BADGE_FONT;
      const pw = ctx.measureText(peakLabel).width;
      ctx.fillText(peakLabel, Math.max(8, Math.min(w - pw - 8, peakX - pw / 2)), 12);

      // X-axis ticks
      ctx.fillStyle = pal.textSecondary;
      ctx.font = AXIS_FONT;
      ctx.fillText(`${bins[0].periodBars.toFixed(0)}m`, 8, h - 4);
      const midIdx = Math.floor(bins.length / 2);
      const midTxt = `${bins[midIdx].periodBars.toFixed(1)}m`;
      ctx.fillText(midTxt, w / 2 - ctx.measureText(midTxt).width / 2, h - 4);
      const lastPeriod = `${bins[bins.length - 1].periodBars.toFixed(1)}m`;
      ctx.fillText(lastPeriod, w - ctx.measureText(lastPeriod).width - 8, h - 4);

      prevPowersRef.current = { symbol, norm: cur };
    };

    drawLatestRef.current = () => drawFrame(1);
    if (snap) drawFrame(1);
    else startSharedTween(`fft-${id}`, 185, drawFrame);
    return () => cancelSharedTween(`fft-${id}`);
  }, [symbol, bins, resizeTick, id, envRef]);

  const scrubBind = useCanvasScrub((localX, width, isTouch) => {
    if (localX === null || bins.length === 0) {
      if (hoverBarRef.current !== null) {
        hoverBarRef.current = null;
        setHud(null);
        drawLatestRef.current?.();
      }
      return;
    }
    const barW = (width - 16) / bins.length;
    const raw = Math.floor((localX - 8) / Math.max(1, barW));
    const idx = raw >= 0 && raw < bins.length ? raw : null;
    if (idx !== hoverBarRef.current) {
      if (isTouch && idx !== null && hoverBarRef.current !== null) triggerHaptic('selection');
      hoverBarRef.current = idx;
      if (idx !== null) {
        const b = bins[idx];
        setHud({
          text: `Цикл ${b.periodBars.toFixed(1)} бар · Энергия ${(b.power * 100).toFixed(1)}%`,
          alignRight: localX < width * 0.45,
        });
      } else {
        setHud(null);
      }
      drawLatestRef.current?.();
    }
  });

  return (
    <div className="canvas-wrap">
      {hud && (
        <div className={`tabular chart-hud-pill ${hud.alignRight ? 'align-right' : ''}`}>
          {hud.text}
        </div>
      )}
      <canvas ref={ref} style={{ height: 158 }} {...scrubBind} />
    </div>
  );
});

// ============================================================================
// 4. Smooth StatArb Spread Z-Score Canvas (Interactive!)
// ============================================================================

export const SpreadZCanvas: React.FC<{ pairKey?: string; zHistory: number[] }> = React.memo(({
  pairKey,
  zHistory,
}) => {
  const id = useId();
  const ref = useRef<HTMLCanvasElement | null>(null);
  const { envRef, tick: resizeTick } = useCanvasEnv(ref);
  const prevRef = useRef<{ pairKey?: string; vals: number[] }>({ pairKey, vals: [] });
  const hoverIdxRef = useRef<number | null>(null);
  const drawLatestRef = useRef<(() => void) | null>(null);
  const [hud, setHud] = useState<{ text: string; alignRight: boolean } | null>(null);

  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas || zHistory.length < 2) return;

    const snap =
      prevRef.current.vals.length !== zHistory.length || prevRef.current.pairKey !== pairKey;
    const from = snap ? zHistory : prevRef.current.vals;

    const h = 166;
    const curBuf = new Array<number>(zHistory.length);
    const drawFrame = (eased: number) => {
      const { width: w, dpr, palette: pal } = envRef.current;
      const ctx = prepareCanvas(canvas, w, h, dpr);
      if (!ctx) return;
      ctx.clearRect(0, 0, w, h);

      const cur = lerpArrayInto(from, zHistory, eased, curBuf);
      const padR = 38;
      const yOf = (z: number) => 14 + ((3.5 - Math.max(-3.5, Math.min(3.5, z))) / 7.0) * (h - 28);

      // Danger excursion bands (> +2σ and < -2σ)
      ctx.fillStyle = pal.isDark ? 'rgba(255, 202, 40, 0.07)' : 'rgba(181, 93, 8, 0.08)';
      ctx.fillRect(8, 14, w - padR - 8, yOf(2.0) - 14);
      ctx.fillRect(8, yOf(-2.0), w - padR - 8, h - 14 - yOf(-2.0));

      // Zero line
      ctx.strokeStyle = pal.gridLine;
      ctx.lineWidth = 1.2;
      ctx.beginPath();
      ctx.moveTo(8, yOf(0));
      ctx.lineTo(w - padR, yOf(0));
      ctx.stroke();

      // +/- 2 sigma bands
      ctx.strokeStyle = pal.amber;
      ctx.setLineDash([4, 4]);
      ctx.font = AXIS_FONT;
      ctx.fillStyle = pal.amber;
      for (const bound of [2.0, -2.0]) {
        const yy = yOf(bound);
        ctx.beginPath();
        ctx.moveTo(8, yy);
        ctx.lineTo(w - padR, yy);
        ctx.stroke();
        ctx.fillText(bound > 0 ? '+2σ' : '-2σ', w - padR + 5, yy + 3.5);
      }
      ctx.setLineDash([]);
      ctx.fillStyle = pal.textSecondary;
      ctx.fillText('0', w - padR + 12, yOf(0) + 3.5);

      // Z-Score line
      ctx.strokeStyle = pal.cyan;
      ctx.lineWidth = 2.2;
      ctx.beginPath();
      let lastX = 8;
      let lastY = yOf(0);
      for (let i = 0; i < cur.length; i++) {
        const x = 8 + (i / (cur.length - 1)) * (w - padR - 12);
        const y = yOf(cur[i]);
        lastX = x;
        lastY = y;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();

      // Live head dot
      const lastZ = cur[cur.length - 1];
      const dotColor = Math.abs(lastZ) >= 2.0 ? pal.amber : pal.cyan;
      ctx.save();
      ctx.fillStyle = dotColor;
      ctx.globalAlpha = 0.25;
      ctx.beginPath();
      ctx.arc(lastX, lastY, 6, 0, Math.PI * 2);
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.beginPath();
      ctx.arc(lastX, lastY, 3, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // Scrub Crosshair
      const hIdx = hoverIdxRef.current;
      if (hIdx !== null && hIdx >= 0 && hIdx < cur.length) {
        const cx = 8 + (hIdx / (cur.length - 1)) * (w - padR - 12);
        const cy = yOf(cur[hIdx]);
        ctx.save();
        ctx.strokeStyle = pal.textPrimary;
        ctx.globalAlpha = 0.55;
        ctx.setLineDash([3, 3]);
        ctx.beginPath();
        ctx.moveTo(cx, 14);
        ctx.lineTo(cx, h - 14);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.globalAlpha = 1;
        ctx.fillStyle = Math.abs(cur[hIdx]) >= 2.0 ? pal.amber : pal.blue;
        ctx.beginPath();
        ctx.arc(cx, cy, 4.2, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      prevRef.current = { pairKey, vals: cur };
    };

    drawLatestRef.current = () => drawFrame(1);
    if (snap) drawFrame(1);
    else startSharedTween(`spread-${id}`, 175, drawFrame);
    return () => cancelSharedTween(`spread-${id}`);
  }, [pairKey, zHistory, resizeTick, id, envRef]);

  const scrubBind = useCanvasScrub((localX, width, isTouch) => {
    const vals = prevRef.current.vals;
    if (localX === null || vals.length < 2) {
      if (hoverIdxRef.current !== null) {
        hoverIdxRef.current = null;
        setHud(null);
        drawLatestRef.current?.();
      }
      return;
    }
    const padR = 38;
    const plotW = Math.max(20, width - padR - 12);
    const frac = Math.max(0, Math.min(1, (localX - 8) / plotW));
    const idx = Math.round(frac * (vals.length - 1));
    if (idx !== hoverIdxRef.current) {
      if (isTouch && hoverIdxRef.current !== null) triggerHaptic('selection');
      hoverIdxRef.current = idx;
      const z = vals[idx];
      const cue =
        z >= 2.0 ? 'Шорт спреда' : z <= -2.0 ? 'Лонг спреда' : 'В норме';
      setHud({
        text: `Бар -${vals.length - 1 - idx} · Z = ${fmtSigned(z, 2)}σ · ${cue}`,
        alignRight: localX < width * 0.45,
      });
      drawLatestRef.current?.();
    }
  });

  return (
    <div className="canvas-wrap">
      {hud && (
        <div className={`tabular chart-hud-pill ${hud.alignRight ? 'align-right' : ''}`}>
          {hud.text}
        </div>
      )}
      <canvas ref={ref} style={{ height: 166 }} {...scrubBind} />
    </div>
  );
});

// ============================================================================
// 5. Smooth CVD Sparkline Canvas (Interactive!)
// ============================================================================

export const CvdSparkCanvas: React.FC<{ symbol?: string; history: number[] }> = React.memo(({
  symbol,
  history,
}) => {
  const id = useId();
  const ref = useRef<HTMLCanvasElement | null>(null);
  const { envRef, tick: resizeTick } = useCanvasEnv(ref);
  const prevRef = useRef<{ symbol?: string; vals: number[] }>({ symbol, vals: [] });
  const hoverIdxRef = useRef<number | null>(null);
  const drawLatestRef = useRef<(() => void) | null>(null);
  const [hud, setHud] = useState<{ text: string; alignRight: boolean } | null>(null);

  useLayoutEffect(() => {
    const canvas = ref.current;
    if (!canvas || history.length < 2) return;

    const snap =
      prevRef.current.vals.length !== history.length || prevRef.current.symbol !== symbol;
    const from = snap ? history : prevRef.current.vals;

    const h = 88;
    const curBuf = new Array<number>(history.length);
    const drawFrame = (eased: number) => {
      const { width: w, dpr, palette: pal } = envRef.current;
      const ctx = prepareCanvas(canvas, w, h, dpr);
      if (!ctx) return;
      ctx.clearRect(0, 0, w, h);

      const cur = lerpArrayInto(from, history, eased, curBuf);
      let minV = cur[0];
      let maxV = cur[0];
      for (let i = 1; i < cur.length; i++) {
        if (cur[i] < minV) minV = cur[i];
        if (cur[i] > maxV) maxV = cur[i];
      }
      const span = Math.max(1e-6, maxV - minV);
      const up = cur[cur.length - 1] >= cur[0];
      const strokeColor = up ? pal.green : pal.red;
      const yOf = (v: number) => h - 10 - ((v - minV) / span) * (h - 20);

      // Start-of-window dashed baseline
      const baseY = yOf(cur[0]);
      ctx.strokeStyle = pal.gridLine;
      ctx.lineWidth = 1;
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(6, baseY);
      ctx.lineTo(w - 6, baseY);
      ctx.stroke();
      ctx.setLineDash([]);

      // Soft vertical area fill
      const areaGrad = ctx.createLinearGradient(0, 6, 0, h - 6);
      areaGrad.addColorStop(0, up ? pal.greenSoft : pal.redSoft);
      areaGrad.addColorStop(1, up ? pal.greenFade : pal.redFade);

      ctx.beginPath();
      let lastX = 6;
      let lastY = yOf(cur[0]);
      for (let i = 0; i < cur.length; i++) {
        const x = 6 + (i / (cur.length - 1)) * (w - 12);
        const y = yOf(cur[i]);
        lastX = x;
        lastY = y;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = strokeColor;
      ctx.lineWidth = 2;
      ctx.stroke();

      ctx.lineTo(lastX, h - 8);
      ctx.lineTo(6, h - 8);
      ctx.closePath();
      ctx.fillStyle = areaGrad;
      ctx.fill();

      // Live head dot
      ctx.fillStyle = strokeColor;
      ctx.beginPath();
      ctx.arc(lastX, lastY, 2.8, 0, Math.PI * 2);
      ctx.fill();

      // Scrub Crosshair
      const hIdx = hoverIdxRef.current;
      if (hIdx !== null && hIdx >= 0 && hIdx < cur.length) {
        const cx = 6 + (hIdx / (cur.length - 1)) * (w - 12);
        const cy = yOf(cur[hIdx]);
        ctx.save();
        ctx.strokeStyle = pal.textPrimary;
        ctx.globalAlpha = 0.55;
        ctx.setLineDash([2, 2]);
        ctx.beginPath();
        ctx.moveTo(cx, 6);
        ctx.lineTo(cx, h - 6);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.globalAlpha = 1;
        ctx.fillStyle = strokeColor;
        ctx.beginPath();
        ctx.arc(cx, cy, 4, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      prevRef.current = { symbol, vals: cur };
    };

    drawLatestRef.current = () => drawFrame(1);
    if (snap) drawFrame(1);
    else startSharedTween(`cvd-${id}`, 160, drawFrame);
    return () => cancelSharedTween(`cvd-${id}`);
  }, [symbol, history, resizeTick, id, envRef]);

  const scrubBind = useCanvasScrub((localX, width, isTouch) => {
    const vals = prevRef.current.vals;
    if (localX === null || vals.length < 2) {
      if (hoverIdxRef.current !== null) {
        hoverIdxRef.current = null;
        setHud(null);
        drawLatestRef.current?.();
      }
      return;
    }
    const frac = Math.max(0, Math.min(1, (localX - 6) / Math.max(10, width - 12)));
    const idx = Math.round(frac * (vals.length - 1));
    if (idx !== hoverIdxRef.current) {
      if (isTouch && hoverIdxRef.current !== null) triggerHaptic('selection');
      hoverIdxRef.current = idx;
      const delta = vals[idx] - vals[0];
      setHud({
        text: `CVD ${fmtCompact(vals[idx], 2)} (Δ ${fmtCompact(delta, 2)})`,
        alignRight: localX < width * 0.45,
      });
      drawLatestRef.current?.();
    }
  });

  return (
    <div className="canvas-wrap">
      {hud && (
        <div className={`tabular chart-hud-pill ${hud.alignRight ? 'align-right' : ''}`}>
          {hud.text}
        </div>
      )}
      <canvas ref={ref} style={{ height: 88 }} {...scrubBind} />
    </div>
  );
});
