/**
 * Model catalog helpers for the picker, composer and settings (pure; unit-tested). Lane "ui".
 */
import { modelRefOf, providerTile } from '@/lib/format';
import type { ModelInfo, ModelRef, ProviderStatus } from '@/lib/protocol/types';

export type ModelFilter = 'all' | 'vision' | 'reasoning' | 'long' | 'cheap';

export const ONE_M = 1_000_000;
/** "Under $0.50/M" filter (input price, cache miss). */
export const CHEAP_INPUT = 0.5;

export function matchesFilter(m: ModelInfo, f: ModelFilter): boolean {
  switch (f) {
    case 'all':
      return true;
    case 'vision':
      return m.supports_images;
    case 'reasoning':
      return m.supports_reasoning;
    case 'long':
      return m.context_window >= ONE_M * 0.95;
    case 'cheap':
      return !!m.pricing && m.pricing.input_per_mtok < CHEAP_INPUT;
  }
}

/** Free-text search over name, id, provider and capabilities ("vision", "reasoning", "1m"). */
export function matchesQuery(m: ModelInfo, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const hay = [
    m.display_name,
    m.id,
    m.provider,
    providerTile(m.provider).label,
    m.supports_images ? 'vision images' : 'text only',
    m.supports_reasoning ? 'reasoning thinking' : '',
    m.context_window >= ONE_M * 0.95 ? '1m long context' : '',
  ]
    .join(' ')
    .toLowerCase();
  return q.split(/\s+/).every((w) => hay.includes(w));
}

/** How well a model answers a search: 0 = the whole phrase is in its name or id, 1 = every word is, 2 = it matched by provider or capability. */
export function matchRank(m: ModelInfo, query: string): 0 | 1 | 2 {
  const q = query.trim().toLowerCase();
  const name = `${m.display_name} ${m.id}`.toLowerCase();
  if (name.includes(q)) return 0;
  return q.split(/\s+/).every((w) => name.includes(w)) ? 1 : 2;
}

/** Search results, best match first; `preferred` (favourites, recent) wins between equal matches, then catalog order. */
export function searchModels(models: readonly ModelInfo[], query: string, preferred: ReadonlySet<ModelRef>): ModelInfo[] {
  return models
    .filter((m) => matchesQuery(m, query))
    .map((m, i) => ({ m, i, rank: matchRank(m, query), pref: preferred.has(modelRefOf(m)) ? 0 : 1 }))
    .sort((a, b) => a.rank - b.rank || a.pref - b.pref || a.i - b.i)
    .map((x) => x.m);
}

export interface PickerProvider {
  provider: string;
  label: string;
  status: ProviderStatus | null;
  models: ModelInfo[];
}

/**
 * The picker's provider list, in catalog order: `ready`, and `attention` (key rejected or missing,
 * rate limited, unreachable). A provider with a key that failed before it listed any model is in
 * `attention` too, so it does not just vanish.
 */
export function pickerProviders(models: readonly ModelInfo[], providers: readonly ProviderStatus[] | null, now: number = Date.now()): { ready: PickerProvider[]; attention: PickerProvider[] } {
  const all = new Map<string, PickerProvider>();
  const entry = (id: string): PickerProvider => {
    let g = all.get(id);
    if (!g) all.set(id, (g = { provider: id, label: providerTile(id).label, status: providers?.find((p) => p.id === id) ?? null, models: [] }));
    return g;
  };
  for (const m of models) entry(m.provider).models.push(m);
  for (const p of providers ?? []) if (p.has_api_key && needsAttention(p, now)) entry(p.id);
  const list = [...all.values()];
  return { ready: list.filter((g) => !needsAttention(g.status, now)), attention: list.filter((g) => needsAttention(g.status, now)) };
}

/** Models of the latest sessions (newest first), without repeats. */
export function recentModels(sessions: ReadonlyArray<{ model: ModelRef }>, limit = 8): ModelRef[] {
  const out = new Set<ModelRef>();
  for (const s of sessions) {
    if (out.size >= limit) break;
    if (s.model) out.add(s.model);
  }
  return [...out];
}

/** "Cold cache on switch · next turn ≈ $0.062" = last_context_tokens × input price of the target. */
export function coldCacheCost(lastContextTokens: number, target: ModelInfo | undefined): number | null {
  if (!target?.pricing || lastContextTokens <= 0) return null;
  return (lastContextTokens / ONE_M) * target.pricing.input_per_mtok;
}

/** The vision-capable model closest to `current` (same provider first, then nearest input price). */
export function nearestVisionModel(models: readonly ModelInfo[], current: ModelInfo | undefined): ModelInfo | undefined {
  const vision = models.filter((m) => m.supports_images && (!current || modelRefOf(m) !== modelRefOf(current)));
  if (!vision.length) return undefined;
  const price = current?.pricing?.input_per_mtok ?? 0;
  return [...vision].sort((a, b) => {
    const sp = Number(b.provider === current?.provider) - Number(a.provider === current?.provider);
    if (sp) return sp;
    return Math.abs((a.pricing?.input_per_mtok ?? 99) - price) - Math.abs((b.pricing?.input_per_mtok ?? 99) - price);
  })[0];
}

export type ProviderHealth = { tone: 'ok' | 'warn' | 'danger' | 'muted'; text: string; short: string };

/** Provider latency: 182 → "182 ms", 1240 → "1.2 s", 17882 → "17.9 s", 120400 → "120 s". */
export function formatLatency(ms: number): string {
  const r = Math.round(ms);
  if (!Number.isFinite(r) || r < 0) return '—';
  if (r < 1000) return `${r} ms`;
  const s = r / 1000;
  return s < 100 ? `${s.toFixed(1)} s` : `${Math.round(s)} s`;
}

/** Provider health line ("Connected · 142 ms", "Rate limited · resets in 4m", "Key rejected (401)"). */
export function providerHealth(p: ProviderStatus | null | undefined, now: number = Date.now()): ProviderHealth {
  if (!p) return { tone: 'muted', text: 'Status unknown', short: 'unknown' };
  if (needsKey(p)) return { tone: 'muted', text: 'Not configured', short: 'no key' };
  if (p.last_error && /^(401|403)$/.test(p.last_error.code)) return { tone: 'danger', text: `Key rejected (${p.last_error.code})`, short: 'key rejected' };
  if (p.rate_limited_until && p.rate_limited_until > now) {
    const mins = Math.max(1, Math.ceil((p.rate_limited_until - now) / 60_000));
    return { tone: 'warn', text: `Rate limited · resets in ${mins}m`, short: 'rate limited' };
  }
  if (p.connected === false) return { tone: 'danger', text: p.last_error ? `Unreachable · ${p.last_error.message}` : 'Unreachable', short: 'unreachable' };
  if (p.connected) return { tone: 'ok', text: p.latency_ms != null ? `Connected · ${formatLatency(p.latency_ms)}` : 'Connected', short: p.latency_ms != null ? formatLatency(p.latency_ms) : 'connected' };
  return { tone: 'muted', text: 'Not checked yet', short: 'not checked' };
}

export function keyRejected(p: ProviderStatus | null | undefined): boolean {
  return !!p?.last_error && /^(401|403)$/.test(p.last_error.code);
}

/**
 * A provider whose models cannot run: no key configured. OpenAI-compatible endpoints are exempt
 * (local servers often need no key).
 */
export function needsKey(p: ProviderStatus | null | undefined): boolean {
  return !!p && !p.has_api_key && p.profile !== 'openai_compat';
}

/** The picker hides such a provider's models (DESIGN.md §6.15): rejected or missing key. */
export function providerCollapsed(p: ProviderStatus | null | undefined): boolean {
  return keyRejected(p) || needsKey(p);
}

/** Whether the picker lists a provider under "Needs attention" (its models may still be usable). */
export function needsAttention(p: ProviderStatus | null | undefined, now: number = Date.now()): boolean {
  if (providerCollapsed(p)) return true;
  const { tone } = providerHealth(p, now);
  return tone === 'warn' || tone === 'danger';
}

/** Hostname of a provider base URL, plus "coding plan" for z.ai's coding endpoint. */
export function providerHost(baseUrl: string | null | undefined): string | null {
  if (!baseUrl) return null;
  try {
    const u = new URL(baseUrl);
    return `${u.hostname}${/\/coding\//.test(u.pathname) ? ' · coding plan' : ''}`;
  } catch {
    return baseUrl;
  }
}
