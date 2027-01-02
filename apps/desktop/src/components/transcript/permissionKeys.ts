/**
 * Keyboard for permission cards (DESIGN.md §6.11 focus rule, §7):
 * - With focus inside a card: bare A / D / N act on that card. Bare Enter on a control inside the
 *   card (Deny, Always allow, Open session, the note icon, "Show more", …) is left to the browser,
 *   so it activates that control; Enter means "allow once" only on the Allow once button itself
 *   (its own click) or when the card element itself has focus.
 * - From the composer: bare letters are always text (never a decision). A bare Enter in an EMPTY
 *   composer allows the in-session (inline) card of the same pane; tray requests (other sessions)
 *   need Alt or card focus. Text typed in the last second blocks it (type, delete all, Enter).
 * - Alt+Enter / Alt+A / Alt+D / Alt+N always work: the in-session card first, else the tray.
 * - Split view: keys resolve within the pane that has focus (else the active pane), never in the
 *   other pane.
 * - Key presses within 400 ms of a card appearing are ignored.
 * - While a `desktop` tool call runs in any session, every key is ignored (the keys it sends to the
 *   screen must never answer a prompt); clicks still work.
 * One window listener (capture phase, so an empty composer never sees the Enter) serves every
 * mounted card. Lane "transcript".
 */
import { useSyncExternalStore } from 'react';
import { store } from '@/lib/store/store';

export type PermissionKeyAction = 'allow' | 'always' | 'deny' | 'note';

export interface PermissionKeyTarget {
  id: string;
  variant: 'inline' | 'tray';
  /** Request creation time (oldest first). */
  createdAt: number;
  mountedAt: number;
  element(): HTMLElement | null;
  /** Whether "Always allow" is offered (a pattern exists). */
  canAlways: boolean;
  act(action: PermissionKeyAction): void;
}

export const KEY_GUARD_MS = 400;
/** A bare Enter in an empty composer is ignored this long after the composer last changed. */
export const COMPOSER_INPUT_GUARD_MS = 1000;

const targets = new Map<string, PermissionKeyTarget>();
const listeners = new Set<() => void>();
let version = 0;
let installed = false;
let lastComposerInput = Number.NEGATIVE_INFINITY;

function emit() {
  version++;
  listeners.forEach((l) => l());
}

/** The composer: the app's message textarea (aria-label "Message" or data-composer). */
export function isComposer(el: Element | null): el is HTMLTextAreaElement {
  return !!el && el.tagName === 'TEXTAREA' && (el.getAttribute('aria-label') === 'Message' || el.hasAttribute('data-composer'));
}

export function isEditable(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (el as HTMLElement).isContentEditable;
}

/** Elements whose own Enter must win over "allow once". */
const CONTROL =
  'button, a[href], summary, select, [role="button"], [role="link"], [role="menuitem"], [role="tab"], [role="checkbox"], [role="switch"], [role="radio"], [role="option"]';

/** The split-view pane (Stage's `<section data-pane>`) an element lives in. */
export function paneOf(el: Element | null | undefined): Element | null {
  return el?.closest?.('section[data-pane]') ?? null;
}

/**
 * The card bare keys and Alt keys go to when nothing is focused inside a card: the in-session
 * (inline) card first, then the oldest request. With `scope`, only cards inside it count.
 */
export function primaryTarget(scope?: Element | null): PermissionKeyTarget | null {
  let best: PermissionKeyTarget | null = null;
  for (const t of targets.values()) {
    if (scope) {
      const el = t.element();
      if (!el || !scope.contains(el)) continue;
    }
    if (!best) best = t;
    else if (t.variant !== best.variant) best = t.variant === 'inline' ? t : best;
    else if (t.createdAt < best.createdAt) best = t;
  }
  return best;
}

function focusedTarget(active: Element | null): PermissionKeyTarget | null {
  if (!active) return null;
  for (const t of targets.values()) if (t.element()?.contains(active)) return t;
  return null;
}

/** The pane keys resolve in when no card has focus: the focused element's pane, else the active pane. */
function scopeFor(active: Element | null): Element | null {
  return paneOf(active) ?? (typeof document !== 'undefined' ? document.querySelector('section[data-active-pane]') : null);
}

const KEYS: Record<string, PermissionKeyAction> = { enter: 'allow', a: 'always', d: 'deny', n: 'note' };

/** Resolve a keydown to a card action (exported for tests). */
export function resolveKey(
  e: Pick<KeyboardEvent, 'key' | 'code' | 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey' | 'isComposing' | 'repeat'>,
  active: Element | null,
  now: number,
): { target: PermissionKeyTarget; action: PermissionKeyAction } | null {
  if (e.isComposing || e.repeat || e.ctrlKey || e.metaKey || e.shiftKey) return null;
  // Alt+letter yields a different `key` on some layouts; fall back to the physical code.
  const key = e.key.toLowerCase();
  const fromCode = e.code === 'Enter' || e.code === 'NumpadEnter' ? 'enter' : /^Key[ADN]$/.test(e.code) ? e.code.slice(3).toLowerCase() : null;
  const action = KEYS[key] ?? (e.altKey && fromCode ? KEYS[fromCode] : undefined);
  if (!action) return null;
  const focused = focusedTarget(active);
  let target: PermissionKeyTarget | null = null;
  if (focused) {
    if (!e.altKey) {
      // Typing in the card's own note field is text, not a decision.
      if (isEditable(active)) return null;
      // Enter on a control inside the card activates that control natively, never approves.
      if (action === 'allow' && active !== focused.element() && active?.closest(CONTROL)) return null;
    }
    target = focused;
  } else if (e.altKey) {
    target = primaryTarget(scopeFor(active));
  } else if (action === 'allow' && isComposer(active) && active.value.trim() === '' && now - lastComposerInput >= COMPOSER_INPUT_GUARD_MS) {
    // Only the in-session card of this pane; a tray request needs Alt or card focus.
    const p = primaryTarget(scopeFor(active));
    target = p?.variant === 'inline' ? p : null;
  }
  if (!target) return null;
  if (action === 'always' && !target.canAlways) return null;
  if (now - target.mountedAt < KEY_GUARD_MS) return null;
  return { target, action };
}

function onKeyDown(e: KeyboardEvent) {
  if (e.defaultPrevented || !targets.size) return;
  // A modal (palette, model picker, confirm) is open: the cards behind its scrim are not on screen.
  if (document.querySelector('[role="dialog"][data-modal], [role="alertdialog"][data-modal]')) return;
  // The desktop tool is typing on the screen: its keys are not the user's.
  if (store.desktopControlRunning()) return;
  // Alt+D and its like are the shell's while the user types in their terminal.
  if (document.activeElement?.closest('[data-terminal]')) return;
  const r = resolveKey(e, document.activeElement, performance.now());
  if (!r) return;
  e.preventDefault();
  e.stopPropagation();
  r.target.act(r.action);
}

function onInput(e: Event) {
  if (isComposer(e.target instanceof Element ? e.target : null)) lastComposerInput = performance.now();
}

/** Tests: forget the last composer input. */
export function resetComposerInputGuard(): void {
  lastComposerInput = Number.NEGATIVE_INFINITY;
}

export function registerPermissionTarget(t: PermissionKeyTarget): () => void {
  targets.set(t.id, t);
  if (!installed && typeof window !== 'undefined') {
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('input', onInput, true);
    installed = true;
  }
  emit();
  return () => {
    if (targets.get(t.id) === t) targets.delete(t.id);
    if (!targets.size && installed) {
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('input', onInput, true);
      installed = false;
    }
    emit();
  };
}

function subscribe(cb: () => void) {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

/** Whether this card is the one keys go to in its pane (its chips show the live keys). */
export function useIsPrimaryTarget(id: string): boolean {
  return useSyncExternalStore(
    subscribe,
    () => primaryTarget(paneOf(targets.get(id)?.element() ?? null))?.id === id,
    () => false,
  );
}

/** Version counter (tests / hint row). */
export function permissionTargetsVersion(): number {
  return version;
}
