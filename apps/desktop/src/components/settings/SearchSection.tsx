import { ArrowDown, ArrowUp, ArrowUpRight, Globe, KeyRound, MoreHorizontal, Play, Trash2 } from 'lucide-react';
import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { fetchSearchEngines, setSearchKey, testSearchEngine, updateConfig, updateConfigFrom, useConfig, useConnection, useNow } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { formatClock } from '@/lib/format';
import type { SearchEngineStatus, SearchMode, TestSearchEngineResult } from '@/lib/protocol/types';
import { Button, ConfirmDialog, IconButton, Input, Menu, Segmented, Spinner, Switch, Tag, cx, type MenuItem } from '../common';
import { openSettings } from '../app/route';
import { pushToast } from '../app/toastStore';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

/** What one search costs across the engines that would run, in dollars. */
export function costPerSearch(engines: readonly SearchEngineStatus[], mode: SearchMode): number {
  const ready = engines.filter((e) => e.role === 'api' && e.state === 'ready');
  const running = mode === 'all' ? ready : ready.slice(0, 1);
  return running.reduce((sum, e) => sum + e.price_per_1000, 0) / 1000;
}

/** "About $0.0018 a search ($1.75 per 1,000)"; a line of its own when nothing is set up or all is free. */
export function costText(engines: readonly SearchEngineStatus[], mode: SearchMode): string {
  if (!engines.some((e) => e.role === 'api' && e.state === 'ready')) {
    if (engines.some((e) => e.role === 'backup' && e.state === 'ready')) return 'Free: searches use Codado Search. Add a key below to search with more engines.';
    return 'No search API is set up. Searches use Bing as a last resort, which often answers scripts with unrelated pages.';
  }
  const cost = costPerSearch(engines, mode);
  if (cost === 0) return 'Free: the engines in use charge nothing.';
  const per1000 = (cost * 1000).toFixed(2).replace(/\.00$/, '');
  return `About $${cost.toFixed(4)} a search ($${per1000} per 1,000)${mode === 'first' ? ', when the first engine answers' : ''}.`;
}

/** The order as the daemon should keep it after moving `id` one place: every engine named, so it stays put. */
export function movedOrder(engines: readonly SearchEngineStatus[], id: string, by: -1 | 1): string[] {
  const ids = engines.filter((e) => e.role === 'api').map((e) => e.id);
  const at = ids.indexOf(id);
  const to = at + by;
  if (at < 0 || to < 0 || to >= ids.length) return ids;
  const [moved] = ids.splice(at, 1);
  ids.splice(to, 0, moved!);
  return ids;
}

function keyFailed(e: SearchEngineStatus): boolean {
  return e.state === 'bad_key' || e.state === 'out_of_credit';
}

function statusLine(e: SearchEngineStatus): { text: string; tone: 'ok' | 'warn' | 'danger' | 'muted' } {
  switch (e.state) {
    case 'ready':
      return { text: 'Ready', tone: 'ok' };
    case 'off':
      return { text: 'Off', tone: 'muted' };
    case 'needs_key':
      return { text: 'Needs a key', tone: 'muted' };
    case 'needs_url':
      return { text: 'Needs an address', tone: 'muted' };
    case 'resting':
      return { text: e.resting_until ? `Resting until ${formatClock(e.resting_until)}` : 'Resting', tone: 'warn' };
    case 'bad_key':
      return { text: 'Key rejected', tone: 'danger' };
    case 'out_of_credit':
      return { text: 'Out of credit', tone: 'danger' };
    default:
      return { text: e.state, tone: 'muted' };
  }
}

/**
 * Settings › Web search: how `web_search` uses its engines. One row per engine: on/off, status, key
 * (or the DeepSeek provider's, or a SearXNG address), a free-allowance note, and ⋯ for testing and
 * ordering. Keys go to the daemon via `set_search_key` and are never read back.
 */
/**
 * The engines' names for "Search settings" (asked once per connection while Settings is open),
 * so "brave" finds Brave Search's row without opening the Web search page.
 */
export function useSearchEngineNames(): ReadonlyArray<{ id: string; name: string }> {
  const connected = useConnection().status === 'connected';
  const [names, setNames] = useState<ReadonlyArray<{ id: string; name: string }>>([]);
  useEffect(() => {
    if (!connected) return;
    let live = true;
    fetchSearchEngines()
      .then((list) => live && list && setNames(list.map((e) => ({ id: e.id, name: e.label }))))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [connected]);
  return names;
}

export function SearchSection() {
  const config = useConfig();
  const connected = useConnection().status === 'connected';
  const now = useNow(30_000);
  /** undefined while unknown, null on a daemon that has no such command. */
  const [engines, setEngines] = useState<readonly SearchEngineStatus[] | null | undefined>(undefined);
  const refresh = useCallback(async () => {
    const list = await fetchSearchEngines().catch(() => undefined);
    if (list !== undefined) setEngines(list);
  }, []);
  // `config_updated` covers keys and settings, a provider's key included; rests end with time.
  const resting = !!engines?.some((e) => e.state === 'resting');
  useEffect(() => {
    if (connected) void refresh();
  }, [connected, config, refresh, resting ? now : 0]);

  const mode: SearchMode = config?.search?.mode ?? 'all';
  const disabled = config?.search?.disabled ?? [];
  // On the list as the daemon has it now: an engine turned off in config.toml meanwhile stays off.
  const setEnabled = (id: string, on: boolean) => {
    void saveSetting('the engine setting', () =>
      updateConfigFrom((c) => {
        const current = c.search?.disabled ?? [];
        return { search: { disabled: on ? current.filter((d) => d !== id) : [...new Set([...current, id])] } };
      }),
    );
  };
  const move = (id: string, by: -1 | 1) => {
    void saveSetting('the engine order', () => updateConfig({ search: { order: movedOrder(engines ?? [], id, by) } }));
  };

  return (
    <SettingsCard id="search">
      {engines === null ? (
        <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">This daemon has no search settings yet. Update it to use them.</p>
      ) : engines === undefined ? (
        <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">Waiting for the daemon's engine list…</p>
      ) : (
        <>
          <SetRow row="search-mode" label="Search with" help={costText(engines, mode)}>
            <Segmented<SearchMode>
              label="How engines are used"
              value={mode}
              items={[
                { value: 'all', label: 'All at once' },
                { value: 'first', label: 'One at a time' },
              ]}
              onChange={(m) => void saveSetting('the search mode', () => updateConfig({ search: { mode: m } }))}
            />
          </SetRow>
          {engines.map((e) => (
            <EngineRow
              key={e.id}
              engine={e}
              searxngUrl={config?.search?.searxng_url ?? ''}
              canMoveUp={e.role === 'api' && engines.filter((x) => x.role === 'api')[0]?.id !== e.id}
              canMoveDown={e.role === 'api' && engines.filter((x) => x.role === 'api').at(-1)?.id !== e.id}
              onToggle={(on) => setEnabled(e.id, on)}
              onMove={(by) => move(e.id, by)}
              onChanged={refresh}
            />
          ))}
        </>
      )}
    </SettingsCard>
  );
}

function EngineRow({
  engine: e,
  searxngUrl,
  canMoveUp,
  canMoveDown,
  onToggle,
  onMove,
  onChanged,
}: {
  engine: SearchEngineStatus;
  searxngUrl: string;
  canMoveUp: boolean;
  canMoveDown: boolean;
  onToggle(on: boolean): void;
  onMove(by: -1 | 1): void;
  onChanged(): Promise<void>;
}) {
  const borrowsKey = e.id === 'deepseek';
  const ownKey = e.takes_key && !borrowsKey;
  const [editing, setEditing] = useState(false);
  const [focusKey, setFocusKey] = useState(false);
  const [result, setResult] = useState<TestSearchEngineResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const askForKey = ownKey && e.enabled && ((e.needs_key && !e.has_api_key) || keyFailed(e));

  const test = async () => {
    setTesting(true);
    try {
      setResult(await testSearchEngine(e.id));
      await onChanged();
    } catch (err) {
      setResult({ ok: false, latency_ms: null, results: null, error: err instanceof Error ? err.message : String(err) });
    } finally {
      setTesting(false);
    }
  };

  const status = statusLine(e);
  const shown =
    result && !testing
      ? result.ok
        ? { text: `Works · ${result.results ?? 0} results${result.latency_ms != null ? ` · ${(result.latency_ms / 1000).toFixed(1)} s` : ''}`, tone: 'ok' as const }
        : { text: 'Test failed', tone: 'danger' as const }
      : status;

  const items: Array<MenuItem | 'separator'> = [];
  if (e.state !== 'needs_key' && e.state !== 'needs_url' && e.enabled) items.push({ label: 'Test a search', icon: <Play size={14} />, onSelect: () => void test() });
  if (e.key_url) items.push({ label: 'Get a key', icon: <ArrowUpRight size={14} />, onSelect: () => void getBridge().openExternal(e.key_url!) });
  if (canMoveUp) items.push({ label: 'Move up', icon: <ArrowUp size={14} />, onSelect: () => onMove(-1) });
  if (canMoveDown) items.push({ label: 'Move down', icon: <ArrowDown size={14} />, onSelect: () => onMove(1) });
  if (ownKey && e.has_api_key) {
    if (items.length) items.push('separator');
    items.push({ label: 'Remove key…', icon: <Trash2 size={14} />, destructive: true, onSelect: () => setConfirmRemove(true) });
  }
  const menu = items.length ? (
    <Menu
      align="end"
      label={`${e.label} options`}
      trigger={
        <IconButton label={`${e.label} options`}>
          <MoreHorizontal size={16} strokeWidth={1.75} />
        </IconButton>
      }
      items={items}
    />
  ) : null;

  return (
    <div id={`settings-row-engine-${e.id}`} data-search-engine={e.id} className="grid grid-cols-1 gap-2 border-t border-border-subtle px-4 py-3">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
          <Globe size={16} strokeWidth={1.75} aria-hidden />
        </span>
        <span className="min-w-0">
          <span className="flex items-center gap-2 font-semibold text-fg">
            {e.label}
            {e.role === 'backup' ? <Tag>Backup</Tag> : null}
            {e.role === 'last_resort' ? <Tag>Last resort</Tag> : null}
            {e.role === 'named_only' ? <Tag>On request</Tag> : null}
          </span>
          {e.host ? <span className="block truncate font-mono text-code-sm leading-[1.3] text-fg-3">{e.host}</span> : null}
        </span>
        <span className={cx('tnum ml-auto inline-flex min-w-0 items-center gap-1.5 text-xs whitespace-nowrap', shown.tone === 'warn' ? 'text-warn' : shown.tone === 'danger' ? 'text-danger' : 'text-fg-3')}>
          {testing ? (
            <Spinner size={11} decorative />
          ) : (
            <span aria-hidden className={cx('size-1.5 shrink-0 rounded-full', shown.tone === 'ok' ? 'bg-ok' : shown.tone === 'warn' ? 'bg-st-attn' : shown.tone === 'danger' ? 'bg-st-error' : 'border-[1.5px] border-st-idle')} />
          )}
          <span className="truncate">{testing ? 'Testing…' : shown.text}</span>
        </span>
        <Switch label={`Use ${e.label}`} checked={e.enabled} onChange={onToggle} />
        {!e.takes_key && e.id !== 'searxng' ? menu : null}
      </div>
      <p className="m-0 pl-10.5 text-xs text-fg-3">{e.note}</p>
      {e.detail && e.state !== 'needs_key' ? (
        <p className="m-0 ml-10.5 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-xs leading-[1.5] text-fg-2">
          {e.label} {e.detail}.
        </p>
      ) : null}
      {result && !result.ok && result.error && !testing ? (
        <p role="alert" className="m-0 pl-10.5 text-xs text-danger">
          {result.error}
        </p>
      ) : null}
      {borrowsKey ? (
        <div className="flex items-center gap-2 pl-10.5">
          <span className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border border-border bg-sunken px-2.5 text-xs text-fg-3">
            <KeyRound size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
            <span className="truncate">{e.has_api_key ? `Uses your DeepSeek provider key (${e.api_key_hint ?? '…'})` : 'Uses the DeepSeek provider key, which is not set'}</span>
          </span>
          {!e.has_api_key ? (
            <Button variant="secondary" onClick={() => openSettings('providers')}>
              Open Providers
            </Button>
          ) : null}
          {menu}
        </div>
      ) : e.id === 'searxng' ? (
        <SearxngAddress value={searxngUrl} menu={menu} />
      ) : !ownKey ? null : editing || askForKey ? (
        <KeyField
          engine={e}
          autoFocus={focusKey}
          danger={keyFailed(e)}
          onCancel={
            askForKey
              ? undefined
              : () => {
                  setFocusKey(false);
                  setEditing(false);
                }
          }
          onSaved={async (r) => {
            setFocusKey(false);
            setEditing(false);
            setResult(r);
            await onChanged();
          }}
          menu={menu}
        />
      ) : (
        <div className="flex items-center gap-2 pl-10.5">
          <span className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border border-border bg-sunken px-2.5 font-mono text-code leading-none text-fg-2" title="Keys are never sent back to the app; only the last four characters are known.">
            <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
            {e.has_api_key ? (
              <span className="truncate" aria-label={`Key ending in ${(e.api_key_hint ?? '').replace(/^…/, '')}`}>
                {'•'.repeat(18)}
                {(e.api_key_hint ?? '').replace(/^…/, '')}
              </span>
            ) : (
              <span className="truncate font-sans text-xs text-fg-3">{e.needs_key ? 'No key' : 'No token (optional)'}</span>
            )}
          </span>
          <Button
            variant="secondary"
            onClick={() => {
              setFocusKey(true);
              setEditing(true);
            }}
          >
            {e.has_api_key ? 'Replace' : e.needs_key ? 'Add key' : 'Add token'}
          </Button>
          {menu}
        </div>
      )}
      <ConfirmDialog
        open={confirmRemove}
        onOpenChange={setConfirmRemove}
        title={`Remove the ${e.label} key?`}
        body={`Searches stop using ${e.label}. The key is deleted from the daemon's .env.`}
        confirmLabel="Remove key"
        destructive
        onConfirm={() =>
          void saveSetting('the key', () => setSearchKey(e.id, null)).then(() => {
            setResult(null);
            void onChanged();
          })
        }
      />
    </div>
  );
}

function KeyField({
  engine: e,
  autoFocus,
  danger,
  onCancel,
  onSaved,
  menu,
}: {
  engine: SearchEngineStatus;
  autoFocus: boolean;
  danger: boolean;
  onCancel?(): void;
  onSaved(r: TestSearchEngineResult): Promise<void>;
  menu?: ReactNode;
}) {
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (autoFocus) ref.current?.focus({ preventScroll: true });
  }, [autoFocus]);
  const save = async () => {
    const k = key.trim();
    if (!k || busy) return;
    setBusy(true);
    setError(null);
    try {
      await setSearchKey(e.id, k);
      setKey('');
      const r = await testSearchEngine(e.id).catch((err: unknown) => ({ ok: false, latency_ms: null, results: null, error: err instanceof Error ? err.message : String(err) }));
      if (r.ok) pushToast({ kind: 'info', title: `${e.label} key saved`, body: 'It works.', ttl: 3000 });
      await onSaved(r);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };
  const onKeyDown = (ev: KeyboardEvent<HTMLInputElement>) => {
    if (ev.key === 'Enter') {
      ev.preventDefault();
      void save();
    } else if (ev.key === 'Escape' && onCancel) {
      ev.preventDefault();
      ev.stopPropagation();
      onCancel();
    }
  };
  return (
    <div className="grid grid-cols-1 gap-1.5 pl-10.5">
      <div className="flex items-center gap-2">
        <label className={cx('flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border bg-sunken px-2.5 text-sm focus-within:outline-2 focus-within:outline-offset-1 focus-within:outline-focus', danger || error ? 'border-danger-border' : 'border-border')}>
          <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
          <input
            ref={ref}
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-label={`New ${e.label} API key`}
            value={key}
            onChange={(ev) => setKey(ev.target.value)}
            onKeyDown={onKeyDown}
            placeholder="Paste a key"
            className="min-w-0 flex-1 bg-transparent font-mono text-code text-fg outline-none placeholder:font-ui placeholder:text-sm placeholder:text-fg-3"
          />
        </label>
        <Button variant="primary" disabled={!key.trim() || busy} onClick={() => void save()}>
          {busy ? <Spinner size={13} decorative className="text-on-accent" /> : null}
          Save and test
        </Button>
        {onCancel ? (
          <Button variant="ghost" onClick={onCancel}>
            Cancel
          </Button>
        ) : e.key_url ? (
          <Button variant="ghost" onClick={() => void getBridge().openExternal(e.key_url!)}>
            Get a key <ArrowUpRight size={13} strokeWidth={1.75} aria-hidden />
          </Button>
        ) : null}
        {menu}
      </div>
      {error ? (
        <span role="alert" className="text-xs text-danger">
          {error}
        </span>
      ) : null}
    </div>
  );
}

function SearxngAddress({ value, menu }: { value: string; menu: ReactNode }) {
  const [text, setText] = useState(value);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setText(value), [value]);
  const dirty = text.trim() !== value;
  const save = async () => {
    setError(null);
    try {
      await updateConfig({ search: { searxng_url: text.trim() } });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };
  return (
    <div className="grid grid-cols-1 gap-1.5 pl-10.5">
      <div className="flex items-center gap-2">
        <Input
          boxClassName={cx('min-w-0 flex-1', error ? 'border-danger-border' : undefined)}
          aria-label="SearXNG server address"
          placeholder="http://localhost:8080"
          spellCheck={false}
          value={text}
          onChange={(ev) => setText(ev.target.value)}
          onKeyDown={(ev) => {
            if (ev.key === 'Enter' && dirty) {
              ev.preventDefault();
              void save();
            }
          }}
          className="font-mono text-code"
        />
        <Button variant="secondary" disabled={!dirty} onClick={() => void save()}>
          Save
        </Button>
        {menu}
      </div>
      {error ? (
        <span role="alert" className="text-xs text-danger">
          {error}
        </span>
      ) : null}
    </div>
  );
}
