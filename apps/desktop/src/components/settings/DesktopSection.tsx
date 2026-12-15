import { ChevronRight, Plus, Trash2 } from 'lucide-react';
import { useEffect, useState, type FormEvent } from 'react';
import { fetchDesktopActivity, updateConfig, useConfig, useConnection, useFeature, useSession } from '@/lib/api';
import { formatDuration, formatRelativeTime } from '@/lib/format';
import type { ConfigPatch, DesktopActivityEntry, DesktopActivityResult, DesktopConfig, DesktopSignal } from '@/lib/protocol/types';
import { Button, IconButton, Input, Kbd, RadioCard, Spinner, Switch, Tag, type TagTone } from '../common';
import { openSession } from '../app/route';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Desktop control: the `desktop` tool (docs/DESKTOP_CONTROL_PLAN.md). Card Desktop tool:
 * the switch (`desktop.enabled`) and Whole screen (`desktop.whole_screen`). Card While it works:
 * the signal (`desktop.signal`: the frame and the pill for the whole reply, or only while an action
 * runs) and the stop hotkey. Card Apps: the allowed and blocked app lists (`desktop.allow_apps`,
 * `desktop.deny_apps`; a patch replaces the whole list, `null` empties it). Card Recent activity:
 * `desktop_activity`, asked again every few seconds while the page is open.
 */

/** What the daemon uses when config.toml has no `[desktop]` (mirrors `DesktopConfig::default`). */
export const DEFAULT_DESKTOP: DesktopConfig = { enabled: false, deny_apps: [], allow_apps: [], signal: 'turn', whole_screen: true };

/** The most apps a list holds (the daemon's `MAX_DESKTOP_APPS`). */
export const MAX_DESKTOP_APPS = 64;

/** How often Recent activity asks the daemon again while the page is on screen. */
export const ACTIVITY_REFRESH_MS = 4000;

/** Entries shown before "Show all". */
const ACTIVITY_SHOWN = 20;

/**
 * Why a name is not one the daemon takes (mirrors `check_desktop_patch`): an executable name such as
 * `notepad` or `notepad.exe`, at most 64 bytes, without a path, a wildcard or a control character.
 * Null when it is fine.
 */
export function appNameProblem(name: string): string | null {
  const n = name.trim();
  if (!n) return 'Name an app.';
  if (/[\\/:]/.test(n)) return 'An app name, not a path: notepad or notepad.exe.';
  if (/[*?]/.test(n)) return 'One app by its name: no wildcards.';
  if (/\p{Cc}/u.test(n)) return 'An app name is one line of text.';
  if (new TextEncoder().encode(n).length > 64) return 'An app name is at most 64 characters.';
  return null;
}

/** A name as the tool compares it: lower case, without `.exe` (`Notepad.EXE` and `notepad` are one app). */
export function appKey(name: string): string {
  return name.trim().toLowerCase().replace(/\.exe$/, '');
}

const OUTCOME: Record<string, { text: string; tone: TagTone }> = {
  done: { text: 'Done', tone: 'ok' },
  refused: { text: 'Refused', tone: 'warn' },
  stopped: { text: 'Stopped', tone: 'neutral' },
  taken_over: { text: 'You took over', tone: 'neutral' },
  error: { text: 'Failed', tone: 'danger' },
};

/** An entry's outcome in plain words ("Done", "You took over"); an unknown one as the daemon sent it. */
export function outcomeText(outcome: string): string {
  return OUTCOME[outcome]?.text ?? outcome.replace(/_/g, ' ');
}

/** "just now", "4m ago", "2h ago", then "Yesterday", "Mon", "Oct 3". */
export function activityTime(at: number, now: number = Date.now()): string {
  const r = formatRelativeTime(at, now);
  if (r === 'now') return 'just now';
  return /^\d+[mh]$/.test(r) ? `${r} ago` : r;
}

/** "1 action", "3 actions", "no actions" (refused before anything ran). */
export function actionCount(n: number): string {
  if (n <= 0) return 'no actions';
  return n === 1 ? '1 action' : `${n} actions`;
}

export function DesktopSection() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  // `desktop_activity` came with the signal, whole-screen and app-list settings: a daemon without
  // it refuses them, so they stay read-only there.
  const current = useFeature('desktop_activity') !== false;
  if (!config) {
    return (
      <SettingsCard>
        <Unsupported>This daemon doesn't share its configuration with the app yet. Desktop control comes from config.toml.</Unsupported>
      </SettingsCard>
    );
  }
  const desktop = { ...DEFAULT_DESKTOP, ...config.desktop };
  const canEdit = canWrite && current;
  const save = (what: string, patch: NonNullable<ConfigPatch['desktop']>) => void saveSetting(what, () => updateConfig({ desktop: patch }));
  const pickSignal = (signal: DesktopSignal) => {
    if (canEdit && signal !== desktop.signal) save('the signal', { signal });
  };
  return (
    <>
      <SettingsCard id="desktop-tool" title="Desktop tool" description="Off unless you turn it on. Read-only sessions can't use it.">
        <SetRow
          row="desktop-enabled"
          label="Desktop control"
          help="Screenshots, mouse and keyboard in the apps on this computer. It asks before each new app unless the session is in Auto. Never codado itself, sign-in prompts or password managers; terminals only if you allow them below."
        >
          <Switch label="Desktop control" checked={desktop.enabled} disabled={!canWrite} onChange={(v) => save('desktop control', { enabled: v })} />
        </SetRow>
        <SetRow
          row="desktop-whole-screen"
          label="Whole screen"
          help="On: when the model names no app, it may see and act on the whole screen, after asking you unless the session is in Auto. Off: it works inside one app at a time. Screenshots cover only the app it works in, and after an action only the part that changed is sent."
        >
          <Switch label="Whole screen" checked={desktop.whole_screen} disabled={!canEdit} onChange={(v) => save('the whole screen setting', { whole_screen: v })} />
        </SetRow>
        {!canWrite ? (
          <Unsupported>This daemon can't change its configuration from the app yet; desktop control comes from config.toml.</Unsupported>
        ) : !current ? (
          <Unsupported>Update the daemon to change the signal, the whole screen and the app lists from here. Until then they come from config.toml.</Unsupported>
        ) : null}
      </SettingsCard>
      <SettingsCard id="desktop-signal" title="While it works" description="You can always see when the model may touch your screen.">
        <SetRow row="desktop-signal" column label="Signal" help="A frame around the app and a pill at the top of the screen.">
          <div role="radiogroup" aria-label="Signal" className="grid grid-cols-2 gap-2">
            <RadioCard
              checked={desktop.signal === 'turn'}
              onSelect={() => pickSignal('turn')}
              title="Whole reply"
              description="From the first screen action of a reply until the reply ends, the frame and the pill stay on: dimmed (“codado may act on Notepad”) while the model thinks, bright while it acts."
            />
            <RadioCard checked={desktop.signal === 'call'} onSelect={() => pickSignal('call')} title="Only while acting" description="The frame and the pill show only while an action runs." />
          </div>
        </SetRow>
        <SetRow
          row="desktop-stop"
          label="Stop hotkey"
          help="Stops the reply at once, and the model can't touch the screen again until you write. If another app holds Ctrl+Alt+Esc, it is Ctrl+Alt+Pause."
        >
          <Kbd keys="Ctrl+Alt+Esc" />
        </SetRow>
      </SettingsCard>
      <SettingsCard id="desktop-apps" title="Apps" description={`By the program's name, such as notepad or notepad.exe: no paths, no wildcards. Up to ${MAX_DESKTOP_APPS} in each list.`}>
        <AppListRow
          field="allow_apps"
          row="desktop-allow-apps"
          label="Allowed apps"
          help="Lifts the default blocks: terminals (Windows Terminal, cmd, PowerShell, Git Bash, WezTerm, Alacritty and others). codado itself, sign-in and credential prompts and password managers stay blocked whatever you add."
          warning="Typing in a terminal runs commands outside the shell tool's rules."
          empty="None. Terminals stay blocked."
          placeholder="windowsterminal"
          apps={desktop.allow_apps}
          disabled={!canEdit}
        />
        <AppListRow
          field="deny_apps"
          row="desktop-deny-apps"
          label="Blocked apps"
          help="Never controlled, on top of the built-in blocks."
          empty="None besides the built-in blocks."
          placeholder="outlook"
          apps={desktop.deny_apps}
          disabled={!canEdit}
        />
      </SettingsCard>
      <ActivityCard />
    </>
  );
}

/**
 * One app list. Adding or removing sends the whole list (`null` once it is empty). A name the daemon
 * would refuse is caught here; anything it refuses anyway shows its message under the field.
 */
function AppListRow({
  field,
  row,
  label,
  help,
  warning,
  empty,
  placeholder,
  apps,
  disabled,
}: {
  field: 'allow_apps' | 'deny_apps';
  row: string;
  label: string;
  help: string;
  warning?: string;
  empty: string;
  placeholder: string;
  apps: string[];
  disabled: boolean;
}) {
  const [value, setValue] = useState('');
  const [refused, setRefused] = useState<string | null>(null);
  const name = value.trim();
  const listed = !!name && apps.some((a) => appKey(a) === appKey(name));
  const problem = !name
    ? null
    : (appNameProblem(name) ?? (listed ? `${name} is already in the list.` : apps.length >= MAX_DESKTOP_APPS ? `A list holds at most ${MAX_DESKTOP_APPS} apps.` : null));
  const write = (next: string[]) => {
    setRefused(null);
    const list = next.length ? next : null;
    const patch: NonNullable<ConfigPatch['desktop']> = field === 'allow_apps' ? { allow_apps: list } : { deny_apps: list };
    return saveSetting(`the ${label.toLowerCase()}`, () => updateConfig({ desktop: patch }), setRefused);
  };
  const add = async (e: FormEvent) => {
    e.preventDefault();
    if (disabled || !name || problem) return;
    if ((await write([...apps, name])) !== null) setValue('');
  };
  const alert = problem ?? refused;
  return (
    <SetRow row={row} column label={label} help={help}>
      {warning ? <p className="m-0 text-xs text-warn">{warning}</p> : null}
      {apps.length ? (
        <ul className="m-0 flex list-none flex-col gap-1 p-0" aria-label={label}>
          {apps.map((app) => (
            <li key={app} className="flex items-center gap-2 rounded-md bg-sunken px-2.5 py-1.5 text-sm">
              <code className="min-w-0 flex-1 truncate text-code-sm text-fg">{app}</code>
              <IconButton label={`Remove ${app} from ${label.toLowerCase()}`} disabled={disabled} onClick={() => void write(apps.filter((a) => a !== app))}>
                <Trash2 size={14} strokeWidth={1.75} />
              </IconButton>
            </li>
          ))}
        </ul>
      ) : (
        <p className="m-0 text-xs text-fg-3">{empty}</p>
      )}
      <form onSubmit={(e) => void add(e)} className="flex items-center gap-2">
        <Input
          aria-label={`Add to ${label.toLowerCase()}`}
          placeholder={placeholder}
          value={value}
          disabled={disabled}
          spellCheck={false}
          onChange={(e) => {
            setValue(e.target.value);
            setRefused(null);
          }}
          boxClassName="min-w-48 flex-1"
          className="font-mono text-code"
          aria-invalid={!!alert}
        />
        <Button type="submit" size="sm" icon={<Plus size={14} strokeWidth={1.75} />} disabled={disabled || !name || !!problem}>
          Add
        </Button>
      </form>
      {alert ? (
        <p role="alert" className="m-0 text-xs text-danger">
          {alert}
        </p>
      ) : null}
    </SetRow>
  );
}

/**
 * `desktop_activity`, asked when the page opens and every few seconds while it is on screen.
 * undefined while unknown, null on a daemon without it (asking stops then).
 */
function useDesktopActivity(): DesktopActivityResult | null | undefined {
  const connected = useConnection().status === 'connected';
  const supported = useFeature('desktop_activity') !== false;
  const [result, setResult] = useState<DesktopActivityResult | null | undefined>(supported ? undefined : null);
  useEffect(() => {
    if (!supported) {
      setResult(null);
      return;
    }
    if (!connected) return;
    let live = true;
    const refresh = () => {
      if (document.hidden) return;
      fetchDesktopActivity().then(
        (r) => {
          if (!live) return;
          setResult(r);
          if (r === null) clearInterval(timer);
        },
        () => {},
      );
    };
    const timer = setInterval(refresh, ACTIVITY_REFRESH_MS);
    const onVisible = () => {
      if (!document.hidden) refresh();
    };
    refresh();
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      live = false;
      clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [connected, supported]);
  return result;
}

function ActivityCard() {
  const activity = useDesktopActivity();
  const [all, setAll] = useState(false);
  const entries = activity?.entries ?? [];
  const shown = all ? entries : entries.slice(0, ACTIVITY_SHOWN);
  const now = Date.now();
  return (
    <SettingsCard id="desktop-activity" title="Recent activity" description="The desktop tool's latest calls, newest first. Kept in memory since the daemon started.">
      <div id="settings-row-desktop-activity" data-settings-row="desktop-activity" className="border-t border-border-subtle">
        {activity === undefined ? (
          <p className="m-0 inline-flex items-center gap-2 px-4 py-3 text-xs text-fg-3">
            <Spinner size={11} decorative /> Asking the daemon…
          </p>
        ) : activity === null ? (
          <p className="m-0 px-4 py-3 text-xs text-fg-3">This daemon doesn't keep a log of desktop actions yet. Update it to see them here.</p>
        ) : !entries.length ? (
          <p className="m-0 px-4 py-3 text-xs text-fg-3">Nothing yet. Each desktop action shows here, with its session.</p>
        ) : (
          <ul className="m-0 list-none p-0" aria-label="Recent desktop activity">
            {shown.map((e, i) => (
              <ActivityRow key={`${e.session_id}:${e.at}:${i}`} entry={e} now={now} />
            ))}
          </ul>
        )}
        {entries.length > shown.length ? (
          <div className="border-t border-border-subtle px-4 py-2">
            <Button variant="ghost" size="sm" onClick={() => setAll(true)}>
              Show all {entries.length}
            </Button>
          </div>
        ) : null}
      </div>
    </SettingsCard>
  );
}

/** One call: the session's title (a click opens it), the app, when, how many actions, how it ended. */
function ActivityRow({ entry, now }: { entry: DesktopActivityEntry; now: number }) {
  const session = useSession(entry.session_id);
  const title = session ? session.title || 'Untitled session' : 'A session that is gone';
  const outcome = OUTCOME[entry.outcome];
  const body = (
    <>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-semibold text-fg">{title}</span>
        <span className="block truncate text-xs text-fg-3">
          {entry.app ? <span className="font-mono text-code-sm text-fg-2">{entry.app}</span> : <span className="text-fg-2">Whole screen</span>}
          {` · ${activityTime(entry.at, now)} · ${actionCount(entry.actions)} · ${formatDuration(entry.duration_ms)}`}
        </span>
      </span>
      <Tag tone={outcome?.tone ?? 'neutral'}>{outcomeText(entry.outcome)}</Tag>
    </>
  );
  return (
    <li data-desktop-activity={entry.session_id} className="border-t border-border-subtle first:border-t-0">
      {session ? (
        <button
          type="button"
          onClick={() => openSession(entry.session_id)}
          title="Open this session"
          className="flex w-full items-center gap-3 px-4 py-2.5 text-left transition-colors duration-(--dur-fast) hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
        >
          {body}
          <ChevronRight size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
        </button>
      ) : (
        <div className="flex items-center gap-3 px-4 py-2.5">{body}</div>
      )}
    </li>
  );
}
