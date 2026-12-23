import type { VaultData } from '../types/quant';

const STORAGE_KEY = 'qp_encrypted_vault_v1';
const PBKDF2_ITERATIONS = 600_000;

export const DEFAULT_VAULT_DATA: VaultData = {
  widgets: [
    { id: 'w-btc-price', kind: 'price', symbol: 'BTCUSDT', size: 'medium' },
    { id: 'w-btc-vpin', kind: 'vpin', symbol: 'BTCUSDT', size: 'small' },
    { id: 'w-eth-regime', kind: 'regime', symbol: 'ETHUSDT', size: 'small' },
    { id: 'w-sol-risk', kind: 'risk', symbol: 'SOLUSDT', size: 'medium' },
  ],
  vpinAlertThreshold: 0.65,
  zScoreAlertThreshold: 2.0,
  notificationsEnabled: false,
  privateNotes: '',
};

interface EncryptedBlob {
  version: 1;
  saltB64: string;
  ivB64: string;
  ciphertextB64: string;
}

function safeStorageGet(key: string): string | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage.getItem(key) : null;
  } catch {
    return null;
  }
}

function safeStorageSet(key: string, val: string): void {
  try {
    localStorage.setItem(key, val);
  } catch {
    throw new Error('Локальное хранилище браузера недоступно или переполнено');
  }
}

function safeStorageRemove(key: string): void {
  try {
    localStorage.removeItem(key);
  } catch {
    // ignore storage errors on clear
  }
}

function toB64(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin);
}

function fromB64(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function toExactBuffer(view: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(view.byteLength);
  copy.set(view);
  return copy.buffer;
}

export function isWebCryptoAvailable(): boolean {
  return typeof crypto !== 'undefined' && typeof crypto.subtle !== 'undefined';
}

async function deriveKey(passcode: string, salt: Uint8Array): Promise<CryptoKey> {
  if (!isWebCryptoAvailable()) {
    throw new Error('WebCrypto API недоступен (требуется HTTPS или localhost)');
  }
  const enc = new TextEncoder();
  const baseKey = await crypto.subtle.importKey(
    'raw',
    enc.encode(passcode),
    { name: 'PBKDF2' },
    false,
    ['deriveKey']
  );
  return crypto.subtle.deriveKey(
    {
      name: 'PBKDF2',
      salt: toExactBuffer(salt),
      iterations: PBKDF2_ITERATIONS,
      hash: 'SHA-256',
    },
    baseKey,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt']
  );
}

export function hasStoredVault(): boolean {
  return safeStorageGet(STORAGE_KEY) !== null;
}

export function exportEncryptedVaultRaw(): string | null {
  return safeStorageGet(STORAGE_KEY);
}

export function importEncryptedVaultRaw(rawJson: string): void {
  const parsed = JSON.parse(rawJson) as Partial<EncryptedBlob>;
  if (
    parsed.version !== 1 ||
    typeof parsed.saltB64 !== 'string' ||
    typeof parsed.ivB64 !== 'string' ||
    typeof parsed.ciphertextB64 !== 'string'
  ) {
    throw new Error('Некорректный формат резервной копии сейфа');
  }
  safeStorageSet(STORAGE_KEY, JSON.stringify(parsed));
}

export function clearStoredVault(): void {
  safeStorageRemove(STORAGE_KEY);
}

export async function encryptAndSaveVault(
  passcode: string,
  data: VaultData,
  existingSalt?: Uint8Array
): Promise<{ key: CryptoKey; salt: Uint8Array }> {
  if (!isWebCryptoAvailable()) {
    throw new Error('WebCrypto API недоступен (требуется HTTPS или localhost)');
  }
  const salt = existingSalt ? new Uint8Array(existingSalt) : crypto.getRandomValues(new Uint8Array(16));
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const key = await deriveKey(passcode, salt);
  const plaintext = new TextEncoder().encode(JSON.stringify(data));
  const cipherBuf = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: toExactBuffer(iv) },
    key,
    plaintext
  );
  const blob: EncryptedBlob = {
    version: 1,
    saltB64: toB64(salt),
    ivB64: toB64(iv),
    ciphertextB64: toB64(new Uint8Array(cipherBuf)),
  };
  safeStorageSet(STORAGE_KEY, JSON.stringify(blob));
  return { key, salt };
}

export async function saveWithActiveKey(
  key: CryptoKey,
  salt: Uint8Array,
  data: VaultData
): Promise<void> {
  if (!isWebCryptoAvailable()) {
    throw new Error('WebCrypto API недоступен');
  }
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const plaintext = new TextEncoder().encode(JSON.stringify(data));
  const cipherBuf = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: toExactBuffer(iv) },
    key,
    plaintext
  );
  const blob: EncryptedBlob = {
    version: 1,
    saltB64: toB64(salt),
    ivB64: toB64(iv),
    ciphertextB64: toB64(new Uint8Array(cipherBuf)),
  };
  safeStorageSet(STORAGE_KEY, JSON.stringify(blob));
}

export async function unlockStoredVault(
  passcode: string
): Promise<{ data: VaultData; key: CryptoKey; salt: Uint8Array }> {
  if (!isWebCryptoAvailable()) {
    throw new Error('WebCrypto API недоступен (требуется HTTPS или localhost)');
  }
  const raw = safeStorageGet(STORAGE_KEY);
  if (!raw) {
    throw new Error('Хранилище не инициализировано');
  }
  const blob = JSON.parse(raw) as EncryptedBlob;
  const salt = fromB64(blob.saltB64);
  const iv = fromB64(blob.ivB64);
  const ciphertext = fromB64(blob.ciphertextB64);
  const key = await deriveKey(passcode, salt);
  const plainBuf = await crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: toExactBuffer(iv) },
    key,
    toExactBuffer(ciphertext)
  );
  const parsed = JSON.parse(new TextDecoder().decode(plainBuf)) as Partial<VaultData>;
  const data: VaultData = {
    ...DEFAULT_VAULT_DATA,
    ...parsed,
    widgets: Array.isArray(parsed.widgets) ? parsed.widgets : DEFAULT_VAULT_DATA.widgets,
  };
  return { data, key, salt };
}
