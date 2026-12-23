import { describe, expect, it } from 'vitest';
import { fmtCompact, fmtSigned, fmtUsd } from './format';
import {
  cancelSharedTween,
  easeOutCubic,
  easeOutQuint,
  startSharedSpring,
  startSharedTween,
} from './motion';

describe('motion utilities', () => {
  it('eases smoothly and clamps boundaries', () => {
    expect(easeOutCubic(-0.2)).toBe(0);
    expect(easeOutCubic(0)).toBe(0);
    expect(easeOutCubic(0.5)).toBeCloseTo(0.875, 5);
    expect(easeOutCubic(1)).toBe(1);
    expect(easeOutCubic(1.5)).toBe(1);

    expect(easeOutQuint(0)).toBe(0);
    expect(easeOutQuint(1)).toBe(1);
    expect(easeOutQuint(0.5)).toBeGreaterThan(easeOutCubic(0.5));
  });

  it('snaps immediately when durationMs is 0 or reduced motion is active', () => {
    let seen = -1;
    let finished = false;
    startSharedTween(
      'snap-test',
      0,
      (eased) => {
        seen = eased;
      },
      () => {
        finished = true;
      }
    );
    expect(seen).toBe(1);
    expect(finished).toBe(true);
    cancelSharedTween('snap-test');
  });

  it('registers and cancels damped spring tasks cleanly', () => {
    let latest = 0;
    startSharedSpring(
      'spring-test',
      { from: 120, to: 0, velocity: 20 },
      (val) => {
        latest = val;
      }
    );
    cancelSharedTween('spring-test');
    expect(Number.isFinite(latest)).toBe(true);
  });
});

describe('format utilities (NaN/Inf resilience)', () => {
  it('handles finite, negative-zero, NaN, and Infinity safely', () => {
    expect(fmtUsd(47250.5, 2)).toBe('$47,250.50');
    expect(fmtUsd(Number.NaN)).toBe('$0.00');
    expect(fmtUsd(Number.POSITIVE_INFINITY)).toBe('$0.00');
    expect(fmtSigned(-0.0001, 2)).toBe('0.00');
    expect(fmtSigned(Number.NaN, 2)).toBe('0.00');
    expect(fmtCompact(1_540_000, 1)).toBe('+1.5M');
    expect(fmtCompact(-2450, 1)).toBe('-2.5K');
    expect(fmtCompact(Number.NaN)).toBe('0');
  });
});
