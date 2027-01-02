/**
 * MCP servers (docs/MCP_PLAN.md): the daemon commands behind Settings › MCP, and the pure helpers
 * the page uses (labels, the edit a form sends). Secret values go to the daemon once and are never
 * read back: a server's `env` / `headers` come back as `McpValueView`s (a `${VAR}` reference, or
 * only whether a secret is set and its last four characters).
 */
import { client } from './client';
import type {
  ListMcpContextResult,
  ListMcpServersResult,
  McpPromptResult,
  McpResourceResult,
  McpServerEdit,
  McpServerState,
  McpServerStatus,
  McpValueEdit,
  McpValueView,
  SessionId,
} from './protocol/types';

/** The user's servers and, with `cwd`, the project servers there. `null` on a daemon without MCP. */
export async function fetchMcpServers(cwd?: string | null): Promise<ListMcpServersResult | null> {
  return client.callOptional({ type: 'list_mcp_servers', cwd: cwd ?? null });
}

export async function addMcpServer(name: string, server: McpServerEdit): Promise<McpServerStatus> {
  return (await client.call({ type: 'add_mcp_server', name, server })).server;
}

export async function updateMcpServer(name: string, server: McpServerEdit): Promise<McpServerStatus> {
  return (await client.call({ type: 'update_mcp_server', name, server })).server;
}

export async function removeMcpServer(name: string): Promise<void> {
  await client.call({ type: 'remove_mcp_server', name });
}

export async function restartMcpServer(name: string, project: string | null): Promise<McpServerStatus> {
  return (await client.call({ type: 'restart_mcp_server', name, project })).server;
}

export async function mcpServerLog(name: string, project: string | null): Promise<string[]> {
  return (await client.call({ type: 'mcp_server_log', name, project })).lines;
}

/**
 * Approve (`true`), refuse (`false`) or forget (`null`) a project's server. `fingerprint` is the
 * entry the user was shown (its status's): the daemon refuses when the file changed since.
 */
export async function trustMcpServer(project: string, name: string, allow: boolean | null, fingerprint: string | null): Promise<McpServerStatus> {
  return (await client.call({ type: 'trust_mcp_server', project, name, allow, fingerprint })).server;
}

/** The address to open in the browser to sign in to a remote server. */
export async function mcpSignIn(name: string, project: string | null): Promise<string> {
  return (await client.call({ type: 'mcp_sign_in', name, project })).url;
}

export async function mcpSignOut(name: string, project: string | null): Promise<void> {
  await client.call({ type: 'mcp_sign_out', name, project });
}

// ---- prompts and resources in the composer (docs/MCP_PLAN.md §9)

/** Whose servers: a session's, or the folder a new chat would start in. */
export interface McpWhere {
  sessionId?: SessionId | null;
  cwd?: string | null;
}

/** A server may have to start first, and may think for a while. */
const SLOW = { timeoutMs: 90_000 };
const where = (w: McpWhere) => (w.sessionId ? { session_id: w.sessionId } : { cwd: w.cwd ?? null });

/** Prompts and resources of the approved, running servers. `null` on a daemon without them. */
export async function fetchMcpContext(w: McpWhere): Promise<ListMcpContextResult | null> {
  return client.callOptional({ type: 'list_mcp_context', ...where(w) });
}

/** Fills in a prompt: the text and attachments of a message. Sends nothing. */
export async function getMcpPrompt(w: McpWhere, server: string, name: string, args: Record<string, string>): Promise<McpPromptResult> {
  return client.call({ type: 'get_mcp_prompt', ...where(w), server, name, arguments: args }, SLOW);
}

export async function readMcpResource(w: McpWhere, server: string, uri: string): Promise<McpResourceResult> {
  return client.call({ type: 'read_mcp_resource', ...where(w), server, uri }, SLOW);
}

/** Suggested values while an argument is typed; none when the server cannot say. */
export async function completeMcpArgument(
  w: McpWhere,
  server: string,
  of: { prompt: string } | { template: string },
  argument: string,
  value: string,
  known: Record<string, string>,
): Promise<string[]> {
  try {
    return (await client.call({ type: 'complete_mcp_argument', ...where(w), server, ...of, argument, value, arguments: known })).values;
  } catch {
    return [];
  }
}

/** The server and address in the `source_path` of an attachment read from an MCP server. */
export function resourceSource(sourcePath: string | null | undefined): { server: string; uri: string } | null {
  const m = /^mcp-resource:([^:]+):([\s\S]*)$/.exec(sourcePath ?? '');
  return m ? { server: m[1]!, uri: m[2]! } : null;
}

/** Stable key of a server in a list (a project server and a user server may share a name). */
export function mcpKey(s: Pick<McpServerStatus, 'name' | 'project'>): string {
  return `${s.project ?? ''}\u0000${s.name}`;
}

/** A list with `next` merged in (an `mcp_status` event or a command's answer). */
export function withServer(list: readonly McpServerStatus[], next: McpServerStatus): McpServerStatus[] {
  const k = mcpKey(next);
  const at = list.findIndex((s) => mcpKey(s) === k);
  if (at < 0) return [...list, next];
  const out = [...list];
  out[at] = next;
  return out;
}

export type Tone = 'ok' | 'warn' | 'danger' | 'muted';

/** The status word of a server, and its tone. */
export function mcpStateLabel(s: Pick<McpServerStatus, 'state' | 'restarts'>): { text: string; tone: Tone } {
  const labels: Record<McpServerState, { text: string; tone: Tone }> = {
    ready: { text: 'Running', tone: 'ok' },
    starting: { text: s.restarts > 0 ? 'Restarting…' : 'Starting…', tone: 'warn' },
    stopped: { text: 'Starts when a session needs it', tone: 'muted' },
    failed: { text: 'Failed', tone: 'danger' },
    disabled: { text: 'Off', tone: 'muted' },
    pending: { text: 'Waiting for your approval', tone: 'warn' },
    denied: { text: 'Refused', tone: 'muted' },
    shadowed: { text: 'Replaced by your server of the same name', tone: 'muted' },
    needs_auth: { text: 'Needs you to sign in', tone: 'warn' },
    unknown: { text: 'Unknown', tone: 'muted' },
  };
  return labels[s.state] ?? labels.unknown;
}

/** Whether a server is reached over the network: its transport says, never which field is set. */
export function isRemote(s: Pick<McpServerStatus, 'config'>): boolean {
  return s.config.transport === 'http' || s.config.transport === 'sse';
}

/** What a stdio server runs, or a remote server's address, on one line. */
export function mcpTarget(s: Pick<McpServerStatus, 'config'>): string {
  const c = s.config;
  if (isRemote(s)) return c.url ?? '';
  return [c.command ?? '', ...c.args.map((a) => (a === '' || /[\s"']/.test(a) ? JSON.stringify(a) : a))].join(' ').trim();
}

/**
 * Characters that change how text reads without being seen: bidirectional controls, zero-width
 * and other invisible characters, tag characters, and control characters other than line breaks
 * and tabs (the set codado-view's `display_safe` escapes in the TUI).
 */
const HIDDEN =
  // eslint-disable-next-line no-control-regex
  /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180f\u200b-\u200f\u2028\u2029\u202a-\u202e\u2060-\u206f\u3164\ufeff\uffa0\ufff9-\ufffb\u{e0000}-\u{e007f}\u{e0100}-\u{e01ef}]/gu;

/** `text` with those characters written out (`\u{202e}`), so what is shown is what runs. */
export function visibleText(text: string): string {
  return text.replace(HIDDEN, (ch) => `\\u{${ch.codePointAt(0)!.toString(16).padStart(4, '0')}}`);
}

/**
 * Arguments as a user types them on one line: spaces separate, double quotes group (`"a b"`),
 * a backslash keeps the next character. One argument per line also works.
 */
export function splitArgs(text: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quoted = false;
  let started = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === '\\' && i + 1 < text.length && (text[i + 1] === '"' || text[i + 1] === '\\')) {
      cur += text[++i];
      started = true;
    } else if (ch === '"') {
      quoted = !quoted;
      started = true;
    } else if (!quoted && /\s/.test(ch)) {
      if (started) out.push(cur);
      cur = '';
      started = false;
    } else {
      cur += ch;
      started = true;
    }
  }
  if (started) out.push(cur);
  return out;
}

/** `splitArgs`'s inverse, for showing a server's arguments in the form. */
export function joinArgs(args: readonly string[]): string {
  return args.map((a) => (a === '' || /[\s"\\]/.test(a) ? `"${a.replace(/[\\"]/g, (m) => `\\${m}`)}"` : a)).join(' ');
}

/** One `env` or `headers` row of the form. `value` empty with `keep` = leave the stored value as it is. */
export interface ValueRow {
  key: string;
  value: string;
  secret: boolean;
  /** The row was there already: an empty value keeps what the daemon has (a secret the app never saw). */
  keep: boolean;
}

/** Form rows for a server's current `env` / `headers`: shown values are filled in, hidden ones kept. */
export function rowsOf(values: Readonly<Record<string, McpValueView>>): ValueRow[] {
  return Object.entries(values).map(([key, v]) => ({ key, value: v.secret ? '' : (v.text ?? ''), secret: v.secret, keep: true }));
}

/** Names that look like credentials: a new value under one of them is stored as a secret by default. */
export function looksSecret(name: string): boolean {
  return /(key|token|secret|password|passwd|auth|credential|cookie|session)/i.test(name);
}

/**
 * The `env` / `headers` map of an edit (the whole map: rows left out are removed). A kept row with
 * an empty value sends no value, so the daemon keeps it; a secret row's value goes to `.env`.
 */
export function valuesEdit(rows: readonly ValueRow[]): Record<string, McpValueEdit> {
  const out: Record<string, McpValueEdit> = {};
  for (const r of rows) {
    const key = r.key.trim();
    if (!key) continue;
    out[key] = r.keep && r.value === '' ? { secret: r.secret } : { value: r.value, secret: r.secret };
  }
  return out;
}

/** Problems with the rows before anything is sent (the daemon checks again). */
export function rowsProblem(rows: readonly ValueRow[], what: 'variable' | 'header'): string | null {
  const seen = new Set<string>();
  for (const r of rows) {
    const key = r.key.trim();
    if (!key) {
      if (r.value) return `A ${what} has a value but no name.`;
      continue;
    }
    const norm = what === 'header' ? key.toLowerCase() : key;
    if (seen.has(norm)) return `\`${key}\` is there twice.`;
    seen.add(norm);
    if (what === 'variable' && !/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) return `\`${key}\` is not a variable name (letters, digits and _).`;
    if (what === 'header' && !/^[A-Za-z0-9!#$%&'*+\-.^_`|~]+$/.test(key)) return `\`${key}\` is not a header name.`;
    if (!r.keep && !r.value) return `\`${key}\` has no value.`;
  }
  return null;
}

/** The daemon's rule for server names (codado-mcp `names::valid_server_name`). */
export function serverNameProblem(name: string): string | null {
  if (!name) return 'Give it a name.';
  if (name.length > 32) return 'At most 32 characters.';
  if (!/^[A-Za-z0-9_-]+$/.test(name)) return 'Letters, digits, - and _ only.';
  if (name.includes('__') || name.startsWith('_') || name.endsWith('_')) return 'No __, and no _ at either end.';
  return null;
}

/** Patterns from a text field: one per line or comma-separated. */
export function patternList(text: string): string[] {
  return text
    .split(/[\n,]/)
    .map((p) => p.trim())
    .filter(Boolean);
}

/** Whether `name` matches one of the `*` patterns (codado's `read_only_tools` / `disabled_tools`). */
export function matchesPattern(patterns: readonly string[], name: string): boolean {
  return patterns.some((p) => new RegExp(`^${p.split('*').map((x) => x.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*')}$`).test(name));
}

/** `read_only_tools` with one tool marked or unmarked (a pattern covering it is left as it is when marking). */
export function toggledPattern(patterns: readonly string[], tool: string, on: boolean): string[] {
  if (on) return matchesPattern(patterns, tool) ? [...patterns] : [...patterns, tool];
  return patterns.filter((p) => p !== tool);
}
