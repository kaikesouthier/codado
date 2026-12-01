/**
 * Number, time, path and model formatting per DESIGN.md §12 ("412k", "1.05M", "$0.17",
 * "4m 12s", "now / 2m / 1h / Yesterday / Mon"). Pure functions; every lane may import them.
 * Owner: data lane.
 */
import type { ModelInfo, ModelRef } from './protocol/types';

const nf = new Intl.NumberFormat('en-US');

/** 1204 → "1,204" */
export function formatCount(n: number): string {
  return nf.format(Math.round(n));
}

/** Exact token count: 412318 → "412,318" */
export const formatTokensExact = formatCount;

function trim1(x: number): string {
  const s = x.toFixed(1);
  return s.endsWith('.0') ? s.slice(0, -2) : s;
}

/**
 * Compact token count: 940 → "940", 2900 → "2.9k", 18_900 → "18.9k", 412_318 → "412k",
 * 1_048_576 → "1.05M". `precise` keeps one decimal for every k value ("331.7k").
 */
export function formatTokens(n: number, opts: { precise?: boolean } = {}): string {
  const a = Math.abs(n);
  if (a < 1000) return String(Math.round(n));
  if (a < 1_000_000) {
    const k = n / 1000;
    if (opts.precise) return `${k.toFixed(1)}k`;
    return a < 100_000 ? `${trim1(k)}k` : `${Math.round(k)}k`;
  }
  const m = n / 1_000_000;
  const s = m.toFixed(2).replace(/\.?0+$/, '');
  return `${s}M`;
}

/** Context window: 1_048_576 → "1.05M", 205_000 → "205k", 1_000_000 → "1M". */
export function formatContextWindow(n: number): string {
  return formatTokens(n);
}

/**
 * USD: "$0.17" (two decimals ≥ $0.01), "$0.005" (three below), "$1,234.50". `estimated`: the
 * amount includes usage the provider never reported, which the daemon estimated and priced
 * (`Usage.estimated`, `UsageTotals.estimated_cost_usd`, `UsageSummary.estimated_usd`): "≈$0.17".
 */
export function formatCost(usd: number | null | undefined, opts?: { estimated?: boolean }): string {
  return opts?.estimated ? `≈${exactCost(usd)}` : exactCost(usd);
}

/** True when a session's (or day's) spend includes an estimate. */
export function hasEstimatedCost(estimatedUsd: number | null | undefined): boolean {
  return (estimatedUsd ?? 0) > 0;
}

function exactCost(usd: number | null | undefined): string {
  const v = usd ?? 0;
  if (v === 0 || !Number.isFinite(v)) return '$0.00';
  const a = Math.abs(v);
  // A real but tiny spend never reads as free ("$0.000").
  if (a < 0.0005) return v < 0 ? '-<$0.001' : '<$0.001';
  // Three decimals below $0.01, judged on the rounded value (0.0099 → "$0.01", not "$0.010").
  if (Math.round(a * 1000) / 1000 < 0.01) return `$${v.toFixed(3)}`;
  return `$${v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** Price per 1M tokens for the model picker: 0.28 → "$0.28", 0.028 → "$0.028", 2 → "$2.00". */
export function formatPrice(usdPerMTok: number | null | undefined): string {
  if (usdPerMTok == null) return '—';
  return formatCost(usdPerMTok);
}

/** 0.39 → "39%" */
export function formatPercent(ratio: number): string {
  return `${Math.round(ratio * 100)}%`;
}

/**
 * Duration: 420 → "0.4s", 4_200 → "4.2s", 41_000 → "41s", 252_000 → "4m 12s",
 * 27_660_000 → "7h 41m", 273_600_000 → "3d 4h".
 */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0s';
  if (ms < 10_000) return `${trim1(ms / 1000)}s`;
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}

/** Live elapsed time in whole seconds ("38s", "4m 12s", "7h 41m"). */
export function formatElapsed(ms: number): string {
  if (ms < 60_000) return `${Math.max(0, Math.floor(ms / 1000))}s`;
  return formatDuration(ms);
}

const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

function startOfDay(t: number): number {
  const d = new Date(t);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** Relative time for lists: "now", "2m", "1h", "Yesterday", "Mon", "Oct 3". */
export function formatRelativeTime(ts: number, now: number = Date.now()): string {
  const diff = now - ts;
  if (diff < 60_000) return 'now';
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}m`;
  const today = startOfDay(now);
  if (ts >= today) return `${Math.floor(diff / 3_600_000)}h`;
  if (ts >= today - 86_400_000) return 'Yesterday';
  if (ts >= today - 6 * 86_400_000) return WEEKDAYS[new Date(ts).getDay()]!;
  const d = new Date(ts);
  return `${MONTHS[d.getMonth()]} ${d.getDate()}`;
}

/** Recency group for the sidebar "by recency" mode. */
export type RecencyGroup = 'today' | 'yesterday' | 'week' | 'older';
export function recencyGroup(ts: number, now: number = Date.now()): RecencyGroup {
  const today = startOfDay(now);
  if (ts >= today) return 'today';
  if (ts >= today - 86_400_000) return 'yesterday';
  if (ts >= today - 7 * 86_400_000) return 'week';
  return 'older';
}

/** Clock time "03:12". */
export function formatClock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/** Bytes: 812 → "812 B", 3_174 → "3.1 KB", 1_887_437 → "1.8 MB". */
export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${trim1(n / 1024)} KB`;
  if (n < 1024 * 1024 * 1024) return `${trim1(n / 1024 / 1024)} MB`;
  return `${trim1(n / 1024 / 1024 / 1024)} GB`;
}

// ---------------------------------------------------------------------------------------------
// paths

/** Forward slashes and `~` for the home directory: `C:\Users\alice\Documents\codado` → `~/Documents/codado`. */
export function displayPath(path: string): string {
  let p = path.replace(/\\/g, '/');
  p = p.replace(/^[A-Za-z]:\/Users\/[^/]+/, '~').replace(/^\/home\/[^/]+/, '~').replace(/^\/Users\/[^/]+/, '~');
  return p;
}

/** Last path segment: `~/work/tidepool-web` → `tidepool-web`. */
export function baseName(path: string): string {
  const p = path.replace(/[\\/]+$/, '');
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'));
  return i < 0 ? p : p.slice(i + 1);
}

/** `crates/codado-daemon/src/files.rs` → { dir: 'crates/codado-daemon/src/', base: 'files.rs' } */
export function splitPath(path: string): { dir: string; base: string } {
  const p = path.replace(/\\/g, '/');
  const i = p.lastIndexOf('/');
  return i < 0 ? { dir: '', base: p } : { dir: p.slice(0, i + 1), base: p.slice(i + 1) };
}

/** Path relative to the session cwd when inside it (for tool targets). */
export function relativeToCwd(path: string, cwd: string): string {
  const p = path.replace(/\\/g, '/');
  const c = cwd.replace(/\\/g, '/').replace(/\/+$/, '');
  if (c && p.toLowerCase().startsWith(c.toLowerCase() + '/')) return p.slice(c.length + 1);
  return p;
}

/** `ssh://build-01/srv/ledger-api` → 'build-01'; local paths → null. */
export function sshHost(cwd: string): string | null {
  const m = /^ssh:\/\/([^/]+)/.exec(cwd);
  return m ? m[1]! : null;
}

/** Stable 1..5 index for `--tile-N` from a project path. */
export function tileIndex(path: string): 1 | 2 | 3 | 4 | 5 {
  let h = 0;
  for (let i = 0; i < path.length; i++) h = (h * 31 + path.charCodeAt(i)) | 0;
  return ((Math.abs(h) % 5) + 1) as 1 | 2 | 3 | 4 | 5;
}

// ---------------------------------------------------------------------------------------------
// models and providers

/** `openrouter/z-ai/glm-5.3` → { provider: 'openrouter', model: 'z-ai/glm-5.3' } */
export function splitModelRef(ref: ModelRef): { provider: string; model: string } {
  const i = ref.indexOf('/');
  return i < 0 ? { provider: '', model: ref } : { provider: ref.slice(0, i), model: ref.slice(i + 1) };
}

export function modelRefOf(m: Pick<ModelInfo, 'provider' | 'id'>): ModelRef {
  return `${m.provider}/${m.id}`;
}

export function findModel(models: readonly ModelInfo[], ref: ModelRef | null | undefined): ModelInfo | undefined {
  if (!ref) return undefined;
  const { provider, model } = splitModelRef(ref);
  return models.find((m) => m.provider === provider && m.id === model);
}

/** Human model name: catalog display name, else the model id. `short` drops the provider prefix ("DeepSeek V4.1 Flash" → "V4.1 Flash"). */
export function modelLabel(models: readonly ModelInfo[], ref: ModelRef | null | undefined, opts: { short?: boolean } = {}): string {
  if (!ref) return '';
  const m = findModel(models, ref);
  const name = m?.display_name || splitModelRef(ref).model;
  if (!opts.short) return name;
  const words = name.split(' ');
  return words.length > 1 && /^(deepseek|glm|z\.ai|openrouter|qwen|kimi)$/i.test(words[0]!) ? words.slice(1).join(' ') : name;
}

export interface ProviderTile {
  letter: string;
  /** CSS variable name for the tile background, e.g. `--prov-deepseek`. */
  colorVar: string;
  label: string;
}

/** Provider monogram tile (no vendor logos; DESIGN.md §4.1). */
export function providerTile(provider: string): ProviderTile {
  const p = provider.toLowerCase();
  if (p === 'deepseek') return { letter: 'D', colorVar: '--prov-deepseek', label: 'DeepSeek' };
  if (p === 'openrouter') return { letter: 'O', colorVar: '--prov-openrouter', label: 'OpenRouter' };
  if (p === 'glm' || p === 'zai' || p === 'z.ai' || p === 'z-ai') return { letter: 'Z', colorVar: '--prov-zai', label: 'z.ai' };
  return { letter: (provider[0] ?? '?').toUpperCase(), colorVar: '--prov-custom', label: provider };
}

/** Rough token estimate for text (chars / 4) — composer "≈1.2k". */
export function estimateTextTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

/** Image token estimate (≈ w·h / 950, the DeepSeek/OpenAI-style tile heuristic): 1280×720 → ≈970. */
export function estimateImageTokens(width: number, height: number): number {
  return Math.round((width * height) / 950);
}
