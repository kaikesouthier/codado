/**
 * The updater of the mock bridge (`?update=`), played out in memory so the Updates card, the status
 * bar item and the post-update toast can be developed, tested and screenshotted without a release
 * server. Modes (MOCK_UPDATE_MODES):
 * - `none` (default): checks find nothing newer;
 * - `available`: 0.6.0 is known at load (Windows installer); Install downloads, "restarts" and
 *   comes back updated;
 * - `appimage` / `deb` / `manual`: the same release for those kinds of install (`deb` ends with the
 *   apt command; `manual` only has the release page);
 * - `error`: checks fail; `fail`: the install fails its SHA-256 check;
 * - `updated`: the app has just been updated (the toast and the card's line).
 * Owner: shell lane.
 */
import type { BridgeUpdates, MockUpdateMode } from '../bridge';
import type { UpdateInstallResult, UpdateMethod, UpdateRelease, UpdateState } from '../ipc-contract';

export const MOCK_RELEASE_VERSION = '0.6.0';
const MOCK_PUBLISHED = Date.UTC(2026, 11, 14, 10, 0, 0);
const MOCK_DEB = '/home/alice/Downloads/codado-0.6.0-linux-amd64.deb';
const NOTES = '### Added\n\n- **In-app updates.** codado finds a newer release and installs it when you click.\n';

const FILES: Record<UpdateMethod, { name: string; size: number } | null> = {
  nsis: { name: `codado-${MOCK_RELEASE_VERSION}-win-x64.exe`, size: 104_857_600 },
  appimage: { name: `codado-${MOCK_RELEASE_VERSION}-linux-x86_64.AppImage`, size: 131_072_000 },
  deb: { name: `codado-${MOCK_RELEASE_VERSION}-linux-amd64.deb`, size: 88_080_384 },
  manual: null,
};

function release(method: UpdateMethod): UpdateRelease {
  return {
    version: MOCK_RELEASE_VERSION,
    name: `codado ${MOCK_RELEASE_VERSION}`,
    notes: NOTES,
    page: `https://github.com/kaikesouthier/codado/releases/tag/v${MOCK_RELEASE_VERSION}`,
    publishedAt: MOCK_PUBLISHED,
    file: FILES[method],
  };
}

export interface MockUpdatesOptions {
  mode?: MockUpdateMode;
  current: string;
  /** Delay unit in ms (tests pass 0). */
  step?: number;
  now?: () => number;
}

export function createMockUpdates(opts: MockUpdatesOptions): BridgeUpdates {
  const mode = opts.mode ?? 'none';
  const step = opts.step ?? 150;
  const now = opts.now ?? Date.now;
  const method: UpdateMethod = mode === 'appimage' ? 'appimage' : mode === 'deb' ? 'deb' : mode === 'manual' ? 'manual' : 'nsis';
  const listeners = new Set<(s: UpdateState) => void>();
  const pause = (n = 1) => new Promise((r) => setTimeout(r, step * n));
  const knowsRelease = mode !== 'none' && mode !== 'error' && mode !== 'updated';
  let state: UpdateState = {
    current: opts.current,
    method,
    phase: 'idle',
    progress: null,
    available: knowsRelease ? release(method) : null,
    checkedAt: mode === 'error' ? null : now() - 5 * 60_000,
    error: mode === 'error' ? "Couldn't check for updates: cannot reach https://api.github.com: getaddrinfo ENOTFOUND api.github.com" : null,
    downloaded: null,
    updated: mode === 'updated' ? { from: '0.5.0', to: opts.current, ok: true, daemon: 'The daemon was handed over to the new version; sessions kept running.' } : null,
    automatic: true,
  };
  const set = (patch: Partial<UpdateState>) => {
    state = { ...state, ...patch };
    for (const cb of listeners) cb(state);
  };

  const check = async (): Promise<UpdateState> => {
    set({ phase: 'checking' });
    await pause(2);
    if (mode === 'error') set({ phase: 'idle', error: state.error });
    else set({ phase: 'idle', checkedAt: now(), error: null, available: knowsRelease && state.current !== MOCK_RELEASE_VERSION ? release(method) : null });
    return state;
  };

  const install = async (): Promise<UpdateInstallResult> => {
    const r = state.available;
    if (!r) return { ok: false, message: 'No newer version is known. Check for updates first.' };
    if (method === 'manual') {
      const why = "This copy of codado can't update itself: download the new version from the release page.";
      set({ error: why });
      return { ok: false, message: why };
    }
    const total = r.file?.size ?? null;
    set({ phase: 'downloading', error: null, progress: { received: 0, total } });
    for (let i = 1; i <= 4; i++) {
      await pause();
      set({ progress: { received: Math.round(((total ?? 1) * i) / 4), total } });
    }
    set({ phase: 'verifying', progress: null });
    await pause();
    if (mode === 'fail') {
      const why = `The update wasn't installed: ${r.file?.name} does not match SHA256SUMS.txt (got 3f2a9b0c41d7…, expected 9c41d7e0aa11…)`;
      set({ phase: 'idle', error: why });
      return { ok: false, message: why };
    }
    if (method === 'deb') {
      const command = `sudo apt install '${MOCK_DEB}'`;
      set({ phase: 'idle', downloaded: { path: MOCK_DEB, command } });
      return { ok: true, message: `Downloaded and checked. Install it with: ${command}` };
    }
    set({ phase: 'installing' });
    // The app "restarts" on the new version, and the daemon is handed over.
    void pause(4).then(() =>
      set({
        phase: 'idle',
        current: r.version,
        available: null,
        updated: { from: opts.current, to: r.version, ok: true, daemon: 'The daemon was handed over to the new version; sessions kept running.' },
      }),
    );
    return { ok: true, message: `Installing ${r.version}; codado restarts in a moment.` };
  };

  return {
    getState: async () => state,
    check,
    install,
    dismissNotice: () => set({ updated: null }),
    relaunch: () => console.info('[mock relaunchApp]'),
    onState: (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
  };
}
