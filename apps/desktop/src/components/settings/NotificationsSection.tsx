import { setAppSettings, useAppSettings } from '@/lib/api';
import type { AppSettings } from '@/lib/bridge';
import { Switch } from '../common';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

type Prefs = AppSettings['notifications'];

/**
 * Settings › Notifications (DESIGN.md §6.19). Card Notify me when: needs permission (also when
 * focused, if that session is not on screen), session finished (cost + files changed), errors /
 * rate limits / outages. Card While you are away: stay in the tray, keep the computer awake. Card Quiet hours: the switch in its header, the time fields below
 * (permission requests still notify).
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
    <>
      <SettingsCard id="notifications-when" title="Notify me when">
        <SetRow row="notify-permission" label="Needs permission" help="Also when focused, if that session isn't on screen">
          <Switch label="Needs permission" checked={n.needsPermission} onChange={(needsPermission) => patch({ needsPermission })} />
        </SetRow>
        <SetRow row="notify-finished" label="Session finished" help="Says what it answered, the files it changed and its cost">
          <Switch label="Session finished" checked={n.sessionFinished} onChange={(sessionFinished) => patch({ sessionFinished })} />
        </SetRow>
        <SetRow row="notify-errors" label="Errors, rate limits and outages" help="Also when a provider stops answering and the session waits for it">
          <Switch label="Errors, rate limits and outages" checked={n.errors} onChange={(errors) => patch({ errors })} />
        </SetRow>
      </SettingsCard>
      <SettingsCard id="notifications-background" title="While you are away">
        <SetRow row="keep-in-tray" label="Stay in the tray when the window is closed" help="So codado can still notify you. Quit codado in the tray menu closes it for good; sessions keep running either way.">
          <Switch label="Stay in the tray when the window is closed" checked={s.keepInTray} onChange={(keepInTray) => void saveSetting('staying in the tray', () => setAppSettings({ keepInTray }))} />
        </SetRow>
        <SetRow row="keep-awake" label="Keep the computer awake" help="While a session is running, it doesn't go to sleep by itself. Not on battery; the screen may still turn off.">
          <Switch label="Keep the computer awake" checked={s.keepAwake} onChange={(keepAwake) => void saveSetting('keeping the computer awake', () => setAppSettings({ keepAwake }))} />
        </SetRow>
      </SettingsCard>
      <SettingsCard
        id="notifications-quiet"
        title="Quiet hours"
        action={<Switch label="Quiet hours" checked={n.quietHours.enabled} onChange={(enabled) => quiet({ enabled })} />}
      >
        <SetRow row="quiet-hours" label="Hours" help="Permission requests still notify">
          <span className="flex flex-wrap items-center gap-1.5 text-xs text-fg-3">
            <input type="time" aria-label="Quiet hours start" value={n.quietHours.from} disabled={!n.quietHours.enabled} onChange={(e) => e.target.value && quiet({ from: e.target.value })} className={timeCls} />
            to
            <input type="time" aria-label="Quiet hours end" value={n.quietHours.to} disabled={!n.quietHours.enabled} onChange={(e) => e.target.value && quiet({ to: e.target.value })} className={timeCls} />
          </span>
        </SetRow>
      </SettingsCard>
    </>
  );
}
