/**
 * The updater as the UI sees it (docs/UPDATES_PLAN.md): the state main pushes, "Check now", the
 * install click, the post-update notice. Over `getBridge().updates`; the browser preview has none,
 * and every function then says so instead of failing. Owner: shell lane.
 */
import { useEffect } from 'react';
import { getBridge, type Bridge, type UpdateInstallResult, type UpdateState } from './bridge';
import { setUiValue, useUiValue } from './uiState';

const STATE_KEY = 'app:update-state';
const NOT_AVAILABLE = 'Updates are not available in the browser preview.';

/** The bridge whose updater feeds STATE_KEY (one subscription per bridge, for the app's life). */
let fed: Bridge | null = null;

function follow(): void {
  const bridge = getBridge();
  if (fed === bridge) return;
  fed = bridge;
  // Nothing from another bridge's updater stays on screen.
  setUiValue<UpdateState | null>(STATE_KEY, null);
  const u = bridge.updates;
  if (!u) return;
  u.onState((s) => {
    if (fed === bridge) setUiValue(STATE_KEY, s);
  });
  void u.getState().then(
    (s) => {
      if (fed === bridge) setUiValue(STATE_KEY, s);
    },
    () => {},
  );
}

/** The updater's state; null without an updater (browser preview) or before the first answer. */
export function useUpdateState(): UpdateState | null {
  useEffect(follow, []);
  const [state] = useUiValue<UpdateState | null>(STATE_KEY, null);
  return state;
}

/** "Check now". Never rejects. */
export async function checkForUpdates(): Promise<UpdateState | null> {
  const u = getBridge().updates;
  if (!u) return null;
  follow();
  try {
    const s = await u.check();
    setUiValue(STATE_KEY, s);
    return s;
  } catch {
    return null;
  }
}

/** The user's click: download, verify, install. Never rejects. */
export async function installUpdate(): Promise<UpdateInstallResult> {
  const u = getBridge().updates;
  if (!u) return { ok: false, message: NOT_AVAILABLE };
  follow();
  try {
    return await u.install();
  } catch (e) {
    return { ok: false, message: e instanceof Error ? e.message : String(e) };
  }
}

export function dismissUpdateNotice(): void {
  getBridge().updates?.dismissNotice();
}

export function relaunchApp(): void {
  getBridge().updates?.relaunch();
}

/** "42 %" of a download, or null when the total is unknown. */
export function downloadPercent(p: UpdateState['progress']): number | null {
  if (!p?.total) return null;
  return Math.max(0, Math.min(100, Math.floor((p.received / p.total) * 100)));
}

/** What the install button says for this kind of install. */
export function installLabel(s: UpdateState): string {
  const v = s.available?.version ?? '';
  switch (s.method) {
    case 'nsis':
    case 'appimage':
      return `Install ${v} and restart`;
    case 'deb':
      return `Download ${v}`;
    default:
      return 'Open the release page';
  }
}
