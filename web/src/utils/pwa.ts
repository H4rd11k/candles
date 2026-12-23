import type { MarketStatePayload, SymbolCode, TabId } from '../types/quant';

export interface BeforeInstallPromptEvent extends Event {
  prompt: () => Promise<void>;
  userChoice: Promise<{ outcome: 'accepted' | 'dismissed'; platform: string }>;
}

type InstallListener = (prompt: BeforeInstallPromptEvent | null, installed: boolean) => void;

let deferredPrompt: BeforeInstallPromptEvent | null = null;
let isInstalled = false;
let initialized = false;
const listeners = new Set<InstallListener>();

function emitInstallState() {
  for (const fn of listeners) {
    fn(deferredPrompt, isInstalled);
  }
}

export function initInstallPromptCapture(): void {
  if (initialized || typeof window === 'undefined') return;
  initialized = true;

  if (
    window.matchMedia?.('(display-mode: standalone)').matches ||
    (navigator as Navigator & { standalone?: boolean }).standalone === true
  ) {
    isInstalled = true;
  }

  window.addEventListener('beforeinstallprompt', (e: Event) => {
    e.preventDefault();
    deferredPrompt = e as BeforeInstallPromptEvent;
    emitInstallState();
  });

  window.addEventListener('appinstalled', () => {
    deferredPrompt = null;
    isInstalled = true;
    emitInstallState();
  });
}

export function subscribeInstallPrompt(fn: InstallListener): () => void {
  listeners.add(fn);
  fn(deferredPrompt, isInstalled);
  return () => {
    listeners.delete(fn);
  };
}

export async function triggerPwaInstall(): Promise<'accepted' | 'dismissed' | 'unavailable'> {
  if (!deferredPrompt) return 'unavailable';
  const prompt = deferredPrompt;
  deferredPrompt = null;
  emitInstallState();
  try {
    await prompt.prompt();
    const choice = await prompt.userChoice;
    if (choice.outcome === 'accepted') {
      isInstalled = true;
      emitInstallState();
    }
    return choice.outcome;
  } catch {
    return 'dismissed';
  }
}

/**
 * Android Chrome forbids direct `new Notification()` inside PWAs (throws TypeError).
 * Always route through ServiceWorkerRegistration.showNotification first.
 */
export async function showPlatformNotification(
  title: string,
  body: string,
  tag?: string
): Promise<void> {
  if (typeof window === 'undefined' || !('Notification' in window)) return;
  if (Notification.permission !== 'granted') return;

  try {
    if ('serviceWorker' in navigator) {
      const reg = await navigator.serviceWorker.ready;
      if (reg && typeof reg.showNotification === 'function') {
        await reg.showNotification(title, {
          body,
          icon: '/icons/icon-192.png',
          badge: '/icons/icon-192.png',
          tag,
        });
        return;
      }
    }
  } catch {
    // Fallback to desktop Notification constructor below
  }

  try {
    new Notification(title, { body, icon: '/icons/icon-192.png', tag });
  } catch {
    // Expected on Android browsers without active SW
  }
}

/**
 * Clipboard helper that works both on HTTPS/localhost (Clipboard API)
 * and over HTTP Wi-Fi LAN on Xiaomi (hidden textarea fallback).
 */
export async function copyToClipboardSafe(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below
  }

  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.top = '-9999px';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    const ok = document.execCommand('copy');
    ta.remove();
    return ok;
  } catch {
    return false;
  }
}

// --- HyperOS Background-Kill Resilient State Persistence ---

const UI_PREFS_KEY = 'qp_ui_prefs_v1';
const LAST_SNAP_KEY = 'qp_last_snapshot_v1';

export interface PersistedUiPrefs {
  tab?: TabId;
  symbol?: SymbolCode;
  theme?: 'system' | 'dark' | 'light';
}

export function loadUiPrefs(): PersistedUiPrefs {
  try {
    const raw = localStorage.getItem(UI_PREFS_KEY);
    if (!raw) return {};
    return JSON.parse(raw) as PersistedUiPrefs;
  } catch {
    return {};
  }
}

export function saveUiPrefs(prefs: PersistedUiPrefs): void {
  try {
    localStorage.setItem(UI_PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota or private-mode restrictions
  }
}

export function loadCachedSnapshot(): MarketStatePayload | null {
  try {
    const raw = localStorage.getItem(LAST_SNAP_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as MarketStatePayload;
    if (Array.isArray(parsed?.symbols) && parsed.symbols.length > 0 && parsed.crossAsset) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

let lastSnapPersistMs = 0;

export function saveCachedSnapshotThrottled(payload: MarketStatePayload): void {
  const now = Date.now();
  if (now - lastSnapPersistMs < 4000) return;
  lastSnapPersistMs = now;
  try {
    localStorage.setItem(LAST_SNAP_KEY, JSON.stringify(payload));
  } catch {
    // Ignore quota errors
  }
}
