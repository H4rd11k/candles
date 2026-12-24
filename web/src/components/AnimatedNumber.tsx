import React, { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { cancelSharedTween, prefersReducedMotion, startSharedTween } from '../utils/motion';

interface AnimatedNumberProps {
  value: number;
  format: (v: number) => string;
  /** Change this key (e.g. symbol) to snap immediately without counting across assets */
  resetKey?: string;
  durationMs?: number;
  /** Gentle WCAG-safe directional tint highlight on live ticks (throttled >= 500ms, zero reflow) */
  tickFlash?: boolean;
  className?: string;
  style?: React.CSSProperties;
}

/**
 * Zero-flicker numeric tween component:
 * - Captures initial formatted text once so React NEVER overwrites live DOM text back to target before rAF.
 * - Uses WAAPI element.animate() for directional tick tint (0 forced layout reflows!).
 * - Keeps default duration <= 180ms so tweens settle cleanly between 250ms ticks on 120Hz HyperOS displays.
 */
export const AnimatedNumber: React.FC<AnimatedNumberProps> = React.memo(({
  value,
  format,
  resetKey,
  durationMs = 175,
  tickFlash = false,
  className,
  style,
}) => {
  const id = useId();
  const spanRef = useRef<HTMLSpanElement | null>(null);
  const initialTextRef = useRef<string>(format(value));
  const currentRef = useRef<number>(value);
  const lastResetKeyRef = useRef<string | undefined>(resetKey);
  const lastFlashMsRef = useRef<number>(0);
  const formatRef = useRef(format);
  formatRef.current = format;

  useLayoutEffect(() => {
    const el = spanRef.current;
    if (!el) return;
    const contextChanged = lastResetKeyRef.current !== resetKey;
    if (contextChanged) {
      lastResetKeyRef.current = resetKey;
      cancelSharedTween(id);
      currentRef.current = value;
      el.textContent = formatRef.current(value);
    }
  }, [value, resetKey, id]);

  useEffect(() => {
    const el = spanRef.current;
    if (!el) return;

    if (!Number.isFinite(value) || !Number.isFinite(currentRef.current)) {
      cancelSharedTween(id);
      currentRef.current = value;
      el.textContent = formatRef.current(value);
      return;
    }

    const from = currentRef.current;
    const delta = value - from;
    if (Math.abs(delta) < 1e-9) {
      el.textContent = formatRef.current(value);
      return;
    }

    // Subtle WCAG-compliant tick tint via WAAPI (no forced offsetWidth reflow!)
    if (tickFlash && !prefersReducedMotion() && typeof el.animate === 'function') {
      const now = performance.now();
      if (now - lastFlashMsRef.current >= 500) {
        lastFlashMsRef.current = now;
        const tint = delta > 0 ? 'var(--ios-green)' : 'var(--ios-red)';
        try {
          el.animate(
            [
              { color: tint },
              { color: 'inherit' },
            ],
            { duration: 420, easing: 'ease-out' }
          );
        } catch {
          // Ignore if WAAPI not available in test jsdom
        }
      }
    }

    startSharedTween(id, durationMs, (eased) => {
      const v = from + delta * eased;
      currentRef.current = v;
      if (spanRef.current) {
        spanRef.current.textContent = formatRef.current(v);
      }
    });
  }, [value, resetKey, durationMs, tickFlash, id]);

  useEffect(() => {
    return () => {
      cancelSharedTween(id);
    };
  }, [id]);

  return (
    <span
      ref={spanRef}
      className={className ? `tabular ${className}` : 'tabular'}
      style={style}
    >
      {initialTextRef.current}
    </span>
  );
});

// ============================================================================
// SlotNumber: GPU-Composited Mechanical Odometer Ticker for Hero Prices
// ============================================================================

interface SlotNumberProps {
  value: number;
  format: (v: number) => string;
  resetKey?: string;
  className?: string;
  style?: React.CSSProperties;
}

const DIGITS = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

export const SlotNumber: React.FC<SlotNumberProps> = React.memo(({
  value,
  format,
  resetKey,
  className,
  style,
}) => {
  const formatted = format(Number.isFinite(value) ? value : 0);
  const prevResetRef = useRef(resetKey);
  const [snap, setSnap] = useState(false);

  useLayoutEffect(() => {
    if (prevResetRef.current !== resetKey) {
      prevResetRef.current = resetKey;
      setSnap(true);
      const raf = window.requestAnimationFrame(() => setSnap(false));
      return () => window.cancelAnimationFrame(raf);
    }
  }, [resetKey]);

  const chars = Array.from(formatted);
  const totalLen = chars.length;

  return (
    <span
      className={`slot-number tabular ${snap ? 'is-snap' : ''} ${className ?? ''}`}
      style={style}
      aria-label={formatted}
    >
      {chars.map((ch, idx) => {
        const rightIdx = totalLen - 1 - idx;
        if (ch >= '0' && ch <= '9') {
          const d = ch.charCodeAt(0) - 48;
          return (
            <span key={`d-${rightIdx}`} className="slot-digit-window" aria-hidden="true">
              <span
                className="slot-digit-reel"
                style={
                  {
                    '--digit': d,
                    '--reel-delay': `${Math.min(5, rightIdx) * 14}ms`,
                  } as React.CSSProperties
                }
              >
                {DIGITS.map((num) => (
                  <span key={num} className="slot-digit-cell">
                    {num}
                  </span>
                ))}
              </span>
            </span>
          );
        }
        return (
          <span key={`s-${rightIdx}-${ch}`} className="slot-static-char" aria-hidden="true">
            {ch}
          </span>
        );
      })}
    </span>
  );
});

/**
 * Measures the active button inside a .segmented-control container to drive
 * a pure GPU-composited (translate3d + scaleX) sliding Soft Light Glass indicator pill.
 */
export function useSlidingPill(
  containerRef: React.RefObject<HTMLDivElement | null>,
  activeSelectorKey: string | number
): { left: number; width: number; ready: boolean } {
  const [rect, setRect] = useState({ left: 0, width: 0, ready: false });

  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const measure = () => {
      const active = container.querySelector<HTMLElement>('.segmented-btn.active');
      if (!active) return;
      const nextLeft = active.offsetLeft;
      const nextWidth = active.offsetWidth;
      setRect((prev) =>
        prev.ready && Math.abs(prev.left - nextLeft) < 0.5 && Math.abs(prev.width - nextWidth) < 0.5
          ? prev
          : { left: nextLeft, width: nextWidth, ready: true }
      );
    };

    measure();
    let ro: ResizeObserver | undefined;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(measure);
      ro.observe(container);
    }
    return () => ro?.disconnect();
  }, [containerRef, activeSelectorKey]);

  return rect;
}
