import { ArrowLeft, ArrowUpRight, Globe, HardDrive, KeyRound, Link2, Plus, X } from 'lucide-react';
import { useEffect, useMemo, useState, type FormEvent } from 'react';
import { addProvider, updateProvider } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import type { AddProviderResult, ProviderConfigView, ProviderEdit, ProviderPreset, UpdateProviderResult } from '@/lib/protocol/types';
import { Button, IconButton, Input, Modal, Spinner, Switch, cx } from '../common';
import { pushToast } from '../app/toastStore';

/** Provider names the daemon accepts: 1–32 of a-z, 0-9 and -, starting with a letter or digit. */
export const PROVIDER_ID_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;

/** The first free name for a preset: `groq`, else `groq-2`, `groq-3`, … */
export function freeProviderId(base: string, taken: ReadonlySet<string>): string {
  const clean = base.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+/, '').slice(0, 28) || 'provider';
  if (!taken.has(clean)) return clean;
  for (let n = 2; ; n++) if (!taken.has(`${clean}-${n}`)) return `${clean}-${n}`;
}

/** Why a typed address will be refused (mirrors the daemon's rule), or null. */
export function baseUrlProblem(raw: string): string | null {
  const v = raw.trim();
  if (!v) return 'Enter the server address, e.g. http://localhost:8000/v1';
  let u: URL;
  try {
    u = new URL(v);
  } catch {
    return 'Not a valid address';
  }
  if (u.username || u.password) return 'Leave the user name and password out; the key goes in the key field';
  if (u.search || u.hash) return 'Leave out the query string and fragment';
  if (u.protocol === 'https:') return null;
  if (u.protocol !== 'http:') return 'Use https:// (or http:// for a local server)';
  return isLocalHost(u.hostname) ? null : 'Plain http only works for this computer or the local network; use https';
}

function isLocalHost(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/^\[|\]$/g, '');
  if (h === 'localhost' || /\.(localhost|local|lan|home\.arpa|internal)$/.test(h)) return true;
  const v4 = /^(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(h);
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])];
    return a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || (a === 100 && b >= 64 && b < 128);
  }
  return h === '::1' || /^f[cd][0-9a-f]{2}:/.test(h);
}

type Choice = ProviderPreset | 'custom';

/**
 * "Add provider": pick a service (or any OpenAI-compatible server), then a name, the address and
 * the key. The daemon tests the connection before it saves anything; a failed test shows its
 * error with "Add anyway". The key goes to the daemon's .env and is never shown again.
 */
export function AddProviderDialog({
  open,
  onOpenChange,
  presets,
  takenIds,
}: {
  open: boolean;
  onOpenChange(open: boolean): void;
  presets: readonly ProviderPreset[];
  takenIds: ReadonlySet<string>;
}) {
  const [choice, setChoice] = useState<Choice | null>(null);
  const [id, setId] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<AddProviderResult | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) {
      setChoice(null);
      setFailed(null);
      setError(null);
      setKey('');
    }
  }, [open]);

  const pick = (c: Choice) => {
    setChoice(c);
    setFailed(null);
    setError(null);
    setKey('');
    setId(freeProviderId(c === 'custom' ? 'custom' : c.id, takenIds));
    setBaseUrl(c === 'custom' ? '' : c.base_url);
  };

  const preset = choice && choice !== 'custom' ? choice : null;
  const cloud = presets.filter((p) => !p.local);
  const local = presets.filter((p) => p.local);
  const idProblem = !PROVIDER_ID_RE.test(id) ? 'Use 1–32 of a–z, 0–9 and -' : takenIds.has(id) ? 'A provider with this name exists' : null;
  const urlChanged = preset ? baseUrl.trim().replace(/\/+$/, '') !== preset.base_url : true;
  const urlProblem = urlChanged ? baseUrlProblem(baseUrl) : null;
  const keyNeeded = preset?.requires_key ?? false;
  const canSubmit = !busy && !idProblem && !urlProblem;

  const submit = async (force: boolean) => {
    if (!choice || !canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      const r = await addProvider({
        id,
        preset: preset?.id ?? null,
        baseUrl: urlChanged ? baseUrl.trim() : null,
        apiKey: key.trim() || null,
        force,
      });
      if (!r.added) {
        setFailed(r);
        return;
      }
      const label = preset?.name ?? id;
      pushToast(
        r.test.ok
          ? { kind: 'info', title: `Added ${label}`, body: r.test.models != null ? `${r.test.models} models available in the model picker.` : undefined, ttl: 5000 }
          : { kind: 'error', title: `Added ${label}`, body: `The connection test failed: ${r.test.error ?? 'no answer'}`, ttl: 8000 },
      );
      onOpenChange(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submit(false);
  };

  const keyHint = useMemo(() => {
    if (!preset) return 'Only if your server asks for one';
    if (preset.local) return 'Only if your server asks for one';
    return preset.api_key_env ? `Paste your key, or leave empty to use ${preset.api_key_env}` : 'Paste your key';
  }, [preset]);

  return (
    <Modal open={open} onOpenChange={onOpenChange} title={choice ? `Add ${preset?.name ?? 'an OpenAI-compatible server'}` : 'Add a provider'} className="top-1/2 left-1/2 w-[min(560px,calc(100vw-32px))] -translate-x-1/2 -translate-y-1/2">
      {!choice ? (
        <div className="grid max-h-[min(70vh,560px)] gap-4 overflow-y-auto px-4 pt-2 pb-4">
          <p className="m-0 text-sm text-fg-3">Pick a service. Anything that speaks the OpenAI chat API works.</p>
          <PresetGroup title="Cloud" icon={<Globe size={14} strokeWidth={1.75} />} presets={cloud} onPick={pick} />
          <PresetGroup title="On this computer or network" icon={<HardDrive size={14} strokeWidth={1.75} />} presets={local} onPick={pick} />
          <button
            type="button"
            onClick={() => pick('custom')}
            className="flex items-center gap-2.5 rounded-lg border border-dashed border-border px-3 py-2.5 text-left hover:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
          >
            <Link2 size={16} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
            <span className="min-w-0">
              <span className="block text-sm font-semibold text-fg">Other OpenAI-compatible server</span>
              <span className="block text-xs text-fg-3">Any address that serves /chat/completions</span>
            </span>
          </button>
        </div>
      ) : (
        <form onSubmit={onSubmit} className="grid gap-3 px-4 pt-2 pb-4">
          {preset?.note ? <p className="m-0 text-sm text-fg-3">{preset.note}</p> : null}
          <Field label="Name" hint={idProblem ?? 'How it appears in the model picker (name/model)'} danger={!!idProblem}>
            <Input value={id} onChange={(e) => setId(e.target.value.toLowerCase())} aria-label="Provider name" spellCheck={false} autoComplete="off" disabled={busy} />
          </Field>
          <Field label="Address" hint={urlProblem ?? (preset?.local ? 'Change it if the server runs elsewhere' : 'The OpenAI-compatible base URL')} danger={!!urlProblem}>
            <Input value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} aria-label="Base URL" spellCheck={false} autoComplete="off" disabled={busy} className="font-mono text-code" />
          </Field>
          <Field
            label={keyNeeded ? 'API key' : 'API key (optional)'}
            hint={keyHint}
            trailing={
              preset?.key_url ? (
                <button type="button" className="inline-flex items-center gap-1 text-xs text-accent-text hover:underline" onClick={() => void getBridge().openExternal(preset.key_url!)}>
                  Get a key <ArrowUpRight size={12} aria-hidden />
                </button>
              ) : null
            }
          >
            <Input
              type="password"
              value={key}
              onChange={(e) => setKey(e.target.value)}
              aria-label="API key"
              icon={<KeyRound size={14} strokeWidth={1.75} />}
              spellCheck={false}
              autoComplete="off"
              disabled={busy}
              className="font-mono text-code"
              autoFocus={keyNeeded}
            />
          </Field>
          {failed ? (
            <div role="alert" className="rounded-md border border-danger-border bg-danger-soft px-3 py-2.5 text-xs leading-[1.5] text-fg-2">
              <b className="font-semibold text-danger">The connection test failed: </b>
              {failed.test.error ?? 'no answer'}. Nothing was saved.
            </div>
          ) : null}
          {error ? (
            <div role="alert" className="rounded-md border border-danger-border bg-danger-soft px-3 py-2.5 text-xs leading-[1.5] text-fg-2">
              {error}
            </div>
          ) : null}
          <div className="mt-1 flex items-center gap-2">
            <Button variant="ghost" icon={<ArrowLeft size={14} />} onClick={() => setChoice(null)} disabled={busy}>
              Back
            </Button>
            <span className="ml-auto inline-flex items-center gap-2">
              {busy ? (
                <span className="inline-flex items-center gap-1.5 text-xs text-fg-3">
                  <Spinner size={11} decorative /> Testing the connection…
                </span>
              ) : null}
              {failed && !busy ? (
                <Button variant="secondary" onClick={() => void submit(true)} disabled={!canSubmit}>
                  Add anyway
                </Button>
              ) : null}
              <Button variant="primary" type="submit" disabled={!canSubmit}>
                {failed ? 'Try again' : 'Add provider'}
              </Button>
            </span>
          </div>
        </form>
      )}
    </Modal>
  );
}

/** Scheme, host and port of an address; null when it is not one. A key never travels between two. */
export function originOf(raw: string): string | null {
  try {
    const u = new URL(raw.trim());
    return u.protocol === 'http:' || u.protocol === 'https:' ? u.origin : null;
  } catch {
    return null;
  }
}

/** `model_filter` entries from the comma- or line-separated text field. */
export function parseModelFilter(text: string): string[] {
  return text
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/** One extra header in the edit form. The values of saved ones never reach the app: empty = unchanged. */
export interface HeaderRow {
  key: number;
  name: string;
  value: string;
  /** Saved before (its value is unknown here). */
  saved: boolean;
  /** A saved header the user removed. */
  removed: boolean;
}

const HEADER_NAME_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]{1,64}$/;
/** Set by codado itself (mirrors the daemon's list). */
const RESERVED_HEADERS = new Set(['host', 'content-length', 'content-type', 'transfer-encoding', 'connection', 'keep-alive', 'upgrade', 'te', 'trailer', 'accept-encoding', 'proxy-authorization', 'proxy-connection']);

/** Why the headers will be refused, or null. */
export function headerProblem(rows: readonly HeaderRow[]): string | null {
  const seen = new Set<string>();
  for (const r of rows) {
    if (r.removed || (!r.saved && !r.name.trim() && !r.value)) continue;
    const name = r.name.trim();
    if (!HEADER_NAME_RE.test(name)) return `“${name || '…'}” is not a header name`;
    if (RESERVED_HEADERS.has(name.toLowerCase())) return `codado sets ${name} itself`;
    if (seen.has(name.toLowerCase())) return `${name} is listed twice`;
    seen.add(name.toLowerCase());
    if (!r.saved && !r.value) return `Enter a value for ${name}`;
    if (r.value && !/^[\t\x20-\x7e]+$/.test(r.value)) return `The value of ${name} must be printable ASCII on one line`;
  }
  return null;
}

/** A limit as typed: empty is 0 (none), undefined when it is not a whole number the daemon takes. */
const limitOf = (text: string | undefined): number | undefined => {
  const t = text?.trim();
  if (t === undefined) return undefined;
  return t === '' ? 0 : /^\d{1,5}$/.test(t) ? Number(t) : undefined;
};
const limitText = (n: number | null | undefined): string => (n ? String(n) : '');

/** The `update_provider` changes the edit form holds: only what differs from `current`. */
export function providerEditOf(current: ProviderConfigView, form: { baseUrl: string; headers: readonly HeaderRow[]; filter: string; curate: boolean; discover: boolean; atOnce?: string; perMinute?: string }): ProviderEdit {
  const edit: ProviderEdit = {};
  const url = form.baseUrl.trim().replace(/\/+$/, '');
  if (url && url !== current.base_url.replace(/\/+$/, '')) edit.base_url = url;
  const headers: Record<string, string | null> = {};
  for (const h of form.headers) {
    const name = h.name.trim();
    if (!name) continue;
    if (h.saved && h.removed) headers[name] = null;
    else if (h.value) headers[name] = h.value;
  }
  if (Object.keys(headers).length) edit.headers = headers;
  const filter = parseModelFilter(form.filter);
  if (filter.join('\n') !== current.model_filter.join('\n')) edit.model_filter = filter;
  if (form.curate !== current.curate_models) edit.curate_models = form.curate;
  if (form.discover !== current.discover_models) edit.discover_models = form.discover;
  // 0 tells the daemon to drop the limit.
  const atOnce = limitOf(form.atOnce);
  const perMinute = limitOf(form.perMinute);
  if (atOnce != null && atOnce !== (current.max_concurrent ?? 0)) edit.max_concurrent = atOnce;
  if (perMinute != null && perMinute !== (current.requests_per_minute ?? 0)) edit.requests_per_minute = perMinute;
  return edit;
}

let nextHeaderKey = 1;
const savedHeaderRows = (c: ProviderConfigView): HeaderRow[] => Object.keys(c.headers).map((name) => ({ key: nextHeaderKey++, name, value: '', saved: true, removed: false }));

/**
 * "Edit provider…": the address, extra headers and model-list settings of a configured provider.
 * The daemon tests a changed connection before it saves anything; a failed test shows its error
 * with "Save anyway". Another server (scheme, host or port) gets neither the saved key nor the
 * saved header values, so the form asks for them again.
 */
export function EditProviderDialog({
  open,
  onOpenChange,
  id,
  label,
  config,
  preset,
}: {
  open: boolean;
  onOpenChange(open: boolean): void;
  id: string;
  label: string;
  config: ProviderConfigView;
  preset?: ProviderPreset;
}) {
  const [baseUrl, setBaseUrl] = useState(config.base_url);
  const [key, setKey] = useState('');
  const [headers, setHeaders] = useState<HeaderRow[]>(() => savedHeaderRows(config));
  const [filter, setFilter] = useState(config.model_filter.join(', '));
  const [curate, setCurate] = useState(config.curate_models);
  const [discover, setDiscover] = useState(config.discover_models);
  const [atOnce, setAtOnce] = useState(limitText(config.max_concurrent));
  const [perMinute, setPerMinute] = useState(limitText(config.requests_per_minute));
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<UpdateProviderResult | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Each opening starts from the entry as it is now.
  useEffect(() => {
    if (!open) return;
    setBaseUrl(config.base_url);
    setKey('');
    setHeaders(savedHeaderRows(config));
    setFilter(config.model_filter.join(', '));
    setCurate(config.curate_models);
    setDiscover(config.discover_models);
    setAtOnce(limitText(config.max_concurrent));
    setPerMinute(limitText(config.requests_per_minute));
    setFailed(null);
    setError(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const urlChanged = baseUrl.trim().replace(/\/+$/, '') !== config.base_url.replace(/\/+$/, '');
  const urlProblem = urlChanged ? baseUrlProblem(baseUrl) : null;
  const moved = urlChanged && !urlProblem && originOf(baseUrl) !== originOf(config.base_url);
  const hProblem = headerProblem(headers);
  const edit = providerEditOf(config, { baseUrl, headers, filter, curate, discover, atOnce, perMinute });
  const limitProblem = limitOf(atOnce) === undefined || limitOf(perMinute) === undefined ? 'Enter a whole number, or leave it empty' : null;
  // A daemon from before the limits does not tell them, and would drop them without a word.
  const limits = config.max_concurrent !== undefined;
  const unchanged = !Object.keys(edit).length && !key.trim();
  const canSubmit = !busy && !urlProblem && !hProblem && !limitProblem && !unchanged;
  const leftBehind = moved && (config.has_api_key || headers.some((h) => h.saved && !h.removed && !h.value));

  const setRow = (k: number, patch: Partial<HeaderRow>) => setHeaders((rows) => rows.map((r) => (r.key === k ? { ...r, ...patch } : r)));
  const dropRow = (r: HeaderRow) => (r.saved ? setRow(r.key, { removed: true }) : setHeaders((rows) => rows.filter((x) => x.key !== r.key)));

  const submit = async (force: boolean) => {
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      const r = await updateProvider({ id, edit, apiKey: key.trim() || null, force });
      if (!r.updated) {
        setFailed(r);
        return;
      }
      const body = r.key_cleared
        ? 'Its saved key was not sent to the new address; add one with “Add key”.'
        : r.test?.ok && r.test.models != null
          ? `Connected · ${r.test.models} models`
          : undefined;
      pushToast(
        r.test && !r.test.ok
          ? { kind: 'error', title: `Saved ${label}`, body: `The connection test failed: ${r.test.error ?? 'no answer'}`, ttl: 8000 }
          : { kind: 'info', title: `Saved ${label}`, body, ttl: 5000 },
      );
      onOpenChange(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void submit(false);
  };

  const keyHint = moved
    ? config.has_api_key
      ? 'The saved key stays with the old address; paste the key for the new one'
      : 'Only if the server asks for one'
    : config.has_api_key
      ? `Leave empty to keep the key ending in ${(config.api_key_hint ?? '').replace(/^…/, '')}`
      : preset?.requires_key
        ? 'Paste your key'
        : 'Only if your server asks for one';

  return (
    <Modal open={open} onOpenChange={onOpenChange} title={`Edit ${label}`} className="top-1/2 left-1/2 w-[min(560px,calc(100vw-32px))] -translate-x-1/2 -translate-y-1/2">
      <form onSubmit={onSubmit} className="grid max-h-[min(80vh,680px)] gap-3 overflow-y-auto px-4 pt-2 pb-4">
        <Field label="Address" hint={urlProblem ?? 'The OpenAI-compatible base URL'} danger={!!urlProblem}>
          <Input value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} aria-label="Base URL" spellCheck={false} autoComplete="off" disabled={busy} className="font-mono text-code" />
        </Field>
        {leftBehind ? (
          <p role="note" className="m-0 rounded-md border border-warn-border bg-warn-soft px-3 py-2 text-xs leading-[1.5] text-fg-2">
            {label}'s saved key and header values are not sent to another server. Paste the key for the new address below, and enter header values again.
          </p>
        ) : null}
        <Field label="API key (optional)" hint={keyHint}>
          <Input
            type="password"
            value={key}
            onChange={(e) => setKey(e.target.value)}
            aria-label="API key"
            icon={<KeyRound size={14} strokeWidth={1.75} />}
            spellCheck={false}
            autoComplete="off"
            disabled={busy}
            className="font-mono text-code"
          />
        </Field>
        <div className="grid gap-1">
          <span className="flex items-center gap-2 text-xs font-semibold text-fg-2">
            Extra headers
            <Button
              variant="ghost"
              className="ml-auto"
              icon={<Plus size={13} />}
              disabled={busy}
              onClick={() => setHeaders((rows) => [...rows, { key: nextHeaderKey++, name: '', value: '', saved: false, removed: false }])}
            >
              Add header
            </Button>
          </span>
          {headers.filter((h) => !h.removed).map((h) => (
            <div key={h.key} className="flex items-center gap-2">
              <Input
                value={h.name}
                onChange={(e) => setRow(h.key, { name: e.target.value })}
                aria-label="Header name"
                placeholder="X-Header-Name"
                readOnly={h.saved}
                spellCheck={false}
                autoComplete="off"
                disabled={busy}
                boxClassName="w-44 shrink-0"
                className="font-mono text-code"
              />
              <Input
                type="password"
                value={h.value}
                onChange={(e) => setRow(h.key, { value: e.target.value })}
                aria-label={`Value of ${h.name.trim() || 'the new header'}`}
                placeholder={h.saved ? (moved ? 'Enter it again, or it is dropped' : 'Unchanged') : 'Value'}
                spellCheck={false}
                autoComplete="off"
                disabled={busy}
                boxClassName="min-w-0 flex-1"
                className="font-mono text-code"
              />
              <IconButton label={`Remove ${h.name.trim() || 'this header'}`} size={28} disabled={busy} onClick={() => dropRow(h)}>
                <X size={14} />
              </IconButton>
            </div>
          ))}
          <span className={cx('text-xs', hProblem ? 'text-danger' : 'text-fg-3')}>{hProblem ?? 'Sent with every request; saved values are never shown again'}</span>
        </div>
        <Field label="Model filter" hint="Only models whose id contains one of these (comma-separated); empty lists them all">
          <Input value={filter} onChange={(e) => setFilter(e.target.value)} aria-label="Model filter" placeholder="e.g. z-ai/, deepseek/" spellCheck={false} autoComplete="off" disabled={busy} className="font-mono text-code" />
        </Field>
        <ToggleRow label="Fetch the model list from the server" checked={discover} onChange={setDiscover} disabled={busy} />
        <ToggleRow label="Hide dated snapshots, :free variants and superseded versions" checked={curate} onChange={setCurate} disabled={busy} />
        {limits ? (
          <Field
            label="Limits of your plan (optional)"
            hint={limitProblem ?? 'Empty: codado sends what it has and slows down by itself when the provider says it is too much. Your own chats always go before agents.'}
            danger={!!limitProblem}
          >
            <span className="flex flex-wrap items-center gap-2 text-xs text-fg-2">
              <Input value={atOnce} onChange={(e) => setAtOnce(e.target.value)} aria-label="Requests at once" placeholder="no limit" inputMode="numeric" autoComplete="off" disabled={busy} boxClassName="w-24 shrink-0" />
              requests at once
              <Input value={perMinute} onChange={(e) => setPerMinute(e.target.value)} aria-label="Requests per minute" placeholder="no limit" inputMode="numeric" autoComplete="off" disabled={busy} boxClassName="ml-3 w-24 shrink-0" />
              per minute
            </span>
          </Field>
        ) : null}
        {failed ? (
          <div role="alert" className="rounded-md border border-danger-border bg-danger-soft px-3 py-2.5 text-xs leading-[1.5] text-fg-2">
            <b className="font-semibold text-danger">The connection test failed: </b>
            {failed.test?.error ?? 'no answer'}. Nothing was saved.
          </div>
        ) : null}
        {error ? (
          <div role="alert" className="rounded-md border border-danger-border bg-danger-soft px-3 py-2.5 text-xs leading-[1.5] text-fg-2">
            {error}
          </div>
        ) : null}
        <div className="mt-1 flex items-center gap-2">
          <Button variant="ghost" onClick={() => onOpenChange(false)} disabled={busy}>
            Cancel
          </Button>
          <span className="ml-auto inline-flex items-center gap-2">
            {busy ? (
              <span className="inline-flex items-center gap-1.5 text-xs text-fg-3">
                <Spinner size={11} decorative /> Testing the connection…
              </span>
            ) : null}
            {failed && !busy ? (
              <Button variant="secondary" onClick={() => void submit(true)} disabled={!canSubmit}>
                Save anyway
              </Button>
            ) : null}
            <Button variant="primary" type="submit" disabled={!canSubmit}>
              {failed ? 'Try again' : 'Save'}
            </Button>
          </span>
        </div>
      </form>
    </Modal>
  );
}

function ToggleRow({ label, checked, onChange, disabled }: { label: string; checked: boolean; onChange(v: boolean): void; disabled?: boolean }) {
  return (
    <div className="flex items-center gap-3">
      <span className="min-w-0 flex-1 text-sm text-fg-2">{label}</span>
      <Switch label={label} checked={checked} onChange={onChange} disabled={disabled} />
    </div>
  );
}

function PresetGroup({ title, icon, presets, onPick }: { title: string; icon: React.ReactNode; presets: readonly ProviderPreset[]; onPick(p: ProviderPreset): void }) {
  if (!presets.length) return null;
  return (
    <section aria-label={title} className="grid gap-2">
      <h3 className="m-0 flex items-center gap-1.5 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">
        {icon}
        {title}
      </h3>
      <div className="grid grid-cols-2 gap-2 max-[520px]:grid-cols-1">
        {presets.map((p) => (
          <button
            key={p.id}
            type="button"
            onClick={() => onPick(p)}
            className={cx('flex min-w-0 flex-col items-start rounded-lg border border-border px-3 py-2 text-left hover:bg-hover', 'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus')}
          >
            <span className="text-sm font-semibold text-fg">{p.name}</span>
            <span className="line-clamp-2 text-xs text-fg-3">{p.note}</span>
          </button>
        ))}
      </div>
    </section>
  );
}

function Field({ label, hint, danger, trailing, children }: { label: string; hint: string; danger?: boolean; trailing?: React.ReactNode; children: React.ReactNode }) {
  return (
    <div className="grid gap-1">
      <span className="flex items-center gap-2 text-xs font-semibold text-fg-2">
        {label}
        {trailing ? <span className="ml-auto">{trailing}</span> : null}
      </span>
      {children}
      <span className={cx('text-xs', danger ? 'text-danger' : 'text-fg-3')}>{hint}</span>
    </div>
  );
}
