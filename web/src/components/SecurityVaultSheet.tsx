import React, { useEffect, useRef, useState } from 'react';
import {
  Bell,
  ChevronDown,
  Download,
  Eye,
  EyeOff,
  Fingerprint,
  KeyRound,
  Lock,
  LogOut,
  ShieldCheck,
  Unlock,
  Upload,
  X,
} from 'lucide-react';
import {
  authenticateWithPasskey,
  getPasskeyCapabilities,
  registerPasskey,
  type PasskeyCapabilities,
} from '../crypto/passkeys';
import {
  encryptAndSaveVault,
  exportEncryptedVaultRaw,
  hasStoredVault,
  importEncryptedVaultRaw,
  isWebCryptoAvailable,
  unlockStoredVault,
} from '../crypto/vault';
import type { VaultData } from '../types/quant';
import {
  cancelSharedTween,
  closeTopLayerDialog,
  dismissSheetWithMomentum,
  startSharedSpring,
  triggerHaptic,
} from '../utils/motion';

interface Props {
  dialogRef: React.RefObject<HTMLDialogElement | null>;
  vaultUnlocked: boolean;
  vaultData: VaultData;
  onUnlock: (data: VaultData, key: CryptoKey, salt: Uint8Array) => void;
  onLock: () => void;
  onUpdateVaultData: (next: VaultData) => Promise<void> | void;
}

export const SecurityVaultSheet: React.FC<Props> = React.memo(({
  dialogRef,
  vaultUnlocked,
  vaultData,
  onUnlock,
  onLock,
  onUpdateVaultData,
}) => {
  const [passcode, setPasscode] = useState('');
  const [showPass, setShowPass] = useState(false);
  const [isBusy, setIsBusy] = useState(false);
  const [shakeKey, setShakeKey] = useState(0);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [notes, setNotes] = useState(vaultData.privateNotes);
  const [vpinThr, setVpinThr] = useState(vaultData.vpinAlertThreshold);
  const [zThr, setZThr] = useState(vaultData.zScoreAlertThreshold);
  const [notifOn, setNotifOn] = useState(Boolean(vaultData.notificationsEnabled));
  const [caps, setCaps] = useState<PasskeyCapabilities>({
    supported: false,
    platformAuthenticator: false,
    conditionalGet: false,
  });
  const [authState, setAuthState] = useState<{ authenticated: boolean; credentialCount: number }>({
    authenticated: false,
    credentialCount: 0,
  });

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const dragStateRef = useRef<{
    active: boolean;
    pointerId: number | null;
    startY: number;
    lastY: number;
    lastMs: number;
    velocity: number;
    dy: number;
  }>({
    active: false,
    pointerId: null,
    startY: 0,
    lastY: 0,
    lastMs: 0,
    velocity: 0,
    dy: 0,
  });

  const storedExists = hasStoredVault();
  const webCryptoOk = isWebCryptoAvailable();
  const isSecure = typeof window !== 'undefined' && window.isSecureContext;
  const trustedTypesOk =
    typeof window !== 'undefined' &&
    Boolean((window as unknown as { trustedTypes?: unknown }).trustedTypes);

  useEffect(() => {
    setNotes(vaultData.privateNotes);
    setVpinThr(vaultData.vpinAlertThreshold);
    setZThr(vaultData.zScoreAlertThreshold);
    setNotifOn(Boolean(vaultData.notificationsEnabled));
  }, [vaultData]);

  function refreshAuthStatus() {
    fetch('/api/v1/auth/status')
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        if (d) {
          setAuthState({
            authenticated: Boolean(d.authenticated),
            credentialCount: Number(d.credentialCount) || 0,
          });
        }
      })
      .catch(() => {});
  }

  useEffect(() => {
    getPasskeyCapabilities().then(setCaps);
    refreshAuthStatus();
  }, []);

  // Refresh auth status when dialog opens + route native cancel / fallback click-outside
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    const mo = new MutationObserver(() => {
      if (dialog.open) {
        refreshAuthStatus();
        getPasskeyCapabilities().then(setCaps);
      }
    });
    mo.observe(dialog, { attributes: true, attributeFilter: ['open'] });

    const onCancel = (e: Event) => {
      e.preventDefault();
      void closeTopLayerDialog(dialog);
    };
    dialog.addEventListener('cancel', onCancel);

    let cleanupFallback: (() => void) | undefined;
    if (!('closedBy' in HTMLDialogElement.prototype)) {
      const outside = (e: PointerEvent) => {
        const r = dialog.getBoundingClientRect();
        return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
      };
      let pressedOutside = false;
      const onDown = (e: PointerEvent) => {
        pressedOutside = outside(e);
      };
      const onUp = (e: PointerEvent) => {
        if (pressedOutside && outside(e)) {
          void closeTopLayerDialog(dialog);
        }
      };
      dialog.addEventListener('pointerdown', onDown);
      dialog.addEventListener('pointerup', onUp);
      cleanupFallback = () => {
        dialog.removeEventListener('pointerdown', onDown);
        dialog.removeEventListener('pointerup', onUp);
      };
    }

    return () => {
      mo.disconnect();
      dialog.removeEventListener('cancel', onCancel);
      cleanupFallback?.();
      cancelSharedTween('vault-sheet-snap');
    };
  }, [dialogRef]);

  // Physics-based swipe-down-to-dismiss with instantaneous velocity & WAAPI continuity
  function onSheetPointerDown(e: React.PointerEvent<HTMLDivElement>) {
    if ((e.target as HTMLElement).closest('button, input, textarea, summary, a')) return;
    const dialog = dialogRef.current;
    if (!dialog) return;
    cancelSharedTween('vault-sheet-snap');
    const now = performance.now();
    dragStateRef.current = {
      active: true,
      pointerId: e.pointerId,
      startY: e.clientY,
      lastY: e.clientY,
      lastMs: now,
      velocity: 0,
      dy: 0,
    };
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // Ignore
    }
  }

  function onSheetPointerMove(e: React.PointerEvent<HTMLDivElement>) {
    const st = dragStateRef.current;
    const dialog = dialogRef.current;
    if (!st.active || !dialog || st.pointerId !== e.pointerId) return;

    const now = performance.now();
    const dt = Math.max(1, now - st.lastMs);
    const instantV = (e.clientY - st.lastY) / dt;
    st.velocity = st.velocity * 0.4 + instantV * 0.6;
    st.lastY = e.clientY;
    st.lastMs = now;

    const rawDy = e.clientY - st.startY;
    // Rubber-band resistance when pulling upward
    const dy = rawDy >= 0 ? rawDy : -Math.pow(-rawDy, 0.68);
    st.dy = dy;

    if (Math.abs(dy) > 3) {
      dialog.classList.add('is-dragging');
      dialog.style.transform = `translate3d(0, ${dy.toFixed(1)}px, 0)`;
      const dragRatio = Math.max(0, Math.min(1, dy / 280));
      dialog.style.setProperty('--sheet-drag', dragRatio.toFixed(3));
    }
  }

  function onSheetPointerUp(e: React.PointerEvent<HTMLDivElement>) {
    const st = dragStateRef.current;
    const dialog = dialogRef.current;
    if (!st.active || !dialog) return;
    st.active = false;
    if (st.pointerId !== null) {
      try {
        e.currentTarget.releasePointerCapture(st.pointerId);
      } catch {
        // Ignore
      }
      st.pointerId = null;
    }

    const shouldDismiss = st.dy > 105 || (st.velocity > 0.55 && st.dy > 36);
    if (shouldDismiss) {
      triggerHaptic('light');
      void dismissSheetWithMomentum(dialog, Math.max(0, st.dy), Math.max(0.4, st.velocity));
    } else if (Math.abs(st.dy) > 2) {
      // Spring snap-back with preserved release velocity
      const startDy = st.dy;
      startSharedSpring(
        'vault-sheet-snap',
        {
          from: startDy,
          to: 0,
          velocity: st.velocity * 450,
          stiffness: 380,
          damping: 32,
          precision: 0.4,
        },
        (val) => {
          dialog.style.transform = `translate3d(0, ${val.toFixed(1)}px, 0)`;
          dialog.style.setProperty('--sheet-drag', Math.max(0, Math.min(1, val / 280)).toFixed(3));
        },
        () => {
          dialog.classList.remove('is-dragging');
          dialog.style.transform = '';
          dialog.style.removeProperty('--sheet-drag');
        }
      );
    } else {
      dialog.classList.remove('is-dragging');
      dialog.style.transform = '';
      dialog.style.removeProperty('--sheet-drag');
    }
  }

  async function handleVaultSubmit(e: React.FormEvent) {
    e.preventDefault();
    if (isBusy) return;
    if (!webCryptoOk) {
      setStatusMsg(
        'WebCrypto заблокирован браузером на HTTP IP. Откройте через Tailscale HTTPS или adb reverse (http://localhost:8787).'
      );
      return;
    }
    if (passcode.length < 4) {
      setShakeKey((k) => k + 1);
      triggerHaptic('alert');
      setStatusMsg('Минимум 4 символа для пароля сейфа');
      return;
    }
    setIsBusy(true);
    setStatusMsg(storedExists ? 'Расшифровка PBKDF2 600k…' : 'Создание ключа AES-256-GCM…');
    try {
      if (storedExists) {
        const res = await unlockStoredVault(passcode);
        onUnlock(res.data, res.key, res.salt);
        triggerHaptic('light');
        setStatusMsg('Сейф расшифрован (AES-256-GCM)');
      } else {
        const res = await encryptAndSaveVault(passcode, vaultData);
        onUnlock(vaultData, res.key, res.salt);
        triggerHaptic('light');
        setStatusMsg('Сейф создан и зашифрован (PBKDF2 600k + AES-256-GCM)');
      }
      setPasscode('');
    } catch {
      setShakeKey((k) => k + 1);
      triggerHaptic('alert');
      setStatusMsg('Неверный пароль или повреждённый шифротекст');
    } finally {
      setIsBusy(false);
    }
  }

  function handleExportVault() {
    const raw = exportEncryptedVaultRaw();
    if (!raw) {
      setStatusMsg('Сначала создайте и зашифруйте сейф');
      return;
    }
    const blob = new Blob([raw], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'quantpulse-encrypted.qpvault.json';
    a.click();
    // Defer revoke for Android DownloadManager compatibility
    window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
    setStatusMsg('Зашифрованная копия сейфа скачана (.qpvault.json)');
  }

  async function handleImportVault(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    try {
      const txt = await file.text();
      importEncryptedVaultRaw(txt);
      onLock();
      setStatusMsg('Зашифрованный сейф импортирован — введите пароль для расшифровки');
    } catch {
      setStatusMsg('Ошибка импорта: некорректный файл сейфа');
    }
    e.target.value = '';
  }

  async function handleToggleNotifications() {
    const next = !notifOn;
    if (next && 'Notification' in window && Notification.permission === 'default') {
      await Notification.requestPermission().catch(() => {});
    }
    triggerHaptic('selection');
    setNotifOn(next);
  }

  async function handleLogout() {
    await fetch('/api/v1/auth/logout', { method: 'POST' }).catch(() => {});
    refreshAuthStatus();
    triggerHaptic('light');
    setStatusMsg('Passkey-сессия завершена (локальный AES-сейф сохранён)');
  }

  const allSecure = isSecure && webCryptoOk;

  return (
    <dialog ref={dialogRef} aria-labelledby="vault-title" closedby="any">
      <div
        className="sheet-drag-header"
        onPointerDown={onSheetPointerDown}
        onPointerMove={onSheetPointerMove}
        onPointerUp={onSheetPointerUp}
        onPointerCancel={onSheetPointerUp}
      >
        <div className="sheet-grabber-wrap" aria-hidden="true">
          <div className="sheet-grabber" />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 14 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <ShieldCheck size={20} color="var(--ios-green)" />
            <h1 id="vault-title" style={{ margin: 0, fontSize: 17.5, letterSpacing: '-0.02em' }}>
              Центр безопасности и Сейф
            </h1>
          </div>
          <button
            type="button"
            className="pill-btn icon-only"
            aria-label="Закрыть"
            onClick={() => void closeTopLayerDialog(dialogRef.current)}
          >
            <X size={16} />
          </button>
        </div>
      </div>

      {/* Compact Collapsible Security Posture Audit */}
      <details className="accordion-panel" style={{ marginBottom: 14 }}>
        <summary>
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span
              className="pulse-dot"
              style={{ background: allSecure ? 'var(--ios-green)' : 'var(--ios-amber)' }}
            />
            <span>
              Статус защиты: {allSecure ? 'HTTPS / Secure Context активен' : 'HTTP LAN (ограничено)'}
            </span>
          </span>
          <ChevronDown size={15} color="var(--text-secondary)" />
        </summary>
        <div className="accordion-body">
          <div className="metric-row-2" style={{ fontSize: 11.5 }}>
            {[
              ['Secure Context', isSecure ? 'Активен' : 'HTTP LAN', isSecure],
              ['AES-256-GCM', webCryptoOk ? 'PBKDF2 600k' : 'Нужен HTTPS', webCryptoOk],
              ['Trusted Types', trustedTypesOk ? 'Enforced' : 'Fallback', trustedTypesOk],
              ['WS Origin Guard', 'Same-Origin', true],
            ].map(([k, v, ok]) => (
              <div key={k as string} className="metric-tile" style={{ padding: '7px 10px' }}>
                <div style={{ color: 'var(--text-secondary)', fontSize: 10.5 }}>{k as string}</div>
                <div style={{ fontWeight: 700, color: ok ? 'var(--ios-green)' : 'var(--ios-amber)' }}>
                  {v as string}
                </div>
              </div>
            ))}
          </div>
        </div>
      </details>

      {!isSecure && (
        <div
          className="alert-pill-card"
          style={{
            background: 'color-mix(in srgb, var(--ios-amber) 14%, var(--surface-well))',
            borderColor: 'color-mix(in srgb, var(--ios-amber) 34%, transparent)',
            marginBottom: 14,
            lineHeight: 1.45,
          }}
        >
          Открыто по HTTP IP. Для AES-сейфа, отпечатка (Passkeys) и полноценной PWA на Xiaomi откройте
          терминал по <strong>HTTPS (Tailscale Serve / Caddy)</strong> или через{' '}
          <code>adb reverse tcp:8787 tcp:8787</code> → <strong>http://localhost:8787</strong>.
        </div>
      )}

      {/* 1. AES-256-GCM Client Vault */}
      <section style={{ marginBottom: 18 }}>
        <div style={{ fontSize: 13.5, fontWeight: 700, marginBottom: 8 }}>
          1. Локальный шифрованный сейф (AES-256-GCM)
        </div>
        {!vaultUnlocked ? (
          <form
            key={shakeKey}
            onSubmit={handleVaultSubmit}
            className={shakeKey > 0 ? 'qp-shake' : ''}
            style={{ display: 'flex', flexDirection: 'column', gap: 8 }}
          >
            <label htmlFor="vault-passcode" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
              {storedExists ? 'Мастер-пароль для расшифровки сейфа' : 'Создайте мастер-пароль сейфа'}
            </label>
            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
              <input
                id="vault-passcode"
                type={showPass ? 'text' : 'password'}
                value={passcode}
                onChange={(e) => setPasscode(e.target.value)}
                placeholder={storedExists ? 'Введите пароль' : 'Минимум 4 символа'}
                autoComplete={storedExists ? 'current-password' : 'new-password'}
                className="qp-input"
                disabled={isBusy}
              />
              <button
                type="button"
                className="pill-btn icon-only"
                onClick={() => setShowPass((v) => !v)}
                aria-label={showPass ? 'Скрыть пароль' : 'Показать пароль'}
              >
                {showPass ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
              <button type="submit" className="pill-btn primary" disabled={!webCryptoOk || isBusy}>
                <Unlock size={14} />
                <span>{isBusy ? '…' : storedExists ? 'Открыть' : 'Создать'}</span>
              </button>
            </div>
          </form>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <div className="metric-row-2">
              <label className="metric-tile" style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                <span style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  Порог VPIN <strong className="tabular" style={{ color: 'var(--text-primary)' }}>{(vpinThr * 100).toFixed(0)}%</strong>
                </span>
                <input
                  type="range"
                  className="qp-range"
                  min={0.35}
                  max={0.95}
                  step={0.05}
                  value={vpinThr}
                  onChange={(e) => setVpinThr(parseFloat(e.target.value))}
                />
              </label>
              <label className="metric-tile" style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                <span style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  Порог StatArb <strong className="tabular" style={{ color: 'var(--text-primary)' }}>{zThr.toFixed(1)}σ</strong>
                </span>
                <input
                  type="range"
                  className="qp-range"
                  min={1.0}
                  max={3.5}
                  step={0.1}
                  value={zThr}
                  onChange={(e) => setZThr(parseFloat(e.target.value))}
                />
              </label>
            </div>

            <button
              type="button"
              className={`pill-btn ${notifOn ? 'primary' : ''}`}
              onClick={handleToggleNotifications}
              style={{ alignSelf: 'flex-start' }}
            >
              <Bell size={14} />
              <span>{notifOn ? 'Уведомления и вибро ВКЛ' : 'Включить алерты / вибро'}</span>
            </button>

            <textarea
              rows={3}
              value={notes}
              onChange={(e) => setNotes(e.target.value)}
              placeholder="Приватные заметки и торговые тезисы (шифруются локально)..."
              className="qp-input"
              style={{ width: '100%', minBlockSize: 80, resize: 'vertical' }}
            />

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
              <button
                type="button"
                className="pill-btn primary"
                onClick={async () => {
                  try {
                    await onUpdateVaultData({
                      ...vaultData,
                      privateNotes: notes,
                      vpinAlertThreshold: vpinThr,
                      zScoreAlertThreshold: zThr,
                      notificationsEnabled: notifOn,
                    });
                    triggerHaptic('light');
                    setStatusMsg('Настройки, пороги и заметки зашифрованы в сейфе');
                  } catch {
                    setStatusMsg('Ошибка сохранения в локальное хранилище');
                  }
                }}
              >
                Сохранить в сейф
              </button>
              <button
                type="button"
                className="pill-btn"
                onClick={() => {
                  onLock();
                  triggerHaptic('selection');
                  setStatusMsg('Ключ удалён из памяти, сейф заблокирован');
                }}
              >
                <Lock size={14} />
                <span>Заблокировать</span>
              </button>
            </div>
          </div>
        )}

        {/* Encrypted Backup Export / Import (PC <-> Xiaomi transfer) */}
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginTop: 10 }}>
          <button type="button" className="pill-btn" onClick={handleExportVault} disabled={!storedExists}>
            <Download size={14} />
            <span>Экспорт .qpvault</span>
          </button>
          <button type="button" className="pill-btn" onClick={() => fileInputRef.current?.click()}>
            <Upload size={14} />
            <span>Импорт сейфа</span>
          </button>
          <input
            ref={fileInputRef}
            type="file"
            accept=".json,.qpvault.json"
            onChange={handleImportVault}
            style={{ display: 'none' }}
          />
        </div>
      </section>

      {/* 2. WebAuthn Passkeys */}
      <section style={{ marginBottom: 12 }}>
        <div style={{ fontSize: 13.5, fontWeight: 700, marginBottom: 6 }}>
          2. Аппаратный вход WebAuthn / Passkeys (Отпечаток Xiaomi)
        </div>
        <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginBottom: 10 }}>
          Сессия: <strong>{authState.authenticated ? 'Подтверждена' : 'Гость'}</strong> · Ключей:{' '}
          <strong>{authState.credentialCount}</strong> · Сканер:{' '}
          <strong>{caps.platformAuthenticator ? 'Готов' : 'Не обнаружен'}</strong>
        </div>
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
          <button
            type="button"
            className="pill-btn primary"
            disabled={!caps.supported || !caps.platformAuthenticator}
            onClick={async () => {
              const r = await registerPasskey(false);
              setStatusMsg(r.message);
              refreshAuthStatus();
            }}
          >
            <Fingerprint size={15} />
            <span>Создать Passkey</span>
          </button>
          <button
            type="button"
            className="pill-btn"
            disabled={!caps.supported || (authState.credentialCount === 0 && !caps.conditionalGet)}
            onClick={async () => {
              const r = await authenticateWithPasskey();
              setStatusMsg(r.message);
              refreshAuthStatus();
            }}
          >
            <KeyRound size={15} />
            <span>Войти по Passkey</span>
          </button>
          {authState.authenticated && (
            <button type="button" className="pill-btn danger" onClick={handleLogout}>
              <LogOut size={15} />
              <span>Выйти</span>
            </button>
          )}
        </div>
      </section>

      {statusMsg && (
        <div
          className="alert-pill-card"
          role="status"
          aria-live="polite"
          style={{
            marginTop: 10,
            background: 'color-mix(in srgb, var(--ios-blue) 14%, var(--surface-well))',
            borderColor: 'color-mix(in srgb, var(--ios-blue) 32%, transparent)',
          }}
        >
          {statusMsg}
        </div>
      )}
    </dialog>
  );
});
