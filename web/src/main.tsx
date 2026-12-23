import React from 'react';
import ReactDOM from 'react-dom/client';
import './styles/ios-design.css';
import { App } from './App';
import { initInstallPromptCapture } from './utils/pwa';

// Capture beforeinstallprompt immediately at boot so WidgetsStudioTab never misses it
initInstallPromptCapture();

// Conditional polyfill loading per Modern Web Guidance (native Popover API)
if (typeof HTMLElement !== 'undefined' && !Object.hasOwn(HTMLElement.prototype, 'popover')) {
  void import('@oddbird/popover-polyfill');
}

// Register Service Worker safely through cached Trusted Types policy
interface TrustedTypesApi {
  createPolicy: (
    name: string,
    rules: { createScriptURL: (u: string) => string }
  ) => { createScriptURL: (u: string) => string };
}

let cachedSwPolicy: { createScriptURL: (u: string) => string } | null = null;

if ('serviceWorker' in navigator) {
  window.addEventListener('load', () => {
    try {
      const tt = (window as unknown as { trustedTypes?: TrustedTypesApi }).trustedTypes;
      if (tt && !cachedSwPolicy) {
        cachedSwPolicy = tt.createPolicy('qp-sw-policy', {
          createScriptURL: (url: string) => {
            if (url === '/sw.js') return url;
            throw new TypeError('Blocked untrusted Service Worker URL');
          },
        });
      }
      const swUrl = cachedSwPolicy ? cachedSwPolicy.createScriptURL('/sw.js') : '/sw.js';
      navigator.serviceWorker.register(swUrl as string).catch(() => {});
    } catch {
      // Ignore if SW registration is blocked in restricted context
    }
  });
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);
