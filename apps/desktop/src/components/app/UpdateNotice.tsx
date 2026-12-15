import { useEffect, useState } from 'react';
import { dismissUpdateNotice, useUpdateState } from '@/lib/updates';
import { openSettings } from './route';
import { pushToast } from './toastStore';

/** How long the "Updated" toast waits for the daemon hand-off to report before it shows without it. */
export const DAEMON_WAIT_MS = 20_000;

/**
 * Once, after an in-app update (docs/UPDATES_PLAN.md): a toast "Updated to codado X" with what
 * happened to the daemon (the new app hands it over at start-up), or an error toast when the
 * installer ran and this is still the old version. Main then forgets it (dismissNotice).
 */
export function UpdateNotice() {
  const s = useUpdateState();
  const updated = s?.updated ?? null;
  const [waited, setWaited] = useState(false);

  useEffect(() => {
    if (!updated?.ok || updated.daemon !== null) return;
    const t = setTimeout(() => setWaited(true), DAEMON_WAIT_MS);
    return () => clearTimeout(t);
  }, [updated?.ok, updated?.daemon]);

  useEffect(() => {
    if (!updated) return;
    const open = { label: 'Updates', onClick: () => openSettings('daemon', 'update-status') };
    if (!updated.ok) {
      pushToast({
        kind: 'error',
        key: 'app:update-notice',
        title: `The update to codado ${updated.to} didn't install`,
        body: `This is still ${updated.from}. Settings › Daemon & about › Updates tries again.`,
        actions: [open],
      });
    } else if (updated.daemon !== null || waited) {
      pushToast({
        kind: 'info',
        key: 'app:update-notice',
        title: `Updated to codado ${updated.to}`,
        body: updated.daemon ?? undefined,
        ttl: 10_000,
      });
    } else {
      return;
    }
    dismissUpdateNotice();
  }, [updated, waited]);

  return null;
}
