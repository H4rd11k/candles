import type { WidgetSize } from '../types/quant';

const usdFormatterCache = new Map<number, Intl.NumberFormat>();

function getUsdFormatter(digits: number): Intl.NumberFormat {
  let fmt = usdFormatterCache.get(digits);
  if (!fmt) {
    fmt = new Intl.NumberFormat('en-US', {
      minimumFractionDigits: digits,
      maximumFractionDigits: digits,
    });
    usdFormatterCache.set(digits, fmt);
  }
  return fmt;
}

export function fmtUsd(value: number, digits = 2): string {
  if (!Number.isFinite(value)) return '$0.00';
  const clean = Math.abs(value) < Math.pow(10, -(digits + 1)) ? 0 : value;
  return '$' + getUsdFormatter(digits).format(clean);
}

export function fmtSigned(value: number, digits = 2): string {
  if (!Number.isFinite(value)) return (0).toFixed(digits);
  const eps = 0.5 * Math.pow(10, -digits);
  const clean = Math.abs(value) < eps ? 0 : value;
  const prefix = clean > 0 ? '+' : '';
  return `${prefix}${clean.toFixed(digits)}`;
}

export function fmtCompact(value: number, digits = 1): string {
  if (!Number.isFinite(value)) return '0';
  const abs = Math.abs(value);
  const sign = value > 0 ? '+' : value < 0 ? '-' : '';
  if (abs >= 1_000_000) return `${sign}${(abs / 1_000_000).toFixed(digits)}M`;
  if (abs >= 1_000) return `${sign}${(abs / 1_000).toFixed(digits)}K`;
  return `${sign}${abs.toFixed(digits)}`;
}

export const SIZE_LABEL_RU: Record<WidgetSize, string> = {
  small: '2×2',
  medium: '4×2',
  large: '4×4',
};
