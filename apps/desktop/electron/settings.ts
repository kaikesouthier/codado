/**
 * App-level settings (src/lib/ipc-contract.ts `AppSettings`) persisted as JSON in userData.
 * Every value from disk or from the renderer is validated field by field (`sanitizeSettings`), so
 * a corrupt file or a hostile patch can only ever produce a valid AppSettings. Writes are atomic
 * (temp file + rename) and coalesced. Pure Node (no Electron imports): vitest covers it.
 * Lane "shell".
 */
import { mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { DEFAULT_APP_SETTINGS, type AppSettings, type NotificationPrefs } from '../src/lib/ipc-contract';

type Dict = Record<string, unknown>;

const isDict = (v: unknown): v is Dict => typeof v === 'object' && v !== null && !Array.isArray(v);

function oneOf<T extends string>(v: unknown, allowed: readonly T[], fallback: T): T {
  return typeof v === 'string' && (allowed as readonly string[]).includes(v) ? (v as T) : fallback;
}

function num(v: unknown, min: number, max: number, fallback: number): number {
  return typeof v === 'number' && Number.isFinite(v) ? Math.min(max, Math.max(min, v)) : fallback;
}

function bool(v: unknown, fallback: boolean): boolean {
  return typeof v === 'boolean' ? v : fallback;
}

const HHMM = /^([01]\d|2[0-3]):[0-5]\d$/;
const hhmm = (v: unknown, fallback: string): string => (typeof v === 'string' && HHMM.test(v) ? v : fallback);

/** `ses_<ulid>`-like ids only (they end up in IPC payloads and argv). */
export const SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/;

function notifications(v: unknown, base: NotificationPrefs): NotificationPrefs {
  const d = isDict(v) ? v : {};
  const q = isDict(d.quietHours) ? d.quietHours : {};
  return {
    needsPermission: bool(d.needsPermission, base.needsPermission),
    sessionFinished: bool(d.sessionFinished, base.sessionFinished),
    errors: bool(d.errors, base.errors),
    quietHours: {
      enabled: bool(q.enabled, base.quietHours.enabled),
      from: hhmm(q.from, base.quietHours.from),
      to: hhmm(q.to, base.quietHours.to),
    },
  };
}

/**
 * A valid AppSettings from anything: known fields are type- and range-checked, invalid or missing
 * ones fall back to `base`, unknown fields are dropped. Ranges follow the contract comments
 * (zoom 0.9–1.25 widened to 0.5–2 for accessibility, prose 14–20, code 11–15).
 */
export function sanitizeSettings(raw: unknown, base: AppSettings = DEFAULT_APP_SETTINGS): AppSettings {
  const d = isDict(raw) ? raw : {};
  return {
    theme: oneOf(d.theme, ['dark', 'light', 'system'] as const, base.theme),
    density: oneOf(d.density, ['comfortable', 'compact'] as const, base.density),
    readingFont: oneOf(d.readingFont, ['serif', 'sans'] as const, base.readingFont),
    zoom: num(d.zoom, 0.5, 2, base.zoom),
    proseSize: num(d.proseSize, 12, 24, base.proseSize),
    codeSize: num(d.codeSize, 10, 18, base.codeSize),
    reduceMotion: bool(d.reduceMotion, base.reduceMotion),
    sidebarCollapsed: bool(d.sidebarCollapsed, base.sidebarCollapsed),
    inspectorOpen: bool(d.inspectorOpen, base.inspectorOpen),
    useSystemTitleBar: bool(d.useSystemTitleBar, base.useSystemTitleBar),
    notifications: notifications(d.notifications, base.notifications),
    lastSessionId:
      d.lastSessionId === null ? null : typeof d.lastSessionId === 'string' && SESSION_ID.test(d.lastSessionId) ? d.lastSessionId : base.lastSessionId,
    enterWhileRunning: oneOf(d.enterWhileRunning, ['steer', 'queue'] as const, base.enterWhileRunning),
    browserPane: oneOf(d.browserPane, ['app', 'window'] as const, base.browserPane),
    checkForUpdates: bool(d.checkForUpdates, base.checkForUpdates),
    keepInTray: bool(d.keepInTray, base.keepInTray),
    keepAwake: bool(d.keepAwake, base.keepAwake),
    trayHintShown: bool(d.trayHintShown, base.trayHintShown),
  };
}

/** Apply a (partial, untrusted) patch on top of `base`; nested notification prefs merge. */
export function mergeSettings(base: AppSettings, patch: unknown): AppSettings {
  if (!isDict(patch)) return base;
  const n = isDict(patch.notifications) ? patch.notifications : undefined;
  const merged: Dict = {
    ...base,
    ...patch,
    notifications: n
      ? { ...base.notifications, ...n, quietHours: { ...base.notifications.quietHours, ...(isDict(n.quietHours) ? n.quietHours : {}) } }
      : base.notifications,
  };
  return sanitizeSettings(merged, base);
}

export function settingsEqual(a: AppSettings, b: AppSettings): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * Write `data` to `file` atomically (same-directory temp file, then rename). When any step fails
 * the temp file is removed before the error is rethrown, so a failure never leaves `<file>.<pid>.tmp`
 * behind. A rename that Windows refuses for a moment (an antivirus or indexer holding the target:
 * EPERM / EBUSY / EACCES) is retried a couple of times before giving up.
 */
export function writeFileAtomic(file: string, data: string): void {
  mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.tmp`;
  try {
    writeFileSync(tmp, data);
    for (let attempt = 0; ; attempt++) {
      try {
        renameSync(tmp, file);
        return;
      } catch (e) {
        const code = (e as NodeJS.ErrnoException).code;
        if (attempt >= 2 || (code !== 'EPERM' && code !== 'EBUSY' && code !== 'EACCES')) throw e;
        pause(15 * (attempt + 1));
      }
    }
  } catch (e) {
    try {
      unlinkSync(tmp);
    } catch {
      /* never created, or already gone */
    }
    throw e;
  }
}

/** A few milliseconds of blocking wait (only between rename retries; never on a hot path). */
function pause(ms: number): void {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/** A failed save is retried this many times (250 ms, 500 ms, ... capped at 4 s) before it is given up. */
const MAX_SAVE_RETRIES = 5;

/** Settings in one JSON file; reads once, writes coalesced (`flush` on quit). */
export class SettingsStore {
  private value: AppSettings;
  private timer: ReturnType<typeof setTimeout> | undefined;
  /** The in-memory value has not reached the disk yet; stays set until a write succeeds. */
  private dirty = false;
  private failures = 0;

  constructor(
    private readonly file: string,
    private readonly writeDelayMs = 150,
  ) {
    this.value = SettingsStore.read(file);
  }

  static read(file: string): AppSettings {
    try {
      return sanitizeSettings(JSON.parse(readFileSync(file, 'utf8')));
    } catch {
      return structuredClone(DEFAULT_APP_SETTINGS);
    }
  }

  get(): AppSettings {
    return this.value;
  }

  /** Merge a patch; returns the new settings and whether anything changed. */
  update(patch: unknown): { settings: AppSettings; changed: boolean } {
    const next = mergeSettings(this.value, patch);
    const changed = !settingsEqual(next, this.value);
    if (changed) {
      this.value = next;
      this.dirty = true;
      this.failures = 0;
      clearTimeout(this.timer);
      this.timer = setTimeout(() => this.flush(), this.writeDelayMs);
    }
    return { settings: this.value, changed };
  }

  /**
   * Write now if anything is unsaved. A failed write keeps the store dirty and schedules a retry
   * with backoff (a timer, never a blocking sleep), and the quit-time `flush()` makes one last
   * synchronous attempt, so a transient error (a file another process briefly holds) does not
   * silently lose the change.
   */
  flush(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
    if (!this.dirty) return;
    try {
      writeFileAtomic(this.file, `${JSON.stringify(this.value, null, 2)}\n`);
      this.dirty = false;
      this.failures = 0;
    } catch (e) {
      console.error('[codado] cannot save settings:', (e as Error).message);
      if (++this.failures <= MAX_SAVE_RETRIES) {
        this.timer = setTimeout(() => this.flush(), Math.min(250 * 2 ** (this.failures - 1), 4_000));
        this.timer.unref?.();
      }
    }
  }
}
