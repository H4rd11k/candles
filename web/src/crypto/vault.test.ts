// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import {
  clearStoredVault,
  DEFAULT_VAULT_DATA,
  encryptAndSaveVault,
  exportEncryptedVaultRaw,
  hasStoredVault,
  importEncryptedVaultRaw,
  unlockStoredVault,
} from './vault';

describe('AES-256-GCM Security Vault', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('encrypts, persists, and decrypts VaultData with correct passcode', async () => {
    expect(hasStoredVault()).toBe(false);
    const payload = { ...DEFAULT_VAULT_DATA, privateNotes: 'BTC OBI > 0.6 thesis' };
    await encryptAndSaveVault('SuperSecret#2026', payload);
    expect(hasStoredVault()).toBe(true);

    const unlocked = await unlockStoredVault('SuperSecret#2026');
    expect(unlocked.data.privateNotes).toBe('BTC OBI > 0.6 thesis');
    expect(unlocked.data.widgets.length).toBe(DEFAULT_VAULT_DATA.widgets.length);
  });

  it('rejects wrong passcode via AES-GCM authentication tag', async () => {
    await encryptAndSaveVault('CorrectPass123', DEFAULT_VAULT_DATA);
    await expect(unlockStoredVault('WrongPass123')).rejects.toThrow();
  });

  it('produces distinct ciphertexts for identical plaintexts (fresh random IV & salt)', async () => {
    await encryptAndSaveVault('SamePass', DEFAULT_VAULT_DATA);
    const first = localStorage.getItem('qp_encrypted_vault_v1');
    await encryptAndSaveVault('SamePass', DEFAULT_VAULT_DATA);
    const second = localStorage.getItem('qp_encrypted_vault_v1');
    expect(first).not.toBe(second);
  });

  it('exports and re-imports encrypted vault backup without plaintext leakage', async () => {
    const payload = { ...DEFAULT_VAULT_DATA, vpinAlertThreshold: 0.72, privateNotes: 'Android Vault Sync' };
    await encryptAndSaveVault('BackupKey#99', payload);
    const exported = exportEncryptedVaultRaw();
    expect(exported).toBeTruthy();
    expect(exported).not.toContain('Android Vault Sync');

    clearStoredVault();
    expect(hasStoredVault()).toBe(false);

    importEncryptedVaultRaw(exported!);
    const unlocked = await unlockStoredVault('BackupKey#99');
    expect(unlocked.data.privateNotes).toBe('Android Vault Sync');
    expect(unlocked.data.vpinAlertThreshold).toBe(0.72);
  });
});
