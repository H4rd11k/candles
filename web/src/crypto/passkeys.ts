export interface PasskeyCapabilities {
  supported: boolean;
  platformAuthenticator: boolean;
  conditionalGet: boolean;
}

let inFlight = false;

async function ensureWebAuthnPolyfill(): Promise<void> {
  if (typeof window === 'undefined' || !('PublicKeyCredential' in window)) return;
  if (
    typeof PublicKeyCredential.parseCreationOptionsFromJSON !== 'function' ||
    typeof PublicKeyCredential.parseRequestOptionsFromJSON !== 'function'
  ) {
    try {
      await import('webauthn-polyfills');
    } catch {
      // Ignore if polyfill fails to load
    }
  }
}

async function safeSignalUnknown(rpId: string, credentialId: string): Promise<void> {
  try {
    const pkc = PublicKeyCredential as unknown as {
      signalUnknownCredential?: (opts: { rpId: string; credentialId: string }) => Promise<void>;
    };
    if (typeof pkc.signalUnknownCredential === 'function') {
      await pkc.signalUnknownCredential({ rpId, credentialId });
    }
  } catch {
    // Non-critical signal API failure
  }
}

export async function getPasskeyCapabilities(): Promise<PasskeyCapabilities> {
  if (
    typeof window === 'undefined' ||
    !window.isSecureContext ||
    !('PublicKeyCredential' in window)
  ) {
    return { supported: false, platformAuthenticator: false, conditionalGet: false };
  }
  try {
    if (typeof PublicKeyCredential.getClientCapabilities === 'function') {
      const caps = (await PublicKeyCredential.getClientCapabilities()) as Record<string, boolean | undefined>;
      const platform = Boolean(
        caps.passkeyPlatformAuthenticator || caps.userVerifyingPlatformAuthenticator
      );
      if (platform) {
        return {
          supported: true,
          platformAuthenticator: true,
          conditionalGet: Boolean(caps.conditionalGet),
        };
      }
      // Fallback check for HyperOS / Android Chromium builds where capability key is omitted
      const uvpa =
        typeof PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable === 'function'
          ? await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable()
          : false;
      return {
        supported: true,
        platformAuthenticator: uvpa,
        conditionalGet: Boolean(caps.conditionalGet),
      };
    }
    const uvpa = await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable();
    return { supported: true, platformAuthenticator: uvpa, conditionalGet: false };
  } catch {
    return { supported: true, platformAuthenticator: false, conditionalGet: false };
  }
}

export async function registerPasskey(isPromotion = false): Promise<{ ok: boolean; message: string }> {
  if (inFlight) {
    return { ok: false, message: 'Запрос WebAuthn уже выполняется…' };
  }
  if (typeof window === 'undefined' || !window.isSecureContext || !('PublicKeyCredential' in window)) {
    return { ok: false, message: 'Passkeys требуют HTTPS-домен (или localhost)' };
  }

  inFlight = true;
  try {
    await ensureWebAuthnPolyfill();
    const optRes = await fetch('/api/v1/auth/passkey/register/options', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ promotion: isPromotion }),
    });
    if (optRes.status === 429) {
      return { ok: false, message: 'Слишком много попыток — подождите несколько секунд' };
    }
    if (!optRes.ok) {
      return { ok: false, message: 'Не удалось получить параметры WebAuthn от сервера' };
    }

    const creationOptionsJSON = await optRes.json();
    const publicKey = PublicKeyCredential.parseCreationOptionsFromJSON(creationOptionsJSON);

    let credential: Credential | null = null;
    try {
      credential = await navigator.credentials.create({ publicKey });
    } catch (err) {
      const e = err as Error;
      if (e.name === 'InvalidStateError') {
        return { ok: false, message: 'Passkey для этого устройства уже зарегистрирован' };
      }
      if (e.name === 'NotAllowedError') {
        return { ok: false, message: 'Регистрация Passkey отменена пользователем' };
      }
      if (e.name === 'SecurityError') {
        return {
          ok: false,
          message: 'Домен не совпадает с RP ID сервера (используйте HTTPS-домен или localhost)',
        };
      }
      return { ok: false, message: `Ошибка WebAuthn: ${e.message}` };
    }

    if (!credential || !(credential instanceof PublicKeyCredential)) {
      return { ok: false, message: 'Пустой ответ аутентификатора' };
    }

    const encodedResponse = credential.toJSON();
    const rpId = publicKey.rp.id ?? window.location.hostname;

    try {
      const verifyRes = await fetch('/api/v1/auth/passkey/register/verify', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(encodedResponse),
      });
      if (!verifyRes.ok) {
        await safeSignalUnknown(rpId, encodedResponse.id);
        return { ok: false, message: 'Сервер отклонил подпись Passkey' };
      }
      return { ok: true, message: 'Passkey успешно привязан к терминалу' };
    } catch {
      await safeSignalUnknown(rpId, encodedResponse.id);
      return { ok: false, message: 'Сетевая ошибка при проверке Passkey' };
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : 'Неизвестная ошибка';
    return { ok: false, message: `Ошибка регистрации Passkey: ${msg}` };
  } finally {
    inFlight = false;
  }
}

export async function authenticateWithPasskey(): Promise<{ ok: boolean; message: string }> {
  if (inFlight) {
    return { ok: false, message: 'Запрос WebAuthn уже выполняется…' };
  }
  if (typeof window === 'undefined' || !window.isSecureContext || !('PublicKeyCredential' in window)) {
    return { ok: false, message: 'Passkeys требуют HTTPS-домен (или localhost)' };
  }

  inFlight = true;
  try {
    await ensureWebAuthnPolyfill();
    const optRes = await fetch('/api/v1/auth/passkey/login/options', {
      method: 'POST',
    });
    if (optRes.status === 429) {
      return { ok: false, message: 'Слишком много попыток — подождите несколько секунд' };
    }
    if (optRes.status === 400) {
      return { ok: false, message: 'На сервере ещё нет зарегистрированных Passkey' };
    }
    if (!optRes.ok) {
      return { ok: false, message: 'Не удалось получить challenge для входа' };
    }

    const loginOptionsJSON = await optRes.json();
    const publicKey = PublicKeyCredential.parseRequestOptionsFromJSON(loginOptionsJSON);

    let credential: Credential | null = null;
    try {
      credential = await navigator.credentials.get({ publicKey });
    } catch (err) {
      const e = err as Error;
      return { ok: false, message: e.name === 'NotAllowedError' ? 'Вход отменён' : e.message };
    }

    if (!credential || !(credential instanceof PublicKeyCredential)) {
      return { ok: false, message: 'Учётные данные не выбраны' };
    }

    const encoded = credential.toJSON();
    const rpId = publicKey.rpId ?? window.location.hostname;

    try {
      const verifyRes = await fetch('/api/v1/auth/passkey/login/verify', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(encoded),
      });
      if (!verifyRes.ok) {
        if (verifyRes.status === 404) {
          await safeSignalUnknown(rpId, encoded.id);
        }
        return { ok: false, message: 'Passkey не распознан сервером' };
      }
      return { ok: true, message: 'Сессия подтверждена через Passkey' };
    } catch {
      return { ok: false, message: 'Ошибка сети при проверке входа' };
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : 'Неизвестная ошибка';
    return { ok: false, message: `Ошибка входа по Passkey: ${msg}` };
  } finally {
    inFlight = false;
  }
}
