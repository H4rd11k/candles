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

/** Adaptive decimal precision for BTC ($47k) down to micro-cap altcoins ($0.000012). */
export function priceDecimals(price: number, explicitPrecision?: number): number {
  if (
    typeof explicitPrecision === 'number' &&
    Number.isFinite(explicitPrecision) &&
    explicitPrecision >= 0
  ) {
    return Math.min(8, Math.max(0, Math.round(explicitPrecision)));
  }
  const abs = Math.abs(price);
  if (!Number.isFinite(abs) || abs === 0) return 2;
  if (abs >= 1000) return 2;
  if (abs >= 10) return 3;
  if (abs >= 1) return 4;
  if (abs >= 0.01) return 5;
  return 6;
}

export function fmtUsd(value: number, digits = 2): string {
  if (!Number.isFinite(value)) return '$0.00';
  const d = Math.min(8, Math.max(0, Math.round(digits)));
  const clean = Math.abs(value) < Math.pow(10, -(d + 1)) ? 0 : value;
  return '$' + getUsdFormatter(d).format(clean);
}

export function fmtPrice(value: number, explicitPrecision?: number): string {
  return fmtUsd(value, priceDecimals(value, explicitPrecision));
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

export function shortSymbolName(symbol: string): string {
  return symbol.replace(/-USDT$/i, '').replace(/USDT$/i, '');
}

export const SIZE_LABEL_RU: Record<WidgetSize, string> = {
  small: '2×2',
  medium: '4×2',
  large: '4×4',
};
