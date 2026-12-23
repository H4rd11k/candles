import { flushSync } from 'react-dom';

/**
 * Shared motion & physics utilities following Modern Web Guidance + HyperOS 4 120Hz budget:
 * - Single shared requestAnimationFrame loop (0% idle CPU when settled)
 * - Supports both eased tweens (telemetry) and damped springs (crosshairs / sheet snap-back)
 * - Strict prefers-reduced-motion & background-tab awareness
 * - Tactile haptic micro-pulses guarded for user activation & reduced motion
 * - Top-layer discrete exit feature detection + velocity-continuous WAAPI sheet dismiss
 * - Directional Same-Document View Transitions with React flushSync & scroll reset
 */

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || !window.matchMedia) return false;
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

export function isCoarsePointer(): boolean {
  if (typeof window === 'undefined' || !window.matchMedia) return false;
  return window.matchMedia('(pointer: coarse)').matches;
}

// Smooth cubic ease-out for live financial telemetry (no numeric overshoot)
export function easeOutCubic(t: number): number {
  const inv = 1 - Math.max(0, Math.min(1, t));
  return 1 - inv * inv * inv;
}

// Smooth quintic ease-out for rapid micro-moves
export function easeOutQuint(t: number): number {
  const inv = 1 - Math.max(0, Math.min(1, t));
  return 1 - inv * inv * inv * inv * inv;
}

export function triggerHaptic(kind: 'selection' | 'light' | 'alert' = 'selection'): void {
  if (typeof navigator === 'undefined' || prefersReducedMotion()) return;
  if (typeof navigator.vibrate !== 'function') return;
  const ua = (navigator as Navigator & { userActivation?: { hasBeenActive: boolean } }).userActivation;
  if (ua && !ua.hasBeenActive) return;
  try {
    if (kind === 'selection') navigator.vibrate(4);
    else if (kind === 'light') navigator.vibrate(9);
    else navigator.vibrate([24, 30, 24]);
  } catch {
    // Ignore restricted haptic environments
  }
}

interface ActiveTween {
  kind: 'tween';
  startMs: number;
  durationMs: number;
  onProgress: (eased: number, raw: number) => void;
  onDone?: () => void;
}

interface ActiveSpring {
  kind: 'spring';
  value: number;
  target: number;
  velocity: number;
  stiffness: number;
  damping: number;
  mass: number;
  precision: number;
  lastMs: number;
  onUpdate: (value: number) => void;
  onDone?: () => void;
}

type ActiveTask = ActiveTween | ActiveSpring;

const activeTasks = new Map<string, ActiveTask>();
let rafId: number | null = null;

function tickAll(now: number) {
  rafId = null;
  if (activeTasks.size === 0) return;

  const doneKeys: string[] = [];
  const hidden = typeof document !== 'undefined' && document.hidden;

  for (const [key, task] of activeTasks) {
    if (task.kind === 'tween') {
      const raw =
        task.durationMs <= 0 || hidden
          ? 1
          : Math.min(1, Math.max(0, (now - task.startMs) / task.durationMs));
      task.onProgress(easeOutCubic(raw), raw);
      if (raw >= 1) {
        doneKeys.push(key);
      }
    } else {
      if (hidden) {
        task.value = task.target;
        task.velocity = 0;
        task.onUpdate(task.target);
        doneKeys.push(key);
        continue;
      }
      // Cap dt at 32ms to remain numerically stable after frame drops
      const dt = Math.min(0.032, Math.max(0.001, (now - task.lastMs) / 1000));
      task.lastMs = now;
      const force = -task.stiffness * (task.value - task.target) - task.damping * task.velocity;
      const accel = force / task.mass;
      task.velocity += accel * dt;
      task.value += task.velocity * dt;

      if (
        Math.abs(task.value - task.target) <= task.precision &&
        Math.abs(task.velocity) <= task.precision * 4
      ) {
        task.value = task.target;
        task.velocity = 0;
        task.onUpdate(task.target);
        doneKeys.push(key);
      } else {
        task.onUpdate(task.value);
      }
    }
  }

  for (const k of doneKeys) {
    const task = activeTasks.get(k);
    activeTasks.delete(k);
    task?.onDone?.();
  }

  if (activeTasks.size > 0) {
    rafId = window.requestAnimationFrame(tickAll);
  }
}

function scheduleLoop(): void {
  if (rafId === null && typeof window !== 'undefined' && activeTasks.size > 0) {
    rafId = window.requestAnimationFrame(tickAll);
  }
}

export function startSharedTween(
  key: string,
  durationMs: number,
  onProgress: (eased: number, raw: number) => void,
  onDone?: () => void
): void {
  if (
    typeof window === 'undefined' ||
    prefersReducedMotion() ||
    document.hidden ||
    durationMs <= 0
  ) {
    activeTasks.delete(key);
    onProgress(1, 1);
    onDone?.();
    return;
  }

  activeTasks.set(key, {
    kind: 'tween',
    startMs: performance.now(),
    durationMs,
    onProgress,
    onDone,
  });
  scheduleLoop();
}

export interface SpringOptions {
  from: number;
  to: number;
  velocity?: number;
  stiffness?: number;
  damping?: number;
  mass?: number;
  precision?: number;
}

export function startSharedSpring(
  key: string,
  opts: SpringOptions,
  onUpdate: (value: number) => void,
  onDone?: () => void
): void {
  if (typeof window === 'undefined' || prefersReducedMotion() || document.hidden) {
    activeTasks.delete(key);
    onUpdate(opts.to);
    onDone?.();
    return;
  }

  activeTasks.set(key, {
    kind: 'spring',
    value: opts.from,
    target: opts.to,
    velocity: opts.velocity ?? 0,
    stiffness: opts.stiffness ?? 340,
    damping: opts.damping ?? 30,
    mass: opts.mass ?? 1,
    precision: opts.precision ?? 0.25,
    lastMs: performance.now(),
    onUpdate,
    onDone,
  });
  scheduleLoop();
}

export function cancelSharedTween(key: string): void {
  activeTasks.delete(key);
}

// --- Top-layer exit capability detection (Modern Web Guidance) ---

let cachedDisplayTransition: boolean | undefined;

function canTransitionDisplay(): boolean {
  if (cachedDisplayTransition !== undefined) return cachedDisplayTransition;
  if (
    typeof window === 'undefined' ||
    !window.CSS?.supports?.('transition-behavior', 'allow-discrete') ||
    !document.body
  ) {
    return false;
  }
  const probe = document.createElement('div');
  probe.style.cssText =
    'transition: display 1s allow-discrete !important; display: block; position: fixed; visibility: hidden; pointer-events: none;';
  document.body.appendChild(probe);
  void getComputedStyle(probe).display;
  probe.style.display = 'none';
  cachedDisplayTransition = getComputedStyle(probe).display === 'block';
  probe.remove();
  return cachedDisplayTransition;
}

export function supportsTopLayerExit(): boolean {
  return (
    typeof window !== 'undefined' &&
    Boolean(window.CSS?.supports?.('overlay', 'auto')) &&
    canTransitionDisplay()
  );
}

export async function closeTopLayerDialog(dialog: HTMLDialogElement | null): Promise<void> {
  if (!dialog || !dialog.open) return;

  if (!supportsTopLayerExit() && !prefersReducedMotion()) {
    if (dialog.hasAttribute('data-closing')) return;
    dialog.setAttribute('data-closing', '');
    const animations = dialog.getAnimations({ subtree: true });
    if (animations.length > 0) {
      await Promise.race([
        Promise.allSettled(animations.map((a) => a.finished)),
        new Promise<void>((r) => window.setTimeout(r, 380)),
      ]);
    }
    if (!dialog.hasAttribute('data-closing')) return;
    dialog.removeAttribute('data-closing');
  }

  if (dialog.open) {
    dialog.close();
  }
}

/**
 * Velocity-continuous WAAPI sheet dismiss — eliminates the 1-frame snap-up glitch
 * when the user swipes a mobile bottom sheet down to close.
 */
export async function dismissSheetWithMomentum(
  dialog: HTMLDialogElement | null,
  currentDy: number,
  velocityPxPerMs: number
): Promise<void> {
  if (!dialog || !dialog.open) return;
  if (prefersReducedMotion() || typeof dialog.animate !== 'function') {
    dialog.style.transform = '';
    dialog.style.removeProperty('--sheet-drag');
    dialog.close();
    return;
  }

  const sheetH = Math.max(240, dialog.getBoundingClientRect().height || 420);
  const remaining = Math.max(40, sheetH - currentDy);
  const speed = Math.max(0.75, velocityPxPerMs * 1.15);
  const duration = Math.round(Math.min(240, Math.max(120, remaining / speed)));

  try {
    dialog.classList.add('is-dragging');
    const anim = dialog.animate(
      [
        { transform: `translate3d(0, ${currentDy}px, 0)`, opacity: 1 },
        { transform: `translate3d(0, ${sheetH + 24}px, 0)`, opacity: 0.72 },
      ],
      {
        duration,
        easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
        fill: 'forwards',
      }
    );
    await Promise.race([
      anim.finished.catch(() => {}),
      new Promise<void>((r) => window.setTimeout(r, duration + 60)),
    ]);
    if (dialog.open) dialog.close();
    anim.cancel();
  } catch {
    if (dialog.open) dialog.close();
  } finally {
    dialog.classList.remove('is-dragging');
    dialog.style.transform = '';
    dialog.style.removeProperty('--sheet-drag');
  }
}

// --- Directional View Transitions with React flushSync ---

type StartViewTransitionFn = (
  arg:
    | (() => void)
    | {
        update: () => void;
        types?: string[];
      }
) => { finished: Promise<void> };

export interface ViewTransitionOpts {
  resetScroll?: boolean;
}

export function runDirectionalViewTransition(
  direction: 'forward' | 'backward' | 'morph',
  updateState: () => void,
  onFinished?: () => void,
  opts?: ViewTransitionOpts
): void {
  const doc = document as Document & { startViewTransition?: StartViewTransitionFn };
  const doResetScroll = () => {
    if (opts?.resetScroll && typeof window !== 'undefined') {
      window.scrollTo({ top: 0, behavior: 'instant' as ScrollBehavior });
    }
  };

  if (typeof document === 'undefined' || !doc.startViewTransition || prefersReducedMotion()) {
    updateState();
    doResetScroll();
    onFinished?.();
    return;
  }

  document.documentElement.dataset.vt = direction;

  const syncUpdate = () => {
    flushSync(() => {
      updateState();
    });
    doResetScroll();
  };

  const cleanup = () => {
    delete document.documentElement.dataset.vt;
    onFinished?.();
  };

  try {
    const transition = doc.startViewTransition({
      update: syncUpdate,
      types: [direction],
    });
    transition.finished.catch(() => {}).finally(cleanup);
  } catch {
    try {
      const transition = doc.startViewTransition(syncUpdate);
      transition.finished.catch(() => {}).finally(cleanup);
    } catch {
      updateState();
      doResetScroll();
      cleanup();
    }
  }
}
