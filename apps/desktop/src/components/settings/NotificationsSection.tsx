import { Bell } from 'lucide-react';
import { setAppSettings, useAppSettings } from '@/lib/api';
import type { AppSettings } from '@/lib/bridge';
import { Switch } from '../common';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

type Prefs = AppSettings['notifications'];

/**
 * Settings › Notifications (DESIGN.md §6.19): needs permission (also when focused, if that session
 * is not on screen), session finished (cost + files changed), errors / rate limits / stalls, quiet
 * hours (time fields; permission requests still notify).
 */
export function NotificationsSection() {
  const s = useAppSettings();
  const n = s.notifications;
  const patch = (p: Partial<Prefs>) => void saveSetting('notifications', () => setAppSettings({ notifications: { ...n, ...p } }));
  const quiet = (p: Partial<Prefs['quietHours']>) => patch({ quietHours: { ...n.quietHours, ...p } });
  // No fixed width: Chromium sizes a time input to its own fields in the current locale (a fixed
  // 84 px clipped the AM/PM of en-US, so 23:00 read as "11:00", LIVE-13).
  const timeCls = 'h-6.5 w-auto rounded-sm border border-border bg-sunken px-2 font-mono text-xs font-semibold text-fg outline-none focus-visible:outline-2 focus-visible:outline-focus disabled:opacity-45';
  return (
    <SettingsCard id="notifications" icon={<Bell size={16} strokeWidth={1.75} />} title="Notifications" description="Native notifications while codado is in the background.">
      <SetRow label="Needs permission" help="Also when focused, if that session isn't on screen">
        <Switch label="Needs permission" checked={n.needsPermission} onChange={(needsPermission) => patch({ needsPermission })} />
      </SetRow>
      <SetRow label="Session finished" help="Includes cost and files changed">
        <Switch label="Session finished" checked={n.sessionFinished} onChange={(sessionFinished) => patch({ sessionFinished })} />
      </SetRow>
      <SetRow label="Errors, rate limits and stalls" help="Stall = no tokens for 5 minutes while running">
        <Switch label="Errors, rate limits and stalls" checked={n.errors} onChange={(errors) => patch({ errors })} />
      </SetRow>
      <SetRow
        label="Quiet hours"
        help={
          <>
            {/* The note is its own line: with full-width time fields it no longer fits beside them,
                and a wrapped "· permission requests…" started its line with the separator. */}
            Permission requests still notify
            <span className="mt-1.5 flex flex-wrap items-center gap-1.5">
              <input type="time" aria-label="Quiet hours start" value={n.quietHours.from} disabled={!n.quietHours.enabled} onChange={(e) => e.target.value && quiet({ from: e.target.value })} className={timeCls} />
              to
              <input type="time" aria-label="Quiet hours end" value={n.quietHours.to} disabled={!n.quietHours.enabled} onChange={(e) => e.target.value && quiet({ to: e.target.value })} className={timeCls} />
            </span>
          </>
        }
      >
        <Switch label="Quiet hours" checked={n.quietHours.enabled} onChange={(enabled) => quiet({ enabled })} />
      </SetRow>
    </SettingsCard>
  );
}
