import { Plus, Trash2 } from 'lucide-react';
import { useState, type FormEvent } from 'react';
import { updateConfig, updateConfigFrom, useConfig, useFeature } from '@/lib/api';
import type { SafetyAction, SafetyAllow, SafetyCategory, SafetyConfig } from '@/lib/protocol/types';
import { Button, IconButton, Input, Segmented, Switch, Tag } from '../common';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Safety: the hard limits (docs/security/HARD_LIMITS_PLAN.md). They hold in every
 * permission mode, Auto included, and for agents. Only the user changes them, here or in
 * config.toml: the agent cannot. Card Limits: what each category does. Card In Auto: wait for the
 * user instead of running with a note, and stricter limits after untrusted content. Card
 * Exceptions: narrow ones (one category, and one command or one host).
 */

/** The categories a setting changes, in the order the page shows them. `codado` has none. */
export const SAFETY_CATEGORIES: ReadonlyArray<{ id: Exclude<SafetyCategory, 'codado'>; label: string; help: string }> = [
  { id: 'download_run', label: 'Download and run', help: 'Running what comes from the network: curl | sh, iex (iwr …), a downloaded program, remote shells.' },
  { id: 'install', label: 'Installing software', help: 'Outside the project: system packages, global npm or pip, programs copied onto the PATH. npm ci and cargo build keep flowing.' },
  { id: 'new_dependency', label: 'New dependency', help: 'A package added to the project by name. A note by default, so you can catch a typosquatted name.' },
  { id: 'persistence', label: 'Persistence', help: 'Things that run later on their own: startup entries, scheduled tasks, services, shell profiles, git hooks.' },
  { id: 'weakening', label: 'Weakening security', help: 'Turning off the firewall or antivirus, sudo, changing who may run what, trusting a certificate.' },
  { id: 'credentials', label: 'Credentials and exfiltration', help: 'Reading keys, tokens and browser data, or sending files to a host that is not this computer.' },
  { id: 'hidden', label: 'Hidden commands', help: 'Encoded or assembled commands whose meaning is hidden: -EncodedCommand, base64 piped into a shell.' },
];

export const SAFETY_LABEL: Record<SafetyCategory, string> = {
  ...(Object.fromEntries(SAFETY_CATEGORIES.map((c) => [c.id, c.label])) as Record<Exclude<SafetyCategory, 'codado'>, string>),
  codado: 'codado itself',
};

const ACTIONS: ReadonlyArray<{ value: SafetyAction; label: string }> = [
  { value: 'off', label: 'Off' },
  { value: 'note', label: 'Note' },
  { value: 'ask', label: 'Ask' },
  { value: 'refuse', label: 'Refuse' },
];

/** What the daemon uses when config.toml has no `[safety]` (mirrors `SafetyConfig::default`). */
export const DEFAULT_SAFETY: SafetyConfig = {
  download_run: 'ask',
  install: 'ask',
  new_dependency: 'note',
  persistence: 'ask',
  weakening: 'ask',
  credentials: 'ask',
  hidden: 'ask',
  auto_waits: false,
  tighten_after_untrusted: true,
  allow: [],
};

/** Why an exception is not narrow enough (mirrors `SafetyAllow::problem`); null when it is fine. */
export function allowProblem(a: SafetyAllow): string | null {
  if (a.category === 'codado') return 'The codado category has no exceptions.';
  if (a.exact_command != null) {
    if (a.command != null || a.host != null) return 'An exception names one command, one exact command or one host.';
    if (!a.exact_command.trim()) return 'An exact command exception needs a command.';
    // Matched as written: `*` and `?` are part of the command.
    return /[\n\r]/.test(a.exact_command) ? 'An exact command exception is one line.' : null;
  }
  const command = a.command?.trim() ?? '';
  const host = a.host?.trim() ?? '';
  if (command && host) return 'An exception names a command or a host, not both.';
  if (!command && !host) return 'Name a command or a host.';
  if (command) {
    const stem = command.endsWith('*') ? command.slice(0, -1).trimEnd() : command;
    if (!stem || /^[*? ]+$/.test(stem)) return 'A command exception needs a command, not a wildcard.';
    if (/[*?\n\r]/.test(stem)) return 'Use the exact command, or a prefix followed by " *".';
    if (command.endsWith('*') && !command.endsWith(' *')) return 'A prefix exception ends with a space and "*".';
    return null;
  }
  if (/[*/ ?@:]/.test(host) && !host.startsWith('[')) return 'One host name, exactly: no scheme, path or wildcard.';
  return null;
}

/** One exception's identity: the same category and command or host, matched the same way. */
export function allowKey(a: SafetyAllow): string {
  return JSON.stringify([a.category, a.command ?? null, a.exact_command ?? null, a.host ?? null]);
}

/** How an exception matches, in a word: one host, one exact command, or every command a prefix starts. */
export function allowMatch(a: SafetyAllow): 'host' | 'exact' | 'prefix' | 'command' {
  if (a.exact_command != null) return 'exact';
  if (!a.command) return 'host';
  return a.command.trim().endsWith(' *') ? 'prefix' : 'command';
}

/** What an exception names: its command, exact command or host. */
export function allowText(a: SafetyAllow): string {
  return a.exact_command ?? a.command ?? a.host ?? '';
}

/** The row id of a category on this page (`#settings-row-safety-<id>`). */
export function safetyRow(id: SafetyCategory): string {
  return `safety-${id.replace(/_/g, '-')}`;
}

export function SafetySection() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  const safety = config?.safety ?? DEFAULT_SAFETY;
  if (!config) {
    return (
      <SettingsCard>
        <Unsupported>This daemon doesn't share its configuration with the app yet. The limits come from config.toml.</Unsupported>
      </SettingsCard>
    );
  }
  const save = (what: string, patch: Partial<SafetyConfig>) => void saveSetting(what, () => updateConfig({ safety: patch }));
  return (
    <>
      <SettingsCard id="safety-limits" title="Limits" description="Checked before every tool call, in every permission mode, Auto included, and for agents. In Auto a flagged call runs with a note (only Refuse stops it there, and codado's own guards).">
        {SAFETY_CATEGORIES.map((c) => (
          <SetRow key={c.id} row={safetyRow(c.id)} label={c.label} help={c.help}>
            <Segmented
              label={c.label}
              items={ACTIONS.map((a) => ({ ...a, disabled: !canWrite }))}
              value={safety[c.id]}
              onChange={(v) => {
                if (v !== safety[c.id]) save(`the ${c.label.toLowerCase()} limit`, { [c.id]: v });
              }}
            />
          </SetRow>
        ))}
        <SetRow row="safety-codado" label="codado itself" help="Changing codado's settings, permission mode, keys, database or logs. The file tools are always refused; a command that reaches codado asks, and in Auto is refused unless Wait for me in Auto is on. No setting or exception changes that.">
          <Tag tone="outline">Always</Tag>
        </SetRow>
        <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">
          Best effort: the commands are read with real shell parsers, and anything hidden or too unusual to read is asked about or refused (in Auto, noted). Off means the ordinary permission
          mode decides; Note runs the call and tells you; Ask asks you, allow once only (in Auto the call runs with a note instead, unless Wait for me in Auto is on); Refuse never runs it.
        </p>
      </SettingsCard>
      <SettingsCard id="safety-auto" title="In Auto" description="Sessions in Auto usually run without you.">
        <SetRow
          row="safety-auto-waits"
          label="Wait for me in Auto"
          help="Off: in Auto, a call a limit would ask about runs with a note and the session goes on. On: the session stops and waits for your answer."
        >
          <Switch label="Wait for me in Auto" checked={safety.auto_waits} disabled={!canWrite} onChange={(v) => save('Wait for me in Auto', { auto_waits: v })} />
        </SetRow>
        <SetRow
          row="safety-tighten"
          label="Stricter after outside content"
          help="Once a turn has read a web page, search results, a download, git history, a background job's output, an agent's report, another tool's output or a file outside the workspace, Off and Note act as Ask for the rest of it: in the ask modes they ask, and in Auto they are only noted (or ask with Wait for me in Auto on). Agents it starts begin the same way."
        >
          <Switch
            label="Stricter after outside content"
            checked={safety.tighten_after_untrusted}
            disabled={!canWrite}
            onChange={(v) => save('Stricter after outside content', { tighten_after_untrusted: v })}
          />
        </SetRow>
      </SettingsCard>
      <ExceptionsCard allow={safety.allow} canWrite={canWrite} />
    </>
  );
}

const MATCH_LABEL: Record<ReturnType<typeof allowMatch>, string> = { host: 'host', exact: 'exact command', prefix: 'prefix', command: 'command' };
const MATCH_HELP: Record<ReturnType<typeof allowMatch>, string> = {
  host: 'This host name, exactly.',
  exact: 'Only this command, exactly as written (a trailing * is part of it).',
  prefix: 'Every command that starts with what comes before " *".',
  command: 'This command, exactly.',
};

function ExceptionsCard({ allow, canWrite }: { allow: SafetyAllow[]; canWrite: boolean }) {
  const [category, setCategory] = useState<Exclude<SafetyCategory, 'codado'>>('download_run');
  const [kind, setKind] = useState<'command' | 'host'>('command');
  const [value, setValue] = useState('');
  const draft: SafetyAllow = kind === 'command' ? { category, command: value.trim() } : { category, host: value.trim() };
  const problem = value.trim() ? allowProblem(draft) : null;
  // Each change is made to the list as the daemon has it now (config.toml read again), so an
  // exception added there by hand meanwhile is never dropped.
  const write = (change: (current: SafetyAllow[]) => SafetyAllow[] | null) =>
    saveSetting('the exceptions', () =>
      updateConfigFrom((c) => {
        const next = change(c.safety?.allow ?? []);
        return next ? { safety: { allow: next } } : null;
      }),
    );
  const add = async (e: FormEvent) => {
    e.preventDefault();
    if (!canWrite || !value.trim() || problem) return;
    const same = (list: SafetyAllow[]) => list.some((a) => allowKey(a) === allowKey(draft));
    if (!same(allow) && (await write((current) => (same(current) ? null : [...current, draft]))) !== null) setValue('');
  };
  return (
    <SettingsCard id="safety-exceptions" title="Exceptions" description="Let one command or one host through one limit. The agent can never add one.">
      <SetRow row="safety-exceptions" column label="Exceptions" help="A command is matched exactly, or as a prefix when it ends with ” *” (brew install *). A host is one name, exactly.">
        {allow.length ? (
          <ul className="m-0 flex list-none flex-col gap-1 p-0" aria-label="Exceptions">
            {allow.map((a) => (
              <li key={allowKey(a)} className="flex items-center gap-2 rounded-md bg-sunken px-2.5 py-1.5 text-sm">
                <Tag tone="outline">{SAFETY_LABEL[a.category]}</Tag>
                <code className="min-w-0 flex-1 truncate text-code-sm text-fg">{allowText(a)}</code>
                <span className="text-xs text-fg-3" title={MATCH_HELP[allowMatch(a)]}>
                  {MATCH_LABEL[allowMatch(a)]}
                </span>
                <IconButton
                  label={`Remove the exception for ${allowText(a)}`}
                  disabled={!canWrite}
                  onClick={() => void write((current) => current.filter((b) => allowKey(b) !== allowKey(a)))}
                >
                  <Trash2 size={14} strokeWidth={1.75} />
                </IconButton>
              </li>
            ))}
          </ul>
        ) : (
          <p className="m-0 text-xs text-fg-3">None. A call a limit stops says how to add one.</p>
        )}
        <form onSubmit={(e) => void add(e)} className="flex flex-wrap items-center gap-2">
          <select
            aria-label="Limit"
            value={category}
            disabled={!canWrite}
            onChange={(e) => setCategory(e.target.value as Exclude<SafetyCategory, 'codado'>)}
            className="h-8 rounded-md border border-border bg-sunken px-2 text-sm text-fg"
          >
            {SAFETY_CATEGORIES.map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
              </option>
            ))}
          </select>
          <Segmented<'command' | 'host'>
            label="Exception for"
            items={[
              { value: 'command', label: 'Command', disabled: !canWrite },
              { value: 'host', label: 'Host', disabled: !canWrite },
            ]}
            value={kind}
            onChange={setKind}
          />
          <Input
            aria-label={kind === 'command' ? 'Command' : 'Host'}
            placeholder={kind === 'command' ? 'brew install *' : 'sh.rustup.rs'}
            value={value}
            disabled={!canWrite}
            onChange={(e) => setValue(e.target.value)}
            boxClassName="min-w-48 flex-1"
            aria-invalid={!!problem}
          />
          <Button type="submit" size="sm" icon={<Plus size={14} strokeWidth={1.75} />} disabled={!canWrite || !value.trim() || !!problem}>
            Add
          </Button>
        </form>
        {problem ? (
          <p role="alert" className="m-0 text-xs text-danger">
            {problem}
          </p>
        ) : null}
      </SetRow>
    </SettingsCard>
  );
}
