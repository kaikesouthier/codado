/**
 * Model catalog helpers for the picker, composer and settings (pure; unit-tested). Lane "ui".
 */
import { modelRefOf, providerTile } from '@/lib/format';
import type { ModelInfo, ModelRef, ProviderStatus } from '@/lib/protocol/types';

export type ModelFilter = 'all' | 'vision' | 'reasoning' | 'long' | 'cheap' | 'pinned';

export const ONE_M = 1_000_000;
/** "Under $0.50/M" filter (input price, cache miss). */
export const CHEAP_INPUT = 0.5;

export function matchesFilter(m: ModelInfo, f: ModelFilter, pinned: ReadonlySet<ModelRef>): boolean {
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
    case 'pinned':
      return pinned.has(modelRefOf(m));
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

export interface ProviderGroupModel {
  provider: string;
  label: string;
  status: ProviderStatus | null;
  models: ModelInfo[];
  /** Rarely used models folded under "N more: …". */
  folded: ModelInfo[];
}

/** Group by provider (catalog order), current/pinned/curated first; older generations fold. */
export function groupByProvider(models: readonly ModelInfo[], providers: readonly ProviderStatus[] | null, opts: { current?: ModelRef | null; pinned?: ReadonlySet<ModelRef>; unfold?: boolean } = {}): ProviderGroupModel[] {
  const groups = new Map<string, ProviderGroupModel>();
  for (const m of models) {
    let g = groups.get(m.provider);
    if (!g) {
      g = { provider: m.provider, label: providerTile(m.provider).label, status: providers?.find((p) => p.id === m.provider) ?? null, models: [], folded: [] };
      groups.set(m.provider, g);
    }
    g.models.push(m);
  }
  if (!opts.unfold) {
    for (const g of groups.values()) {
      // Fold discovered models beyond the first three of a provider, unless current or pinned.
      if (g.models.length <= 3) continue;
      const keep: ModelInfo[] = [];
      const fold: ModelInfo[] = [];
      for (const m of g.models) {
        const ref = modelRefOf(m);
        const important = ref === opts.current || opts.pinned?.has(ref) || m.source !== 'discovered';
        if (important || keep.length < 3) keep.push(m);
        else fold.push(m);
      }
      g.models = keep;
      g.folded = fold;
    }
  }
  return [...groups.values()];
}

export type PriceColumn = 'input' | 'cached' | 'output';

/** Cheapest selectable value per price column (shown in --ok semibold). */
export function cheapest(models: readonly ModelInfo[]): Record<PriceColumn, number | null> {
  const pick = (f: (m: ModelInfo) => number | undefined) => {
    let min: number | null = null;
    for (const m of models) {
      const v = f(m);
      if (v !== undefined && (min === null || v < min)) min = v;
    }
    return min;
  };
  return {
    input: pick((m) => m.pricing?.input_per_mtok),
    cached: pick((m) => m.pricing?.cache_hit_per_mtok),
    output: pick((m) => m.pricing?.output_per_mtok),
  };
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
  if (!p.has_api_key) return { tone: 'muted', text: 'Not configured', short: 'no key' };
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

/** The picker collapses such a provider to its header row (DESIGN.md §6.15): rejected or missing key. */
export function providerCollapsed(p: ProviderStatus | null | undefined): boolean {
  return keyRejected(p) || needsKey(p);
}
