/**
 * Tool-call helpers shared by the transcript (cards), sidebar (line 2), inspector (changed files)
 * and permission UI. Pure functions over protocol types. Owner: data lane.
 */
import { relativeToCwd } from './format';
import { own } from './own';
import type {
  AttachmentMeta,
  BrowserCaptchaMetadata,
  BrowserMetadata,
  EditMetadata,
  GlobMetadata,
  GrepMetadata,
  Message,
  ReadMetadata,
  ShellMetadata,
  ToolCallPart,
  ToolState,
  WebfetchMetadata,
} from './protocol/types';

/** Read-only tools render as borderless one-line rows (DESIGN.md §6.10); the rest as outlined cards. */
export const READ_ONLY_TOOLS: ReadonlySet<string> = new Set([
  'read',
  'grep',
  'glob',
  'list',
  'webfetch',
  'web_search',
  'file_outline',
  'find_symbol',
  'git',
  'todo',
  'job_output',
]);
/**
 * The agent tools (`task`, `agent_read`, `agent_wait`, …) are outlined cards too, though some only
 * read: their header links to the agent and shows its live status.
 */
export const MUTATING_TOOLS: ReadonlySet<string> = new Set(['edit', 'write', 'shell', 'job_kill', 'task', 'ask_user', 'agent_send', 'agent_stop', 'agent_manage', 'agent_delete', 'agent_merge', 'agent_board', 'desktop', 'browser', 'canvas']);

/** The `desktop` tool and the names models call it by (the daemon maps them to `desktop`). */
const DESKTOP_TOOL_NAMES: ReadonlySet<string> = new Set(['desktop', 'computer', 'computer_use', 'screen']);

export function isDesktopTool(name: string | null | undefined): boolean {
  return !!name && DESKTOP_TOOL_NAMES.has(name);
}

export function isReadOnlyTool(name: string): boolean {
  return READ_ONLY_TOOLS.has(name);
}

export function isTerminalState(state: ToolState): boolean {
  return state === 'completed' || state === 'error' || state === 'denied' || state === 'aborted';
}

/**
 * Header verbs: `live` while a call runs, `done` once it completed, `act` (the plain verb) in
 * every other state: before it runs (streaming, pending, waiting for permission) and when it did
 * not run to the end (failed, denied, stopped). A failed call never reads as done ("Run cargo test
 * · failed", not "Ran").
 */
const VERBS: Record<string, { live: string; done: string; act: string }> = {
  read: { live: 'Reading', done: 'Read', act: 'Read' },
  grep: { live: 'Searching', done: 'Search', act: 'Search' },
  glob: { live: 'Finding', done: 'Find', act: 'Find' },
  list: { live: 'Listing', done: 'Listed', act: 'List' },
  webfetch: { live: 'Fetching', done: 'Fetched', act: 'Fetch' },
  web_search: { live: 'Searching web', done: 'Searched web', act: 'Search web' },
  file_outline: { live: 'Outlining', done: 'Outlined', act: 'Outline' },
  find_symbol: { live: 'Finding symbols', done: 'Found symbols', act: 'Find symbols' },
  git: { live: 'Running git', done: 'Git', act: 'Git' },
  todo: { live: 'Planning', done: 'Plan', act: 'Plan' },
  job_output: { live: 'Reading job', done: 'Job output', act: 'Read job' },
  edit: { live: 'Editing', done: 'Edited', act: 'Edit' },
  write: { live: 'Writing', done: 'Wrote', act: 'Write' },
  shell: { live: 'Running', done: 'Ran', act: 'Run' },
  job_kill: { live: 'Stopping', done: 'Stopped', act: 'Stop job' },
  task: { live: 'Delegating', done: 'Delegated', act: 'Delegate' },
  ask_user: { live: 'Asking', done: 'Asked user', act: 'Ask user' },
  agent_read: { live: 'Checking', done: 'Checked', act: 'Check' },
  agent_send: { live: 'Messaging', done: 'Messaged', act: 'Message' },
  agent_wait: { live: 'Waiting for', done: 'Waited for', act: 'Wait for' },
  agent_stop: { live: 'Stopping', done: 'Stopped', act: 'Stop' },
  agent_manage: { live: 'Tidying', done: 'Tidied', act: 'Tidy' },
  agent_delete: { live: 'Deleting', done: 'Deleted', act: 'Delete' },
  agent_merge: { live: 'Resolving', done: 'Resolved', act: 'Resolve' },
  agent_board: { live: 'Using the board', done: 'Board', act: 'Board' },
  desktop: { live: 'Controlling', done: 'Controlled', act: 'Control' },
  browser: { live: 'Browsing', done: 'Browsed', act: 'Browse' },
  canvas: { live: 'Looking at', done: 'Looked at', act: 'Look at' },
  memory: { live: 'Using memory', done: 'Memory', act: 'Memory' },
  terminal: { live: 'Reading the terminal', done: 'Read the terminal', act: 'Read the terminal' },
};

/**
 * Verb for the tool header: present tense while running, past tense once completed, and the plain
 * verb otherwise (not run yet, failed, denied or stopped), so a failed call never reads as done.
 */
export function toolVerb(name: string, state: ToolState): string {
  const v = own(VERBS, name);
  if (!v) return name.charAt(0).toUpperCase() + name.slice(1);
  if (state === 'running') return v.live;
  if (state === 'completed') return v.done;
  return v.act;
}

/** Display name of a tool for line 2 ("Shell · cargo bench …"). */
export function toolDisplayName(name: string): string {
  const map: Record<string, string> = {
    shell: 'Shell',
    read: 'Read',
    edit: 'Edit',
    write: 'Write',
    grep: 'Search',
    glob: 'Find',
    list: 'List',
    webfetch: 'Fetch',
    web_search: 'Web search',
    file_outline: 'Outline',
    find_symbol: 'Symbol',
    git: 'Git',
    ask_user: 'Question',
    todo: 'Plan',
    job_output: 'Job',
    job_kill: 'Job',
    task: 'Agent',
    agent_read: 'Agents',
    agent_send: 'Agent',
    agent_wait: 'Waiting for agents',
    agent_stop: 'Agent',
    agent_manage: 'Agent',
    agent_delete: 'Agent',
    agent_merge: 'Worktree',
    agent_board: 'Board',
    desktop: 'Desktop',
    browser: 'Browser',
    canvas: 'Canvas',
    memory: 'Memory',
    terminal: 'Terminal',
  };
  return own(map, name) ?? name;
}

/** Tolerant parse of `ToolCallPart.input` (raw JSON, possibly partial while streaming). */
export function parseToolInput(part: Pick<ToolCallPart, 'input'>): Record<string, unknown> | null {
  const s = part.input.trim();
  if (!s) return null;
  try {
    const v: unknown = JSON.parse(s);
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function str(v: unknown): string | null {
  return typeof v === 'string' && v ? v : null;
}

/** Header target: `ToolCallPart.title`, else parsed from the input (path, command, pattern, url). */
export function toolTarget(part: ToolCallPart, cwd?: string): string {
  if (part.name === 'ask_user') {
    // The daemon titles it `Ask: "<question>"`; the header shows the question itself.
    const askInput = parseToolInput(part);
    const q = str(askInput?.question) ?? str(askInput?.prompt) ?? str(askInput?.query);
    if (q) return q.split('\n')[0]!;
    return part.title ? part.title.replace(/^Ask:\s*"([\s\S]*)"$/, '$1') : '';
  }
  if (part.title) return part.name === 'task' || part.name === 'desktop' || part.name === 'browser' || part.name.startsWith('agent_') ? part.title : cwd ? relativeToCwd(part.title, cwd) : part.title;
  // The daemon titles it "github.com: navigate, fill e4, click e9"; before that, the first site it opens.
  if (part.name === 'browser') return browserHost(part.input) ?? 'browser';
  const input = parseToolInput(part);
  if (!input) return '';
  const path = str(input.path) ?? str(input.file_path);
  switch (part.name) {
    case 'shell':
      return str(input.command)?.split('\n')[0] ?? '';
    case 'grep': {
      const pattern = str(input.pattern) ?? '';
      const where = str(input.path) ?? str(input.glob);
      return where ? `${pattern} in ${where}` : pattern;
    }
    case 'glob':
      return str(input.pattern) ?? '';
    case 'webfetch':
      return str(input.url) ?? '';
    case 'web_search':
      return str(input.query) ?? '';
    case 'find_symbol':
      return str(input.query) ?? '';
    case 'git':
      return str(input.action) ?? 'status';
    case 'ask_user':
      return str(input.question) ?? '';
    case 'job_output':
    case 'job_kill':
      return str(input.job_id) ?? '';
    // The daemon titles it "notepad: click e2, type"; while streaming, the app (or the screen).
    case 'desktop':
      return str(input.app) ?? 'screen';
    case 'task':
      return str(input.description) ?? str(input.title) ?? str(input.summary) ?? str(input.prompt)?.split('\n')[0] ?? '';
    // The agent's name replaces the id in the card (ToolCard looks it up); these are the fallbacks.
    case 'agent_read':
      return str(input.agent_id) ?? 'all agents';
    case 'agent_send':
    case 'agent_stop':
      return str(input.agent_id) ?? '';
    // One agent, several (`agent_ids`) or every finished one (`all: "finished"`).
    case 'agent_delete':
      return agentTargets(input);
    case 'agent_manage':
      return [str(input.action), agentTargets(input)].filter(Boolean).join(' ');
    // "merge <agents>" (keep, discard).
    case 'agent_merge':
      return [str(input.action) ?? 'merge', agentTargets(input)].filter(Boolean).join(' ');
    // A post's first line, or "read".
    case 'agent_board':
      return str(input.text)?.split('\n')[0] ?? 'read';
    case 'agent_wait': {
      const ids = Array.isArray(input.agent_ids) ? input.agent_ids.filter((x): x is string => typeof x === 'string' && !!x) : [];
      return ids.length === 1 ? ids[0]! : ids.length ? `${ids.length} agents` : 'running agents';
    }
    default:
      return path ? (cwd ? relativeToCwd(path, cwd) : path) : '';
  }
}

/** The agents an `agent_delete` / `agent_manage` / `agent_merge` call names, as its header reads them. */
function agentTargets(input: Record<string, unknown>): string {
  if (input.all === 'finished' || input.all === true) return 'all finished agents';
  const ids = Array.isArray(input.agent_ids) ? input.agent_ids.filter((x): x is string => typeof x === 'string' && !!x) : [];
  if (ids.length > 1) return `${ids.length} agents`;
  return str(input.agent_id) ?? ids[0] ?? '';
}

export function metadataOf<T>(part: ToolCallPart): T {
  const md = part.output?.metadata;
  return (md && typeof md === 'object' && !Array.isArray(md) ? md : {}) as T;
}

/**
 * `find_symbol` match counts, or null without its metadata. The `definitions` / `references` arrays
 * are capped (30 / 60 entries), so `definitions_count` / `references_count` (every match) win when
 * present. A group the call's `kind` left out counts 0 (its matches were not listed).
 */
export function symbolCounts(part: ToolCallPart): { definitions: number; references: number } | null {
  const md = metadataOf<{ kind?: unknown; definitions?: unknown; references?: unknown; definitions_count?: unknown; references_count?: unknown }>(part);
  if (!Array.isArray(md.definitions) && !Array.isArray(md.references)) return null;
  const count = (total: unknown, list: unknown) => (typeof total === 'number' && total >= 0 ? total : Array.isArray(list) ? list.length : 0);
  return {
    definitions: md.kind === 'reference' ? 0 : count(md.definitions_count, md.definitions),
    references: md.kind === 'definition' ? 0 : count(md.references_count, md.references),
  };
}

/** "1 definition · 2 references" of a symbol search (`find_symbol`, `grep` with `symbol`), or null when it is none. */
function symbolSummary(part: ToolCallPart): string | null {
  const counts = symbolCounts(part);
  if (!counts) return null;
  const { definitions: d, references: r } = counts;
  if (d + r === 0) return 'no matches';
  return [d ? plural(d, 'definition', 'definitions') : null, r ? plural(r, 'reference', 'references') : null].filter(Boolean).join(' · ');
}

/** `https://www.github.com/login` → `github.com`; `http://localhost:3000/` → `localhost:3000`. */
export function urlHost(url: string): string {
  const u = url.trim();
  const m = /^[a-z][a-z0-9+.-]*:\/\/(?:[^@/?#]*@)?([^/?#]*)/i.exec(u);
  return (m ? m[1]! : u.split(/[/?#]/)[0]!).toLowerCase().replace(/^www\./, '');
}

/**
 * The host of the first page a `browser` call opens (its first `navigate` or `new_tab` with a
 * url), from the input as it stands: whole, or still streaming (then read loosely: the actions
 * are flat objects, so each `{` starts one). Null when it opens none (yet).
 */
export function browserHost(input: string): string | null {
  const opens = (a: unknown): a is { url: string } => {
    const o = a as Record<string, unknown> | null;
    return !!o && typeof o === 'object' && (o.action === 'navigate' || o.action === 'new_tab') && typeof o.url === 'string' && !!o.url.trim();
  };
  const parsed = parseToolInput({ input });
  if (parsed) {
    const first = (Array.isArray(parsed.actions) ? parsed.actions : []).find(opens);
    return first ? urlHost(first.url) || null : null;
  }
  for (const chunk of input.split('{').slice(2)) {
    if (!/"action"\s*:\s*"(?:navigate|new_tab)"/.test(chunk)) continue;
    const m = /"url"\s*:\s*"((?:[^"\\]|\\.)*)/.exec(chunk);
    if (m?.[1]) return urlHost(m[1].replace(/\\\//g, '/')) || null;
  }
  return null;
}

/** The tools whose screenshots show above the call's text (image attachments on the output). */
const SHOT_TOOLS: ReadonlySet<string> = new Set(['desktop', 'browser', 'canvas']);

/** The screenshots (and zooms) a `desktop` or `browser` call returned, in order. */
export function toolShots(part: ToolCallPart): AttachmentMeta[] {
  if (!SHOT_TOOLS.has(part.name) || !part.output) return [];
  return part.output.attachments.filter((a) => a.kind.type === 'image');
}

/** The address a `browser` call's tab ended on, when the tool reported it. */
export function browserUrl(part: ToolCallPart): string | null {
  if (part.name !== 'browser') return null;
  const url = metadataOf<BrowserMetadata>(part).url;
  return typeof url === 'string' && url.trim() ? url.trim() : null;
}

/** What a paid captcha solve cost: "$0.0015", "$0.003", "$0.12". */
export function formatSolveCost(usd: number): string {
  if (!Number.isFinite(usd) || usd <= 0) return '$0';
  return usd >= 0.01 ? `$${usd.toFixed(2)}` : `$${Number(usd.toFixed(5))}`;
}

/** "captcha passed (free)", "captcha solved · $0.0015", "captcha failed"; null without one. */
export function captchaText(c: BrowserCaptchaMetadata | null | undefined): string | null {
  if (!c || typeof c !== 'object') return null;
  switch (c.state) {
    case 'passed':
      if (c.method === 'solve') return typeof c.cost_usd === 'number' && c.cost_usd > 0 ? `captcha solved · ${formatSolveCost(c.cost_usd)}` : 'captcha solved';
      if (c.method === 'handoff') return 'captcha passed';
      return 'captcha passed (free)';
    case 'waiting':
      return 'captcha waiting';
    case 'challenge':
      return 'captcha challenge left';
    case 'failed':
      return 'captcha failed';
    case 'none':
      // `captcha` found none on the page.
      return null;
    default:
      return c.state ? `captcha ${c.state}` : null;
  }
}

/** How a hand-off to the user ended, as the header says it. */
const HANDOFF_TEXT: Record<string, string> = {
  done: 'handed back',
  solved: 'solved by you',
  timeout: 'hand-off timed out',
  skipped: 'hand-off skipped',
};

export interface DiffStat {
  added: number;
  removed: number;
}

/** +/− counts of an edit/write call (metadata, else counted from the diff text). */
export function diffStatOf(part: ToolCallPart): DiffStat | null {
  if (part.name !== 'edit' && part.name !== 'write') return null;
  const md = metadataOf<EditMetadata>(part);
  if (typeof md.added === 'number' || typeof md.removed === 'number') return { added: md.added ?? 0, removed: md.removed ?? 0 };
  return md.diff ? countDiff(md.diff) : null;
}

/** Five diffstat blocks (DESIGN.md §6.10): proportional, all gray below 5 changed lines. */
export function diffstatBlocks(stat: DiffStat): Array<'add' | 'del' | 'none'> {
  const total = stat.added + stat.removed;
  if (total < 5) return ['none', 'none', 'none', 'none', 'none'];
  let add = Math.round((stat.added / total) * 5);
  if (stat.added > 0 && add === 0) add = 1;
  if (stat.removed > 0 && add === 5) add = 4;
  return Array.from({ length: 5 }, (_, i) => (i < add ? 'add' : 'del'));
}

/** "1 line", "2 lines". */
function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** Meta text on the right of a tool header: "186 lines", "14 matches", "212 files", "18.2k chars", "exit 0". */
export function toolMeta(part: ToolCallPart): string {
  if (!part.output) return '';
  switch (part.name) {
    case 'read': {
      const md = metadataOf<ReadMetadata>(part);
      if (md.image) {
        const img = part.output.attachments.find((a) => a.kind.type === 'image');
        return img && img.kind.type === 'image' ? `${img.kind.width}×${img.kind.height} image` : 'image';
      }
      if (md.total_lines === 0 || md.start_line === 0) return 'empty file';
      const n = md.start_line != null && md.end_line != null ? md.end_line - md.start_line + 1 : md.total_lines;
      return n != null ? plural(n, 'line', 'lines') : '';
    }
    case 'grep': {
      const found = symbolSummary(part);
      if (found != null) return found;
      const md = metadataOf<GrepMetadata>(part);
      if (md.matches != null) return plural(md.matches, 'match', 'matches');
      return md.files != null ? plural(md.files, 'file', 'files') : '';
    }
    case 'glob': {
      const md = metadataOf<GlobMetadata>(part);
      return md.count != null ? plural(md.count, 'file', 'files') : '';
    }
    case 'webfetch': {
      const md = metadataOf<WebfetchMetadata>(part);
      return md.chars != null ? `${(md.chars / 1000).toFixed(1)}k chars` : '';
    }
    case 'shell': {
      const md = metadataOf<ShellMetadata & { background?: boolean; moved_to_background?: boolean }>(part);
      // "Steer now" while it ran: it went on as a background job (shell.rs `moved_to_background`).
      if (md.moved_to_background) return 'moved to background';
      if (md.background) return 'background job';
      return md.exit_code != null ? `exit ${md.exit_code}` : '';
    }
    case 'task': {
      // Older (in-memory subagent) results: `agent` + `steps`; agents as sessions: `kind`.
      // `context: 'summary'`: the agent started with a summary of this conversation.
      const md = metadataOf<{ agent?: string; kind?: string; type?: string; steps?: number; context?: string }>(part);
      const bits: string[] = [];
      const kind = (typeof md.type === 'string' && md.type) || (typeof md.kind === 'string' && md.kind) || md.agent;
      if (kind) bits.push(kind);
      if (md.context === 'summary') bits.push('with context');
      if (typeof md.steps === 'number') bits.push(plural(md.steps, 'step', 'steps'));
      return bits.join(' · ');
    }
    case 'agent_send': {
      const input = parseToolInput(part);
      return input?.delivery === 'queue' ? 'queue' : 'steer';
    }
    case 'agent_wait': {
      const input = parseToolInput(part);
      return input?.until === 'any' ? 'until any' : 'until all';
    }
    case 'web_search': {
      const md = metadataOf<{ count?: number; results?: unknown[] }>(part);
      const n = typeof md.count === 'number' ? md.count : Array.isArray(md.results) ? md.results.length : null;
      return n != null ? plural(n, 'result', 'results') : '';
    }
    case 'file_outline': {
      const md = metadataOf<{ symbols_count?: number }>(part);
      return typeof md.symbols_count === 'number' ? plural(md.symbols_count, 'symbol', 'symbols') : '';
    }
    case 'find_symbol': {
      return symbolSummary(part) ?? '';
    }
    case 'git': {
      const md = metadataOf<{ action?: string }>(part);
      return typeof md.action === 'string' ? md.action : '';
    }
    case 'desktop': {
      // "3 actions · 1 screenshot", or how it stopped (the user took over or pressed the hotkey).
      const md = metadataOf<{ actions?: unknown[]; screenshots?: number; stopped?: string }>(part);
      if (md.stopped === 'hotkey') return 'stopped by hotkey';
      if (md.stopped === 'takeover') return 'you took over';
      const bits: string[] = [];
      if (Array.isArray(md.actions) && md.actions.length) bits.push(plural(md.actions.length, 'action', 'actions'));
      if (typeof md.screenshots === 'number' && md.screenshots > 0) bits.push(plural(md.screenshots, 'screenshot', 'screenshots'));
      return bits.join(' · ');
    }
    case 'browser': {
      // "4 actions · 1 screenshot · 2 page errors · captcha solved · $0.0015", and how a hand-off or the batch ended.
      const md = metadataOf<BrowserMetadata>(part);
      const bits: string[] = [];
      const actions = typeof md.actions === 'number' ? md.actions : Array.isArray(md.actions) ? md.actions.length : 0;
      if (actions > 0) bits.push(plural(actions, 'action', 'actions'));
      if (typeof md.screenshots === 'number' && md.screenshots > 0) bits.push(plural(md.screenshots, 'screenshot', 'screenshots'));
      if (typeof md.errors === 'number' && md.errors > 0) bits.push(plural(md.errors, 'page error', 'page errors'));
      const captcha = captchaText(md.captcha);
      if (captcha) bits.push(captcha);
      if (typeof md.handoff === 'string' && md.handoff) bits.push(own(HANDOFF_TEXT, md.handoff) ?? `hand-off ${md.handoff}`);
      if (md.stopped === 'site') bits.push('stopped: new site');
      else if (md.stopped === 'dialog') bits.push('stopped: dialog');
      return bits.join(' · ');
    }
    case 'canvas': {
      const n = metadataOf<{ canvas?: { problems?: number } }>(part).canvas?.problems;
      return typeof n !== 'number' ? '' : n > 0 ? plural(n, 'thing to fix', 'things to fix') : 'looks clean';
    }
    case 'ask_user': {
      const md = metadataOf<{ answer?: unknown }>(part);
      if (typeof md.answer !== 'string' || !md.answer) return '';
      const a = md.answer.length > 60 ? `${md.answer.slice(0, 59)}…` : md.answer;
      return `“${a}”`;
    }
    default:
      return '';
  }
}

/** What an `ask_user` request offers: the question, the choices, and whether a typed answer is allowed. */
export interface AskUserSpec {
  question: string;
  options: string[];
  allowCustom: boolean;
}

function askFromObject(o: Record<string, unknown> | null): Omit<AskUserSpec, 'question'> | null {
  if (!o) return null;
  const rawOpts = Array.isArray(o.options) ? o.options : Array.isArray(o.choices) ? o.choices : Array.isArray(o.answers) ? o.answers : null;
  if (!rawOpts && typeof o.allow_custom !== 'boolean') return null;
  const options = (rawOpts ?? []).filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map((x) => x.trim());
  return { options: [...new Set(options)], allowCustom: typeof o.allow_custom === 'boolean' ? o.allow_custom : true };
}

function askFromJson(t: string): Omit<AskUserSpec, 'question'> | null {
  if (!t.trim().startsWith('{')) return null;
  try {
    const v: unknown = JSON.parse(t);
    return askFromObject(v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null);
  } catch {
    return null;
  }
}

/**
 * An `ask_user` permission request read back: the daemon puts the question in `title` and
 * `{"options":[...],"allow_custom":bool}` in `detail` (possibly after a warning paragraph about
 * control characters, so the last line that parses as an object wins). Falls back to the call's
 * own input (`options`/`allow_custom` or their aliases) when given. A request with no options
 * always takes a typed answer (it would be unanswerable otherwise).
 */
export function parseAskUser(req: { title: string; detail: string }, input?: Record<string, unknown> | null): AskUserSpec {
  const question = splitSubagentTitle(req.title).title.trim() || str(input?.question) || str(input?.prompt) || 'The agent has a question';
  let parsed = askFromJson(req.detail);
  if (!parsed) {
    const lines = req.detail.replace(/\r\n/g, '\n').split('\n');
    for (let i = lines.length - 1; i >= 0 && !parsed; i--) parsed = askFromJson(lines[i]!);
  }
  parsed ??= askFromObject(input ?? null);
  const options = parsed?.options ?? [];
  const allowCustom = parsed ? parsed.allowCustom || options.length === 0 : true;
  return { question, options, allowCustom };
}

/**
 * The daemon prefixes requests a subagent raises with `[subagent: <description>] ` (subagent.rs);
 * the UI shows the description separately and the title without it.
 */
export function splitSubagentTitle(title: string): { subagent: string | null; title: string } {
  const m = /^\[subagent:\s*([^\]]*)\]\s*/.exec(title);
  return m ? { subagent: m[1]!.trim() || 'subagent', title: title.slice(m[0].length) } : { subagent: null, title };
}

export function shellExitCode(part: ToolCallPart): number | null {
  const md = metadataOf<ShellMetadata>(part);
  return typeof md.exit_code === 'number' ? md.exit_code : null;
}

/** Wall time of a tool call in ms (live when still running and `now` is given). */
export function toolDurationMs(part: ToolCallPart, now?: number): number | null {
  if (part.started_at == null) return null;
  const end = part.ended_at ?? now;
  return end == null ? null : Math.max(0, end - part.started_at);
}

/**
 * Effective timeout in ms of a running tool call when known: `webfetch` has a fixed 30 s. A `shell`
 * command has none: its `timeout_ms` only says when it goes on in the background.
 */
export function toolTimeoutMs(part: Pick<ToolCallPart, 'name'>): number | null {
  return part.name === 'webfetch' ? 30_000 : null;
}

// ---------------------------------------------------------------------------------------------
// unified diffs

export type DiffLineKind = 'hunk' | 'add' | 'del' | 'ctx' | 'meta';

export interface DiffLine {
  kind: DiffLineKind;
  /** Line text without the +/-/space prefix (hunk/meta: the whole line). */
  text: string;
  oldNo: number | null;
  newNo: number | null;
}

/** Parse a unified diff into display lines with old/new line numbers. */
export function parseUnifiedDiff(diff: string): DiffLine[] {
  const out: DiffLine[] = [];
  let oldNo = 0;
  let newNo = 0;
  for (const raw of diff.replace(/\r\n/g, '\n').split('\n')) {
    if (raw.startsWith('@@')) {
      const m = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
      if (m) {
        oldNo = Number(m[1]);
        newNo = Number(m[2]);
      }
      out.push({ kind: 'hunk', text: raw, oldNo: null, newNo: null });
    } else if (raw.startsWith('+++') || raw.startsWith('---') || raw.startsWith('diff ') || raw.startsWith('index ')) {
      out.push({ kind: 'meta', text: raw, oldNo: null, newNo: null });
    } else if (raw.startsWith('+')) {
      out.push({ kind: 'add', text: raw.slice(1), oldNo: null, newNo: newNo++ });
    } else if (raw.startsWith('-')) {
      out.push({ kind: 'del', text: raw.slice(1), oldNo: oldNo++, newNo: null });
    } else if (raw.startsWith('\\')) {
      out.push({ kind: 'meta', text: raw, oldNo: null, newNo: null });
    } else if (raw.length || out.length) {
      out.push({ kind: 'ctx', text: raw.startsWith(' ') ? raw.slice(1) : raw, oldNo: oldNo++, newNo: newNo++ });
    }
  }
  while (out.length && out[out.length - 1]!.kind === 'ctx' && out[out.length - 1]!.text === '') out.pop();
  return out;
}

export function countDiff(diff: string): DiffStat {
  let added = 0;
  let removed = 0;
  for (const l of diff.split('\n')) {
    if (l.startsWith('+') && !l.startsWith('+++')) added++;
    else if (l.startsWith('-') && !l.startsWith('---')) removed++;
  }
  return { added, removed };
}

export interface ChangedFile {
  path: string;
  added: number;
  removed: number;
  /** Tool calls that touched it (for the review sheet). */
  callIds: string[];
}

/** Files changed by completed edit/write calls in the given messages, in first-touch order. */
export function changedFiles(messages: Iterable<Message>, cwd?: string): ChangedFile[] {
  const byPath = new Map<string, ChangedFile>();
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call' || (p.name !== 'edit' && p.name !== 'write') || p.state !== 'completed') continue;
      const md = metadataOf<EditMetadata>(p);
      const input = parseToolInput(p);
      const raw = md.path ?? str(input?.path) ?? p.title;
      if (!raw) continue;
      const path = cwd ? relativeToCwd(raw, cwd) : raw;
      const stat = diffStatOf(p) ?? { added: 0, removed: 0 };
      const f = byPath.get(path);
      if (f) {
        f.added += stat.added;
        f.removed += stat.removed;
        f.callIds.push(p.call_id);
      } else byPath.set(path, { path, added: stat.added, removed: stat.removed, callIds: [p.call_id] });
    }
  }
  return [...byPath.values()];
}
