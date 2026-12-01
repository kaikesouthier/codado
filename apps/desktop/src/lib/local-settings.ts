/**
 * App settings persisted in localStorage (browser and mock bridges). Electron keeps them in main.
 * Owner: data lane.
 */
import { DEFAULT_APP_SETTINGS, type AppSettings } from './ipc-contract';

const KEY = 'codado.settings.v1';

export function loadLocalSettings(): AppSettings {
  try {
    const raw = typeof localStorage !== 'undefined' ? localStorage.getItem(KEY) : null;
    if (!raw) return structuredClone(DEFAULT_APP_SETTINGS);
    return mergeSettings(DEFAULT_APP_SETTINGS, JSON.parse(raw) as Partial<AppSettings>);
  } catch {
    return structuredClone(DEFAULT_APP_SETTINGS);
  }
}

export function saveLocalSettings(s: AppSettings): void {
  try {
    localStorage.setItem(KEY, JSON.stringify(s));
  } catch {
    /* private mode / quota: settings stay in memory */
  }
}

export function mergeSettings(base: AppSettings, patch: Partial<AppSettings>): AppSettings {
  return {
    ...base,
    ...patch,
    notifications: {
      ...base.notifications,
      ...(patch.notifications ?? {}),
      quietHours: { ...base.notifications.quietHours, ...(patch.notifications?.quietHours ?? {}) },
    },
  };
}

/** A tiny observable settings holder used by non-Electron bridges. */
export class LocalSettingsStore {
  private value: AppSettings;
  private readonly listeners = new Set<(s: AppSettings) => void>();

  constructor(private readonly persist = true) {
    this.value = persist ? loadLocalSettings() : structuredClone(DEFAULT_APP_SETTINGS);
  }

  get(): AppSettings {
    return this.value;
  }

  set(patch: Partial<AppSettings>): AppSettings {
    this.value = mergeSettings(this.value, patch);
    if (this.persist) saveLocalSettings(this.value);
    for (const cb of this.listeners) cb(this.value);
    return this.value;
  }

  subscribe(cb: (s: AppSettings) => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }
}
