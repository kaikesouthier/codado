/**
 * The one place that hands a URL to the OS (`shell.openExternal`). Every caller (the page's
 * window.open and navigation attempts, the preload's openExternal, the context menu) goes through
 * `openExternalLimited`: the scheme allowlist (`safeExternalUrl`) plus a token bucket per source,
 * so a runaway or hostile page cannot spray the user's desktop with browser tabs or protocol
 * handlers. Overflow is dropped and logged once per episode. Lane "shell".
 */
import { shell } from 'electron';
import { createOpenLimiter, safeExternalUrl, type OpenLimiter } from './platform';

export type ExternalSource = 'page' | 'user';

const limiters: Record<ExternalSource, OpenLimiter> = {
  // window.open / navigation attempts: nothing legitimate needs more than a few per second.
  page: createOpenLimiter({ perSecond: 1, burst: 5 }),
  // A click in the UI (IPC, context menu): generous, still bounded.
  user: createOpenLimiter({ perSecond: 4, burst: 20 }),
};
const dropping: Record<ExternalSource, boolean> = { page: false, user: false };

/** Opens `url` (http, https or mailto only) in the OS handler. False when refused or throttled. */
export async function openExternalLimited(url: unknown, source: ExternalSource): Promise<boolean> {
  const target = safeExternalUrl(url);
  if (!target) return false;
  if (!limiters[source].take()) {
    if (!dropping[source]) {
      dropping[source] = true;
      console.warn(`[codado] too many external link opens (${source}); dropping until it calms down`);
    }
    return false;
  }
  dropping[source] = false;
  try {
    await shell.openExternal(target);
    return true;
  } catch (e) {
    console.warn(`[codado] could not open an external link: ${e instanceof Error ? e.message : String(e)}`);
    return false;
  }
}
