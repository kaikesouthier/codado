import { setAppSettings, useAppSettings } from '@/lib/api';
import type { AppSettings } from '@/lib/bridge';
import { Kbd, Segmented } from '../common';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

/** DESIGN.md §7 (read-only in v1). Keys are written as Kbd chords; "/" separates alternatives. */
export const SHORTCUTS: Array<{ scope: string; rows: Array<[keys: string, action: string]> }> = [
  {
    scope: 'Global',
    rows: [
      ['Ctrl+K', 'Command palette'],
      ['Ctrl+N / Ctrl+Shift+N', 'New session in current project / pick folder'],
      ['Ctrl+1…9', 'Open the Nth session in sidebar order'],
      ['Ctrl+Tab / Ctrl+Shift+Tab', 'Next / previous session (most recently used)'],
      ['Ctrl+J / Ctrl+Shift+J', 'Next session that needs you / next unread'],
      ['Ctrl+B', 'Sidebar ↔ rail'],
      ['Ctrl+I', 'Inspector'],
      ['Ctrl+Shift+B', 'Browser pane (it leaves F6, Ctrl+K, Ctrl+Shift+B and Ctrl+, to the app)'],
      ['Ctrl+`', 'Terminal (it leaves F6, Ctrl+`, Ctrl+Tab, Ctrl+Shift+B and Ctrl+, to the app; Ctrl+C copies a selection)'],
      ['Ctrl+\\', 'Split view'],
      ['Ctrl+W', 'Close the active split pane (never stops a session)'],
      ['F6 / Shift+F6', 'Cycle focus: sidebar → transcript → composer → terminal → browser → inspector'],
      ['Ctrl+,', 'Settings'],
      ['Ctrl+F / Ctrl+Shift+F', 'Find in session / search all sessions'],
      ['Ctrl+= / Ctrl+- / Ctrl+0', 'Interface size'],
      ['Esc', 'Close the topmost popover, sheet or dialog'],
    ],
  },
  {
    scope: 'Session',
    rows: [
      ['F2', 'Rename'],
      ['Ctrl+T / Ctrl+Shift+T', 'Toggle latest / all thinking blocks'],
      ['End / Ctrl+End', 'Jump to latest'],
      ['Ctrl+Shift+D', 'Toggle the canvas'],
      ['Ctrl+Shift+C', 'Copy last assistant message'],
    ],
  },
  {
    scope: 'Composer',
    rows: [
      ['Enter', 'Send; while codado works, into the running turn (or after it: see above)'],
      ['Ctrl+Enter', 'Steer now: a long command moves to the background (running) / send (idle)'],
      ['Ctrl+Shift+Enter', 'Interrupt and send'],
      ['Shift+Enter', 'New line'],
      ['Up', 'Edit the last queued message (empty composer)'],
      ['Esc', 'Stop (double Esc after 60 s of running)'],
      ['Ctrl+M / Ctrl+E / Ctrl+Shift+M', 'Model picker / cycle effort / permission mode'],
      ['Ctrl+U / Ctrl+V', 'Attach files / paste image'],
      ['@ / /', 'File mention / commands'],
    ],
  },
  {
    scope: 'Permission',
    rows: [
      ['Enter / A / D / N', 'Allow once / always / deny / deny with note (card focused or composer empty)'],
      ['Alt+Enter / Alt+A / Alt+D / Alt+N', 'The same, always (in-session card first, then the tray)'],
    ],
  },
];

/**
 * Settings › Keyboard: the shortcut table of DESIGN.md §7 (read-only in v1). One grid for every
 * scope, so the action column lines up across Global / Session / Composer / Permission; each row is
 * `#settings-row-shortcut-<scope>-<n>` for search results.
 */
export function KeyboardSection() {
  const s = useAppSettings();
  return (
    <>
      <SettingsCard id="keyboard-enter">
        <SetRow row="enter-while-running" label="Enter while codado works" help="Into this turn: read at the next step, running commands go on. After it: waits until the turn ends.">
          <Segmented<AppSettings['enterWhileRunning']>
            label="Enter while codado works"
            value={s.enterWhileRunning}
            onChange={(enterWhileRunning) => void saveSetting('what Enter does', () => setAppSettings({ enterWhileRunning }))}
            items={[
              { value: 'steer', label: 'Into this turn' },
              { value: 'queue', label: 'After it' },
            ]}
          />
        </SetRow>
      </SettingsCard>
      <SettingsCard id="keyboard-table">
        <dl className="m-0 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-5 pb-3 text-xs">
          {SHORTCUTS.map((g, gi) => (
            <div key={g.scope} className="contents">
              <dt className={`col-span-2 mb-1 px-4 pt-3 pb-1 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase ${gi ? 'mt-2 border-t border-border-subtle' : ''}`}>
                {g.scope}
              </dt>
              {g.rows.map(([keys, action], i) => (
                <div key={keys + action} id={`settings-row-shortcut-${g.scope.toLowerCase()}-${i}`} className="col-span-2 grid grid-cols-subgrid">
                  <dt className="flex items-center gap-1 py-0.75 pl-4">
                    {keys.split(' / ').map((k, ki) => (
                      <span key={k} className="flex items-center gap-1">
                        {ki ? (
                          <span className="text-faint" aria-hidden>
                            /
                          </span>
                        ) : null}
                        <Kbd keys={k} />
                      </span>
                    ))}
                  </dt>
                  <dd className="m-0 self-center py-0.75 pr-4 leading-4.5 text-fg-2">{action}</dd>
                </div>
              ))}
            </div>
          ))}
        </dl>
      </SettingsCard>
    </>
  );
}
