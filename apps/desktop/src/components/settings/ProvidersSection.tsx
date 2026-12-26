import { ArrowUpRight, ChevronDown, Globe, KeyRound, MoreHorizontal, Plus } from 'lucide-react';
import { Fragment, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { fetchProviderPresets, refreshProviders, removeProvider, setApiKey, testProvider, useConfig, useConnection, useFeature, useNow, useProviders } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { formatClock, providerTile } from '@/lib/format';
import type { ProviderConfigView, ProviderPreset, ProviderStatus, TestProviderResult } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Button, ConfirmDialog, IconButton, Menu, ProviderTile, Spinner, Tag, cx, type MenuItem } from '../common';
import { ADD_PROVIDER_KEY, SETTINGS_REQUEST_KEY, type SettingsRequest } from '../app/route';
import { pushToast } from '../app/toastStore';
import { formatLatency, keyRejected, needsAttention, providerHealth, providerHost } from '../models/catalog';
import { AddProviderDialog, EditProviderDialog } from './AddProviderDialog';
import { SettingsCard, saveSetting } from './SettingsCard';

const KEY_URL: Record<string, string> = {
  deepseek: 'https://platform.deepseek.com/api_keys',
  glm: 'https://z.ai/manage-apikey/apikey-list',
  zai: 'https://z.ai/manage-apikey/apikey-list',
  openrouter: 'https://openrouter.ai/settings/keys',
};

const KEY_PLACEHOLDER: Record<string, string> = { deepseek: 'sk-…', openrouter: 'sk-or-v1-…', glm: 'your z.ai key' };

/** "sk-••••••••••3f9a" from the daemon's hint ("…3f9a"); keys are never sent to clients. */
export function maskedKey(hint: string | null, provider: string): string {
  const last = (hint ?? '').replace(/^…/, '').slice(-4);
  const prefix = provider === 'openrouter' ? 'sk-or-' : provider === 'deepseek' ? 'sk-' : '';
  return `${prefix}${'•'.repeat(prefix ? 16 : 18)}${last}`;
}

interface ProviderEntry {
  id: string;
  config: ProviderConfigView | null;
  status: ProviderStatus | null;
}

/** Providers from the daemon config, with live status when known (config order, then status-only ones). */
export function providerEntries(config: Record<string, ProviderConfigView> | null | undefined, statuses: readonly ProviderStatus[] | null): ProviderEntry[] {
  const out: ProviderEntry[] = [];
  const seen = new Set<string>();
  for (const [id, c] of Object.entries(config ?? {})) {
    seen.add(id);
    out.push({ id, config: c, status: statuses?.find((s) => s.id === id) ?? null });
  }
  for (const s of statuses ?? []) if (!seen.has(s.id)) out.push({ id: s.id, config: null, status: s });
  return out;
}

/** A local server (Ollama, LM Studio…) or a keyless custom entry: no key to ask for. */
function isKeyless({ config: c, status: s }: ProviderEntry, preset: ProviderPreset | undefined): boolean {
  if (c?.has_api_key ?? s?.has_api_key ?? false) return false;
  return preset ? !preset.requires_key : c?.profile === 'openai_compat' && !c.api_key_env;
}

/**
 * Pure: some provider can answer: it has a key, needs none, or answered already. A server the person
 * added by its address counts, since only they know whether it needs a key.
 */
export function anyProviderSetUp(entries: readonly ProviderEntry[], presets: readonly ProviderPreset[] = []): boolean {
  return entries.some((e) => {
    if ((e.config?.has_api_key ?? e.status?.has_api_key ?? false) || e.status?.connected === true) return true;
    const preset = presets.find((p) => p.id === e.config?.preset);
    return preset ? !preset.requires_key : e.config?.profile === 'openai_compat';
  });
}

type ProviderGroupId = 'attention' | 'ready' | 'unset';

const GROUPS: Array<{ id: ProviderGroupId; title: string }> = [
  { id: 'attention', title: 'Needs attention' },
  { id: 'ready', title: 'Ready' },
  { id: 'unset', title: 'Not set up' },
];

function groupOf(e: ProviderEntry, preset: ProviderPreset | undefined, now: number): ProviderGroupId {
  if (!(e.config?.has_api_key ?? e.status?.has_api_key ?? false) && !isKeyless(e, preset)) return 'unset';
  return needsAttention(e.status, now) ? 'attention' : 'ready';
}

/** The last `openSettings('providers')` request whose key field was focused (module scope: survives
 * the card unmounting while the settings search filters it out). */
let consumedFocusAt = 0;

/**
 * Settings › Providers (DESIGN.md §6.19): one line per provider (tile, name + tags, status), grouped
 * into Needs attention, Ready and Not set up. A line opens on click: host, the key masked with its
 * real last four characters, Replace and ⋯ (test, remove, get a key). One with a rejected key starts
 * open, with an explanation and a "Paste a new
 * key" field + "Save and test" + "Get a key ↗". Keys go to the daemon via `set_api_key` and are
 * never read back.
 *
 * Focus: a key field takes focus only when asked for: a deliberate Providers visit
 * (`openSettings('providers')`: status-bar provider item, picker "Fix key", palette) focuses the
 * rejected row's field, else the first keyless one, once per request; Replace focuses its row's
 * field. Opening Settings any other way (Ctrl+,, the daemon item) never moves focus into a (possibly
 * off-screen) password field.
 */
export function ProvidersSection() {
  const config = useConfig();
  const statuses = useProviders();
  const canSetKey = useFeature('set_api_key') !== false;
  const now = useNow(30_000);
  const entries = providerEntries(config?.providers, statuses);
  const defaultProvider = config?.default_model.split('/')[0] ?? null;
  /**
   * undefined while unknown (asking, or not connected: asked again once connected), null on a
   * daemon without presets (add_provider): only an answer from the daemon says that.
   */
  const [presets, setPresets] = useState<readonly ProviderPreset[] | null | undefined>(undefined);
  const [adding, setAdding] = useState(false);
  const connected = useConnection().status === 'connected';
  useEffect(() => {
    if (!connected) return;
    let live = true;
    fetchProviderPresets()
      .then((p) => live && setPresets(p))
      // Disconnected or failed: still unknown (not "unsupported"); the next connection asks again.
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [connected]);
  const [addRequested, setAddRequested] = useUiValue(ADD_PROVIDER_KEY, false);
  useEffect(() => {
    if (!addRequested || presets === undefined) return;
    setAddRequested(false);
    setAdding(presets !== null);
  }, [addRequested, presets, setAddRequested]);
  const presetById = useMemo(() => new Map((presets ?? []).map((p) => [p.id, p])), [presets]);
  const takenIds = useMemo(() => new Set(entries.map((e) => e.id)), [entries]);
  const [req] = useUiValue<SettingsRequest | null>(SETTINGS_REQUEST_KEY, null);
  /** Lines the user (or a request) opened or closed; the others follow `startsOpen`. */
  const [opened, setOpened] = useState<Readonly<Record<string, boolean>>>({});
  const setOpen = (id: string, open: boolean) => setOpened((o) => ({ ...o, [id]: open }));
  const presetOf = (e: ProviderEntry) => (e.config?.preset ? presetById.get(e.config.preset) : undefined);
  const groups = GROUPS.map((g) => ({ ...g, entries: entries.filter((e) => groupOf(e, presetOf(e), now) === g.id) })).filter((g) => g.entries.length);
  const requestedRow = req?.section === 'providers' && req.row?.startsWith('provider-') ? req.row.slice('provider-'.length) : null;
  useEffect(() => {
    if (requestedRow) setOpen(requestedRow, true);
  }, [requestedRow, req?.at]);
  useEffect(() => {
    // A request for one row (a search result) shows that row instead.
    if (req?.section !== 'providers' || req.row || req.at <= consumedFocusAt || !entries.length) return;
    consumedFocusAt = req.at;
    const wanted = entries.find((e) => keyRejected(e.status)) ?? entries.find((e) => groupOf(e, presetOf(e), now) === 'unset');
    if (!wanted) return;
    setOpen(wanted.id, true);
    requestAnimationFrame(() => {
      const field = document.getElementById(`settings-row-provider-${wanted.id}`)?.querySelector<HTMLInputElement>('[data-key-editor] input');
      field?.scrollIntoView({ block: 'nearest' });
      field?.focus({ preventScroll: true });
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [req, entries.length]);
  return (
    <SettingsCard id="providers">
      {/* One flat list, so a line keeps its state when a saved key moves it to another group. */}
      {groups.flatMap((g) => [
        groups.length > 1 ? (
          <h3 key={`group:${g.id}`} className="m-0 border-t border-border-subtle px-5 pt-4 pb-2 text-xs font-medium text-fg-3">
            {g.title}
          </h3>
        ) : (
          <Fragment key={`group:${g.id}`} />
        ),
        ...g.entries.map((e) => (
          <ProviderRow
            key={e.id}
            entry={e}
            open={opened[e.id] ?? keyRejected(e.status)}
            onOpenChange={(o) => setOpen(e.id, o)}
            isDefault={e.id === defaultProvider}
            canSetKey={canSetKey}
            now={now}
            preset={presetOf(e)}
            canRemove={!!presets}
          />
        )),
      ])}
      {!entries.length ? <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">Waiting for the daemon's provider list…</p> : null}
      {presets ? (
        <div id="settings-row-add-provider" className="flex min-w-0 items-center gap-2.5 border-t border-border-subtle px-4 py-3">
          <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
            <Globe size={16} strokeWidth={1.75} aria-hidden />
          </span>
          <span className="min-w-0">
            <span className="block font-semibold text-fg">Add a provider</span>
            <span className="block text-xs text-fg-3">OpenAI, Gemini, Groq, Mistral, Ollama, LM Studio, or any OpenAI-compatible server</span>
          </span>
          <Button variant="secondary" className="ml-auto" icon={<Plus size={14} />} onClick={() => setAdding(true)}>
            Add provider
          </Button>
        </div>
      ) : presets === null ? (
        <div id="settings-row-add-provider" className="grid grid-cols-1 gap-2.5 border-t border-border-subtle px-4 py-3">
        <div className="flex min-w-0 items-center gap-2.5">
          <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
            <Globe size={16} strokeWidth={1.75} aria-hidden />
          </span>
          <span className="min-w-0">
            <span className="block font-semibold text-fg">OpenAI-compatible</span>
            <span className="block font-mono text-code-sm leading-[1.3] text-fg-3">any /v1/chat/completions endpoint</span>
          </span>
          <span className="ml-auto inline-flex items-center gap-1.5 text-xs whitespace-nowrap text-fg-3">
            <span aria-hidden className="size-1.75 rounded-full border-[1.5px] border-st-idle" />
            Not configured
          </span>
        </div>
        <p className="m-0 pl-10.5 text-xs text-fg-3">
          Add a <code className="text-code-sm text-fg-2">[providers.&lt;name&gt;]</code> block with <code className="text-code-sm text-fg-2">profile = "openai_compat"</code> and its <code className="text-code-sm text-fg-2">base_url</code> to config.toml (Settings › Daemon &amp; about › Open config file); the daemon picks it up on restart.
        </p>
      </div>
      ) : null}
      {presets ? <AddProviderDialog open={adding} onOpenChange={setAdding} presets={presets} takenIds={takenIds} /> : null}
    </SettingsCard>
  );
}

function ProviderRow({
  entry,
  open,
  onOpenChange,
  isDefault,
  canSetKey,
  now,
  preset,
  canRemove,
}: {
  entry: ProviderEntry;
  open: boolean;
  onOpenChange(open: boolean): void;
  isDefault: boolean;
  canSetKey: boolean;
  now: number;
  /** The preset the entry was added from (label, key page, keyless local servers). */
  preset?: ProviderPreset;
  /** The daemon can remove providers (it has presets). */
  canRemove: boolean;
}) {
  const { id, config: c, status: s } = entry;
  const base = providerTile(id);
  const tile = preset && base.label === id ? { ...base, label: preset.name } : base;
  const hasKey = c?.has_api_key ?? s?.has_api_key ?? false;
  const rejected = keyRejected(s);
  const keyless = isKeyless(entry, preset);
  const keyUrl = KEY_URL[id] ?? preset?.key_url ?? undefined;
  const [editing, setEditing] = useState(!hasKey && !keyless);
  const [confirmRemoveProvider, setConfirmRemoveProvider] = useState(false);
  /** Replace was clicked: that row's field takes focus (nothing else focuses a key field on mount). */
  const [focusKey, setFocusKey] = useState(false);
  const [result, setResult] = useState<TestProviderResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [editingProvider, setEditingProvider] = useState(false);
  const canTest = useFeature('test_provider') !== false;
  /** A daemon with presets can change providers, unless it answered `update_provider` as unknown. */
  const editSupported = useFeature('update_provider') !== false;
  const canEdit = canRemove && !!c && editSupported;
  const health = providerHealth(s, now);
  const host = providerHost(c?.base_url) ?? null;
  const codingPlan = !!c?.base_url && /\/coding\//.test(c.base_url);
  const hostText = c?.base_url ? c.base_url.replace(/^https?:\/\//, '').replace(/\/$/, '') : host;
  const models = s?.models ?? c?.models.length ?? 0;

  useEffect(() => {
    if (!hasKey && !keyless) setEditing(true);
  }, [hasKey, keyless]);
  // The provider's status can arrive before its config entry (add_provider announces both): once
  // the entry shows a keyless server, stop asking for a key unless the user asked to add one.
  useEffect(() => {
    if (keyless && !focusKey) setEditing(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [keyless]);

  const test = async () => {
    setTesting(true);
    try {
      const r = await testProvider(id);
      setResult(r);
      void refreshProviders().catch(() => {});
    } catch (e) {
      setResult({ ok: false, latency_ms: null, models: null, error: e instanceof Error ? e.message : String(e) });
    } finally {
      setTesting(false);
    }
  };

  const statusText =
    result && !testing
      ? result.ok
        ? `Connected · ${result.models ?? models} models${result.latency_ms != null ? ` · ${formatLatency(result.latency_ms)}` : ''}`
        : `Test failed${result.error ? ` · ${result.error}` : ''}`
      : health.tone === 'ok'
        ? `Connected · ${models} ${models === 1 ? 'model' : 'models'}${s?.latency_ms != null ? ` · ${formatLatency(s.latency_ms)}` : ''}`
        : hasKey || keyless
          ? health.text
          : 'No key yet';
  const tone = result && !testing ? (result.ok ? 'ok' : 'danger') : hasKey || keyless ? health.tone : 'muted';

  // ⋯ (edit, test, get a key, remove): beside the masked key and beside the key field alike, so a
  // row waiting for a key (none saved, a rejected one, after "Remove key…") can still be removed.
  const menuItems: Array<MenuItem | 'separator'> = [
    ...(canEdit ? [{ label: 'Edit provider…', onSelect: () => setEditingProvider(true) }] : []),
    ...(canTest ? [{ label: 'Test connection', onSelect: () => void test() }] : []),
    ...(keyUrl ? [{ label: 'Get a key', icon: <ArrowUpRight size={14} />, onSelect: () => void getBridge().openExternal(keyUrl) }] : []),
  ];
  const removeItems: MenuItem[] = [
    ...(hasKey ? [{ label: 'Remove key…', destructive: true, onSelect: () => setConfirmRemove(true) }] : []),
    ...(canRemove && !isDefault ? [{ label: 'Remove provider…', destructive: true, onSelect: () => setConfirmRemoveProvider(true) }] : []),
  ];
  if (menuItems.length && removeItems.length) menuItems.push('separator');
  menuItems.push(...removeItems);
  const optionsMenu = menuItems.length ? (
    <Menu
      align="end"
      label={`${tile.label} options`}
      trigger={
        <IconButton label={`${tile.label} options`}>
          <MoreHorizontal size={16} strokeWidth={1.75} />
        </IconButton>
      }
      items={menuItems}
    />
  ) : null;

  return (
    <div id={`settings-row-provider-${id}`} className="border-t border-border-subtle">
      <button type="button" aria-expanded={open} aria-controls={`provider-${id}-details`} onClick={() => onOpenChange(!open)} className="flex min-h-13 w-full min-w-0 items-center gap-3 px-5 py-2.5 text-left hover:bg-hover">
        <ProviderTile provider={id} size={24} />
        <span className="flex min-w-0 items-center gap-2 font-semibold text-fg">
          <span className="truncate">{tile.label}</span>
          {isDefault ? <Tag tone="accent">Default</Tag> : null}
          {codingPlan ? <Tag>Coding plan</Tag> : null}
        </span>
        <span className={cx('tnum ml-auto inline-flex min-w-0 items-center gap-1.5 text-xs whitespace-nowrap', tone === 'ok' ? 'text-fg-3' : tone === 'warn' ? 'text-warn' : tone === 'danger' ? 'text-danger' : 'text-fg-3')}>
          {testing ? (
            <Spinner size={11} decorative />
          ) : (
            <span aria-hidden className={cx('size-1.5 shrink-0 rounded-full', tone === 'ok' ? 'bg-ok' : tone === 'warn' ? 'bg-st-attn' : tone === 'danger' ? 'bg-st-error' : 'border-[1.5px] border-st-idle')} />
          )}
          <span className="truncate">{testing ? 'Testing…' : statusText}</span>
        </span>
        <ChevronDown size={14} strokeWidth={2} className={cx('shrink-0 text-fg-3 transition-transform duration-(--dur-fast)', open && 'rotate-180')} aria-hidden />
      </button>
      {open ? (
        <div id={`provider-${id}-details`} className="grid grid-cols-1 gap-3 px-5 pt-1 pb-5 pl-14">
          {hostText ? <span className="block truncate font-mono text-code-sm leading-[1.3] text-fg-3">{hostText}</span> : null}
          {rejected && s?.last_error ? (
            <div className="rounded-md border border-danger-border bg-danger-soft px-3 py-2.5 text-xs leading-[1.5] text-fg-2">
              <b className="font-semibold text-danger">
                {tile.label} answered {s.last_error.code} “{s.last_error.message}” at {formatClock(s.last_error.at)}.
              </b>{' '}
              {c?.api_key_hint ? (
                <>
                  The saved key ending in <code className="text-code-sm text-fg">{c.api_key_hint.replace(/^…/, '')}</code> was revoked or belongs to a deleted account.{' '}
                </>
              ) : null}
              Sessions on {tile.label} models are paused and will resume when a working key is saved; other providers are not affected.
            </div>
          ) : null}
          {canSetKey ? (
            editing || rejected ? (
              <KeyEditor
                provider={id}
                autoFocus={focusKey}
                danger={rejected}
                onCancel={
                  hasKey && !rejected
                    ? () => {
                        setFocusKey(false);
                        setEditing(false);
                      }
                    : undefined
                }
                // Stay open to show the result: a rejected key's line was open only because of the error.
                onSaving={() => onOpenChange(true)}
                onSaved={(r) => {
                  setFocusKey(false);
                  setEditing(false);
                  setResult(r);
                }}
                menu={optionsMenu}
              />
            ) : (
              <div className="flex items-center gap-2">
                <span className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border border-border bg-sunken px-2.5 font-mono text-code leading-none text-fg-2" title="Keys are never sent back to the app; only the last four characters are known.">
                  <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
                  {hasKey ? (
                    <span className="truncate" aria-label={`Key ending in ${(c?.api_key_hint ?? '').replace(/^…/, '')}`}>
                      {maskedKey(c?.api_key_hint ?? null, id)}
                    </span>
                  ) : (
                    <span className="truncate font-sans text-xs text-fg-3">No key needed</span>
                  )}
                </span>
                <Button
                  variant="secondary"
                  onClick={() => {
                    setFocusKey(true);
                    setEditing(true);
                  }}
                >
                  {hasKey ? 'Replace' : 'Add key'}
                </Button>
                {optionsMenu}
              </div>
            )
          ) : (
            <p className="m-0 text-xs text-fg-3">
              This daemon can't store keys from the app yet. Set <code className="text-code-sm text-fg-2">{c?.api_key_env ?? `${id.toUpperCase()}_API_KEY`}</code> in its .env and restart it.
            </p>
          )}
        </div>
      ) : null}
      <ConfirmDialog
        open={confirmRemove}
        onOpenChange={setConfirmRemove}
        title={`Remove the ${tile.label} key?`}
        body={`Sessions on ${tile.label} models pause until a new key is saved. The key is deleted from the daemon's .env.`}
        confirmLabel="Remove key"
        destructive
        onConfirm={() =>
          void saveSetting('the key', () => setApiKey(id, null)).then((r) => {
            if (r) void refreshProviders().catch(() => {});
          })
        }
      />
      <ConfirmDialog
        open={confirmRemoveProvider}
        onOpenChange={setConfirmRemoveProvider}
        title={`Remove ${tile.label}?`}
        body={`${tile.label} leaves config.toml, and a key codado stored for it is deleted from the daemon's .env. Sessions on its models need another model.`}
        confirmLabel="Remove provider"
        destructive
        onConfirm={() => void saveSetting('the provider', () => removeProvider(id))}
      />
      {canEdit && c ? (
        <EditProviderDialog
          open={editingProvider}
          onOpenChange={(open) => {
            setEditingProvider(open);
            // What the row last showed was about the connection before the edit.
            if (!open) setResult(null);
          }}
          id={id}
          label={tile.label}
          config={c}
          preset={preset}
        />
      ) : null}
    </div>
  );
}

function KeyEditor({
  provider,
  autoFocus,
  danger,
  onCancel,
  onSaving,
  onSaved,
  menu,
}: {
  provider: string;
  autoFocus: boolean;
  danger: boolean;
  onCancel?(): void;
  onSaving(): void;
  onSaved(r: TestProviderResult): void;
  /** The row's ⋯ options menu (test, get a key, remove), at the end of the field's row. */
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
    onSaving();
    try {
      await setApiKey(provider, k);
      setKey('');
      const r = await testProvider(provider).catch((e: unknown) => ({ ok: false, latency_ms: null, models: null, error: e instanceof Error ? e.message : String(e) }));
      void refreshProviders().catch(() => {});
      if (r.ok) pushToast({ kind: 'info', title: `${providerTile(provider).label} key saved`, body: `Connected${r.latency_ms != null ? ` · ${formatLatency(r.latency_ms)}` : ''}`, ttl: 3000 });
      onSaved(r);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      void save();
    } else if (e.key === 'Escape' && onCancel) {
      e.preventDefault();
      e.stopPropagation();
      onCancel();
    }
  };
  return (
    <div data-key-editor data-danger={danger ? 'true' : undefined} className="grid grid-cols-1 gap-1.5">
      <div className="flex items-center gap-2">
        <label
          className={cx(
            'flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border bg-sunken px-2.5 text-sm focus-within:outline-2 focus-within:outline-offset-1 focus-within:outline-focus',
            danger || error ? 'border-danger-border' : 'border-border',
          )}
        >
          <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
          <input
            ref={ref}
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-label={`New ${providerTile(provider).label} API key`}
            value={key}
            onChange={(e) => setKey(e.target.value)}
            onKeyDown={onKeyDown}
            placeholder={`Paste a new key (${KEY_PLACEHOLDER[provider] ?? 'API key'})`}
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
        ) : KEY_URL[provider] ? (
          <Button variant="ghost" onClick={() => void getBridge().openExternal(KEY_URL[provider]!)}>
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
