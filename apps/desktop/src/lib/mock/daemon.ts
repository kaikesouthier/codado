/**
 * In-memory daemon for the mock bridge: answers every command (incl. PROTOCOL_ADDITIONS), keeps
 * its own state, and emits protocol events exactly like the real daemon (session-level events to
 * everyone, message/part events only for subscribed sessions). Scripted turns stream thinking and
 * text at a configurable token rate and drive tool calls through their states, including
 * permission requests. Owner: data lane.
 */
import { agentFromMeta, agentOptionsFromMeta, compactionFromMeta, defaultWatchSettings, emptyUsageTotals, fileRewindsFromMeta, ProtocolError, watchFromMeta, WatchStatusSchema, withWatch } from '../protocol/schemas';
import {
  type AttachmentMeta,
  COMPACTION_META_KEY,
  FEATURE_ABORT_KEEP_AGENTS,
  FEATURE_CLIENT_MSG_ID,
  FEATURE_SAFETY_EXACT,
  FILE_REWINDS_META_KEY,
  isSessionLevelEvent,
  type AbortResult,
  type BuildInfo,
  type Command,
  type CommandOf,
  type CompactionState,
  type CompactSessionResult,
  type DiscardMessagesResult,
  type DiscardScope,
  type FileRewindPreview,
  type FileRewindRecord,
  type MessageId,
  type RewindFile,
  type RewindFilesResult,
  type ForkSessionResult,
  type MessageDraft,
  type RestoreMessagesResult,
  type ConfigView,
  type CommandResults,
  type Delta,
  type Event,
  type Message,
  type Part,
  type PermissionDecision,
  type PermissionRequest,
  type QueuedMessage,
  type Session,
  type SessionId,
  type ToolCallPart,
  type JsonValue,
  type SearchEngineStatus,
  type LspLanguageStatus,
  type LspStatusResult,
  type DesktopActivityEntry,
  type WatchStatus,
  type BrowserLogin,
  type BrowserStatusResult,
  type FoundBrowser,
  type SolverStatus,
  type BrowserInputEvent,
  type BrowserViewDialog,
  type BrowserViewState,
  type BrowserViewTab,
} from '../protocol/types';
import { isHiddenSession } from '../agents';
import { relativeToCwd } from '../format';
import { countDiff } from '../tools';
import { fakeScreenshot } from './png';
import { isMcpCommand, MockMcp } from './mcp';
import { isAgentTypeCommand, MockAgentTypes } from './agentTypes';
import { isMemoryCommand, MockMemory } from './memory';
import { isTerminalCommand, MockTerminals } from './terminals';
import { buildWorld, MOCK_PRESETS, mkSession, mockId, output, S1_LIVE_CONTINUATION, S1_LIVE_THINKING, type MockSessionState, type MockWorld, type Scenario } from './fixtures';

export interface MockDaemonOptions {
  scenario?: Scenario | string;
  /** Run the scripted live stream / background activity (false for tests and stable screenshots). */
  stream?: boolean;
  /** Speed multiplier (2 = twice as fast). */
  speed?: number;
  /** Tokens per second for streamed text (default 300). */
  tokensPerSecond?: number;
  /** Simulated round-trip latency for responses in ms (default 4). */
  latencyMs?: number;
  now?: number;
  /** `hello.app_container`: the daemon runs inside a packaged Windows app (Settings › Daemon warns). */
  appContainer?: string;
}

class Aborted extends Error {}
/** A scripted turn that ended with `finish: error` (session status → error). */
class TurnFailed extends Error {}

const clone = <T>(v: T): T => structuredClone(v);

const MOCK_HELPER_QUESTIONS = `<questions>
Q: Which payment provider?
- Stripe
- Mercado Pago
- PayPal
Q: Is domain search real or a mock for now?
- A mock is enough
- Real, through a registrar API
</questions>`;

function mockHelperPrompt(text: string): string {
  const said = text.replace(/\s+/g, ' ').trim().slice(0, 120);
  return `<prompt>
I want to build a modern web hosting platform with a dark, responsive dashboard.

Requirements:
- Accounts with sign up and login
- A domain search screen and a server management dashboard
- Pricing tiers with a checkout flow and subscription billing webhooks

Context from me: ${said}

When it is done, run the tests and show me how to try the checkout locally.
</prompt>
<notes>
- Assumed subscription billing, not one-time payments
- Kept the stack open for you to choose from what the project uses
</notes>`;
}

function draftOf(m: Message): MessageDraft | null {
  if (m.role !== 'user') return null;
  const text = m.parts.flatMap((p) => (p.type === 'text' ? [p.text] : [])).join('\n\n');
  const attachments = m.parts.flatMap((p) => (p.type === 'attachment' ? [p.attachment] : []));
  return text || attachments.length ? { text, attachments } : null;
}

function filesChangedIn(messages: readonly Message[]): string[] {
  const files = new Set<string>();
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call' || (p.name !== 'edit' && p.name !== 'write')) continue;
      try {
        const path = (JSON.parse(p.input) as { path?: unknown }).path;
        if (typeof path === 'string') files.add(path);
      } catch {
        /* no path to name */
      }
    }
  }
  return [...files];
}

/** The whole turn of message `at`; a user message inside a turn goes alone. In the mock every user message starts a turn. */
function turnRange(messages: readonly Message[], at: number): [number, number] {
  let from = at;
  while (from > 0 && messages[from]!.role !== 'user') from--;
  let to = from + 1;
  while (to < messages.length && messages[to]!.role !== 'user') to++;
  return [from, to];
}

/** The mock's diff of an agent's worktree. */
const MOCK_WORKTREE_PATCH = [
  'diff --git a/src/retry.rs b/src/retry.rs',
  'index 1111111..2222222 100644',
  '--- a/src/retry.rs',
  '+++ b/src/retry.rs',
  '@@ -1,4 +1,6 @@',
  ' pub fn retries() -> u32 {',
  '-    3',
  '+    // Configurable since the agent changed it.',
  '+    std::env::var("RETRIES").ok().and_then(|v| v.parse().ok())',
  '+        .unwrap_or(3)',
  ' }',
  '',
].join('\n');

// ---- rewinding files (docs/CHECKPOINTS_PLAN.md) ----
// The mock has no disk: a file's history is the completed `edit`/`write` calls that touched it,
// their diffs give what a rewind would put back, and a standing rewind makes a file "already as it
// was". A `.toml` file plays the one a formatter changed after the agent (a conflict).

/** A change the mock "recorded": one completed `edit` / `write` call. */
interface MockFileChange {
  path: string;
  display: string;
  diff: string | null;
  created: boolean;
}

/** A rewind the mock applied: the files it changed, as its own preview showed them (for the undo). */
interface MockRewind {
  id: string;
  sid: SessionId;
  undone: boolean;
  files: RewindFile[];
}

const BINARY_FILE = /\.(png|jpe?g|gif|webp|ico|bin|pdf|zip|woff2?)$/i;

/** The given diffs undone, newest first, as one diff from "now" to "before them". */
function reverseDiffs(diffs: readonly string[], display: string): string {
  const out = [`--- ${display}`, `+++ ${display}`];
  for (const diff of [...diffs].reverse()) {
    let dels: string[] = [];
    let adds: string[] = [];
    const flush = () => {
      out.push(...dels, ...adds);
      dels = [];
      adds = [];
    };
    let inHunk = false;
    for (const l of diff.replace(/\r\n/g, '\n').split('\n')) {
      if (l.startsWith('@@')) {
        flush();
        inHunk = true;
        out.push(l.replace(/^@@ -(\S+) \+(\S+) @@/, '@@ -$2 +$1 @@'));
      } else if (!inHunk) continue;
      else if (l.startsWith('+')) dels.push(`-${l.slice(1)}`);
      else if (l.startsWith('-')) adds.push(`+${l.slice(1)}`);
      else {
        flush();
        if (l) out.push(l);
      }
    }
    flush();
  }
  return `${out.join('\n')}\n`;
}

/** Bytes of each side of a diff (context counts on both). */
function diffSides(diff: string): { now: number; after: number } {
  let now = 0;
  let after = 0;
  for (const l of diff.split('\n')) {
    if (l.startsWith('---') || l.startsWith('+++') || l.startsWith('@@')) continue;
    const n = l.length; // the sign stands in for the line break
    if (l.startsWith('-')) now += n;
    else if (l.startsWith('+')) after += n;
    else if (l) (now += n), (after += n);
  }
  return { now, after };
}

function absolutePath(cwd: string, rel: string): string {
  if (/^([A-Za-z]:[\\/]|[\\/])/.test(rel)) return rel;
  const sep = cwd.includes('\\') ? '\\' : '/';
  return `${cwd.replace(/[\\/]+$/, '')}${sep}${rel.replace(/[\\/]/g, sep)}`;
}

/** The completed `edit` / `write` calls and the commands (`shell`) of some messages. */
function changesIn(messages: readonly Message[], cwd: string): { changes: MockFileChange[]; commands: string[] } {
  const changes: MockFileChange[] = [];
  const commands: string[] = [];
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call') continue;
      let input: Record<string, unknown> = {};
      try {
        input = JSON.parse(p.input) as Record<string, unknown>;
      } catch {
        /* cut off while streaming */
      }
      if (p.name === 'shell' && ['completed', 'error', 'aborted'].includes(p.state) && typeof input.command === 'string') commands.push(input.command);
      if ((p.name !== 'edit' && p.name !== 'write') || p.state !== 'completed') continue;
      const md = (p.output?.metadata ?? {}) as { path?: unknown; diff?: unknown; created?: unknown };
      const rel = typeof md.path === 'string' ? md.path : typeof input.path === 'string' ? input.path : null;
      if (!rel) continue;
      changes.push({ path: absolutePath(cwd, rel), display: relativeToCwd(rel, cwd), diff: typeof md.diff === 'string' ? md.diff : null, created: md.created === true });
    }
  }
  return { changes, commands };
}

export class MockDaemon {
  readonly world: MockWorld;
  /** Which daemon this is: a simulated restart (Settings › Daemon & about) changes all four. */
  version = '0.4.2-mock';
  pid = 4242;
  startedAt: number;
  build: BuildInfo = { commit: '05eba1b2c3d4', commit_time: 1_796_083_200, dirty: false };
  private readonly listeners = new Set<(ev: Event) => void>();
  private readonly searchKeys = new Map<string, string>();
  /** The `browser` tool's side (Settings › Browser); tests reshape it (no browser found, a slow download). */
  readonly browser: MockBrowserState = initialBrowserState();
  /** The browser pane's side (`browser_view` and friends); tests reshape it with `setBrowserView`. */
  readonly view: MockBrowserView = { dock: false, headless: false, sessions: new Map(), viewing: null, frame: 0, acked: 0, pendingFrame: false, inputs: [], windows: [] };
  /** What `desktop_activity` answers, newest first; null: a few calls made up from the first sessions. Tests replace it. */
  desktopLog: DesktopActivityEntry[] | null = null;
  private mcp: MockMcp | null = null;
  private readonly subscribed = new Set<SessionId>();
  private readonly turns = new Map<SessionId, AbortController>();
  private readonly permissionWaiters = new Map<string, (d: { decision: PermissionDecision; note: string | null }) => void>();
  private readonly timers = new Set<ReturnType<typeof setTimeout>>();
  private readonly opts: Required<Omit<MockDaemonOptions, 'now' | 'scenario' | 'appContainer'>>;
  private stopped = false;
  /** Failed attempts per session for the `[scenario:error-…]` prompts (codado-mock semantics: the retry succeeds). */
  private readonly failures = new Map<SessionId, number>();
  /** Applied file rewinds by id (their undo needs what they changed). */
  private readonly rewinds = new Map<string, MockRewind>();

  constructor(options: MockDaemonOptions = {}) {
    const scenario = (['main', 'empty', 'long', 'idle', 'permission', 'states', 'fresh', 'quick'].includes(options.scenario ?? '') ? options.scenario : 'main') as Scenario;
    this.world = buildWorld(scenario, options.now ?? Date.now());
    this.startedAt = this.world.now - (3 * 24 + 4) * 3_600_000;
    this.appContainer = options.appContainer ?? null;
    this.opts = { stream: options.stream ?? true, speed: options.speed ?? 1, tokensPerSecond: options.tokensPerSecond ?? 300, latencyMs: options.latencyMs ?? 4 };
    if (this.opts.stream) this.startBackground();
  }

  /**
   * The packaged Windows app the daemon runs inside (`hello.app_container`); tests set it to see
   * Settings › Daemon warn about it.
   */
  appContainer: string | null = null;

  /** `hello.features` as the app's connection reports them; tests take some away (an older daemon). */
  features: string[] = [FEATURE_CLIENT_MSG_ID, FEATURE_ABORT_KEEP_AGENTS, FEATURE_SAFETY_EXACT];

  /**
   * config.toml edited by hand: `change` applies to the settings, which move one revision on (a
   * change the app built earlier is then `stale`). With `announce`, clients hear of it at once (the
   * real daemon's watcher takes up to a second).
   */
  handEditConfig(change: (config: ConfigView) => void, announce = false): void {
    const w = this.world;
    change(w.config);
    w.config.revision = (w.config.revision ?? 0) + 1;
    if (announce) this.emit({ type: 'config_updated', config: clone(w.config) });
  }

  // ------------------------------------------------------------------ plumbing

  onEvent(cb: (ev: Event) => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  stop(): void {
    this.stopped = true;
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
    for (const c of this.turns.values()) c.abort();
  }

  /** The notes of the `memory` tool. */
  readonly memory = new MockMemory();
  readonly agentTypes = new MockAgentTypes();
  /** The user's terminals (tests read `terminals.ran`). */
  readonly terminals = new MockTerminals(
    (ev) => this.defer(() => this.emit(ev)),
    (id) => this.world.sessions.get(id)?.session.cwd ?? '',
  );

  private emit(ev: Event): void {
    if (this.stopped) return;
    const sid = 'session_id' in ev ? (ev as { session_id: SessionId | null }).session_id : null;
    if (!isSessionLevelEvent(ev) && !(sid && this.subscribed.has(sid))) return;
    const copy = clone(ev);
    for (const cb of this.listeners) cb(copy);
  }

  /** The browser pane's events go to the viewing connection whatever it subscribed (like the daemon). */
  private emitView(ev: EventOfView): void {
    if (this.stopped) return;
    const copy = clone(ev);
    for (const cb of this.listeners) cb(copy);
  }

  private defer(fn: () => void, ms = 0): void {
    const t = setTimeout(() => {
      this.timers.delete(t);
      if (!this.stopped) fn();
    }, ms);
    this.timers.add(t);
  }

  // ------------------------------------------------------------------ the browser pane

  /** `browser_view_state` for a session (what `browser_view` and `browser_window` answer). */
  browserViewState(sid: SessionId | null): BrowserViewState {
    const v = this.view;
    const s = sid ? v.sessions.get(sid) : undefined;
    const want = v.viewing && v.viewing.session === sid ? v.viewing.tab : null;
    const viewing = want && s?.tabs.some((t) => t.name === want) ? want : (s?.current ?? null);
    return {
      session_id: sid,
      running: !!s && s.tabs.length > 0,
      tabs: clone(s?.tabs ?? []),
      current: s?.current ?? null,
      viewing,
      headless: v.headless,
      docked: v.dock && !!s && !s.popped,
      popped: !!s?.popped,
      busy: !!s?.busy,
      handoff: !!s?.handoff,
      dialog: s?.dialog ? clone(s.dialog) : null,
    };
  }

  /**
   * Change a session's browser as the agent would (tabs, the current tab, busy, a hand-off, a
   * dialog); the viewing connection gets the new state and a fresh frame. Tests and the
   * `[scenario:browser]` turn use it.
   */
  setBrowserView(sid: SessionId, patch: Partial<MockBrowserViewSession>): void {
    const cur = this.view.sessions.get(sid) ?? { tabs: [], current: null, popped: false, busy: false, handoff: false, dialog: null };
    this.view.sessions.set(sid, { ...cur, ...clone(patch) });
    this.viewChanged(sid);
  }

  /** Send the viewer a frame now (tests): one in flight, like the daemon. */
  sendBrowserFrame(): void {
    this.view.pendingFrame = true;
    this.pumpFrame();
  }

  private viewChanged(sid: SessionId, frame = true): void {
    const v = this.view.viewing;
    if (!v || v.session !== sid) return;
    this.emitView({ type: 'browser_view_state', state: this.browserViewState(sid) });
    if (frame) this.sendBrowserFrame();
  }

  private pumpFrame(): void {
    const v = this.view;
    const at = v.viewing;
    if (!at || !v.pendingFrame || v.frame > v.acked) return;
    const state = this.browserViewState(at.session);
    const tab = state.tabs.find((t) => t.name === state.viewing);
    // A popped-out window shows itself (no frames), unless the browser has no windows.
    if (!tab || (state.popped && !state.headless)) return;
    v.pendingFrame = false;
    v.frame += 1;
    const width = at.width || 1280;
    const height = at.height || 800;
    // A quarter-size picture: the pane scales it up (the real daemon sends the device pixels).
    const png = fakeScreenshot(Math.max(8, Math.round(width / 4)), Math.max(8, Math.round(height / 4)), tab.url.length + v.frame);
    this.emitView({ type: 'browser_frame', session_id: at.session, tab: tab.name, frame: v.frame, data: base64(png), width, height });
  }

  private browserInput(sid: SessionId, tab: string | null, input: BrowserInputEvent): void {
    this.view.inputs.push({ session: sid, tab, input: clone(input) });
    const s = this.view.sessions.get(sid);
    if (!s) return;
    const name = tab ?? this.browserViewState(sid).viewing;
    switch (input.kind) {
      case 'navigate': {
        if (!/^https?:\/\//i.test(input.url)) throw new ProtocolError({ code: 'browser', message: 'only http and https addresses open in the browser' });
        const host = URL.canParse(input.url) ? new URL(input.url).hostname : input.url;
        s.tabs = s.tabs.map((t) => (t.name === name ? { ...t, url: input.url, title: host } : t));
        this.viewChanged(sid);
        break;
      }
      case 'dialog':
        s.dialog = null;
        this.viewChanged(sid);
        break;
      case 'back':
      case 'forward':
      case 'reload':
        this.defer(() => this.sendBrowserFrame(), 20);
        break;
      default:
        break;
    }
  }

  /** `[scenario:browser]`: one `browser` call that opens a page (the pane opens by itself). */
  private async browserStep(st: MockSessionState, m: Message, turnStart: number, signal: AbortSignal): Promise<void> {
    const sid = st.session.id;
    const url = 'https://example.com/';
    const call: ToolCallPart = { type: 'tool_call', call_id: mockId('call'), name: 'browser', input: JSON.stringify({ actions: [{ action: 'navigate', url }] }), state: 'running', title: `navigate ${url}`, output: null, started_at: Date.now(), ended_at: null };
    const i = this.startPart(st, m, call);
    this.activity(st, 'tool', { tool: 'browser', title: call.title!, step: 1, turnStartedAt: turnStart });
    const tabs: BrowserViewTab[] = this.view.sessions.get(sid)?.tabs.length ? this.view.sessions.get(sid)!.tabs : [{ name: 't1', title: 'Example Domain', url, private: false }];
    this.setBrowserView(sid, { tabs, current: tabs[0]!.name, busy: true });
    try {
      await this.sleep(700, signal);
    } finally {
      this.setBrowserView(sid, { busy: false });
    }
    this.updatePart(st, m, i, { ...call, state: 'completed', ended_at: Date.now(), output: output(`Opened ${url} in t1: "Example Domain".`, {}) });
  }

  private sleep(ms: number, signal?: AbortSignal): Promise<void> {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) return reject(new Aborted());
      const t = setTimeout(() => {
        this.timers.delete(t);
        resolve();
      }, ms / this.opts.speed);
      this.timers.add(t);
      signal?.addEventListener('abort', () => {
        clearTimeout(t);
        this.timers.delete(t);
        reject(new Aborted());
      });
    });
  }

  private state(sid: SessionId): MockSessionState {
    const s = this.world.sessions.get(sid);
    if (!s) throw new ProtocolError({ code: 'session_not_found', message: `session not found: ${sid}` });
    return s;
  }

  // ------------------------------------------------------------------ state mutations (+ events)

  private touch(st: MockSessionState): void {
    st.session.updated_at = Date.now();
    st.session.message_count = st.messages.length;
  }

  private upsert(st: MockSessionState): void {
    this.touch(st);
    this.emit({ type: 'session_upserted', session: clone(st.session) });
  }

  private setStatus(st: MockSessionState, status: Session['status']): void {
    st.session.status = status;
    this.touch(st);
    this.emit({ type: 'session_status', session_id: st.session.id, status });
  }

  private startMessage(st: MockSessionState, role: 'user' | 'assistant', parts: Part[] = [], origin = role === 'user' ? 'user' : 'assistant', clientMsgId: string | null = null): Message {
    const now = Date.now();
    const m: Message = {
      id: mockId('msg'),
      session_id: st.session.id,
      seq: st.messages.length ? st.messages[st.messages.length - 1]!.seq + 1 : 0,
      role,
      origin,
      created_at: now,
      model: role === 'assistant' ? st.session.model : null,
      parts: [],
      usage: null,
      finish: null,
      error: null,
      // User messages (and daemon notes) finish when they enter the history.
      finished_at: role === 'user' ? now : null,
      discarded: false,
      removed_at: null,
      client_msg_id: clientMsgId,
    };
    st.messages.push(m);
    this.emit({ type: 'message_started', session_id: st.session.id, message: clone(m) });
    // Like the daemon: the new message_count follows every appended message.
    this.upsert(st);
    for (const p of parts) this.startPart(st, m, p);
    return m;
  }

  private startPart(st: MockSessionState, m: Message, part: Part): number {
    const index = m.parts.length;
    m.parts.push(part);
    this.emit({ type: 'part_started', session_id: st.session.id, message_id: m.id, index, part: clone(part) });
    return index;
  }

  private updatePart(st: MockSessionState, m: Message, index: number, part: Part): void {
    m.parts[index] = part;
    this.emit({ type: 'part_updated', session_id: st.session.id, message_id: m.id, index, part: clone(part) });
  }

  private delta(st: MockSessionState, m: Message, index: number, delta: Exclude<Delta, { kind: 'unknown' }>): void {
    const p = m.parts[index];
    if (!p) return;
    if (p.type === 'text' && delta.kind === 'text') p.text += delta.text;
    else if (p.type === 'reasoning' && delta.kind === 'reasoning') p.text += delta.text;
    else if (p.type === 'tool_call' && delta.kind === 'tool_input') p.input += delta.text;
    else if (p.type === 'tool_call' && delta.kind === 'tool_output') p.output = { ...(p.output ?? output('')), content: (p.output?.content ?? '') + delta.text };
    this.emit({ type: 'part_delta', session_id: st.session.id, message_id: m.id, index, delta });
  }

  private finishMessage(st: MockSessionState, m: Message, finish: Message['finish'], error: string | null = null): void {
    const outTokens = Math.round(m.parts.reduce((n, p) => n + (p.type === 'text' || p.type === 'reasoning' ? p.text.length : 0), 0) / 4);
    const ctx = st.session.usage.last_context_tokens + outTokens + 800;
    m.usage = { input_tokens: ctx, output_tokens: outTokens, reasoning_tokens: Math.round(outTokens * 0.4), cache_read_tokens: Math.round(ctx * 0.96), cache_miss_tokens: Math.round(ctx * 0.04), cost_usd: null };
    m.finish = finish;
    m.error = error;
    m.finished_at = Date.now();
    this.emit({ type: 'message_finished', session_id: st.session.id, message_id: m.id, usage: clone(m.usage), finish, error, finished_at: m.finished_at });
    const u = st.session.usage;
    st.session.usage = {
      ...u,
      input_tokens: u.input_tokens + ctx,
      output_tokens: u.output_tokens + outTokens,
      cache_read_tokens: u.cache_read_tokens + Math.round(ctx * 0.96),
      cache_miss_tokens: u.cache_miss_tokens + Math.round(ctx * 0.04),
      cost_usd: u.cost_usd + (ctx * 0.04 * 0.28 + ctx * 0.96 * 0.028 + outTokens * 1.1) / 1_000_000,
      last_context_tokens: ctx,
      requests: u.requests + 1,
    };
    this.emit({ type: 'usage_updated', session_id: st.session.id, totals: clone(st.session.usage), context: { system: 18_900, tools: 0, conversation: Math.round(ctx * 0.8), reasoning: Math.round(ctx * 0.15) } });
  }

  private activity(st: MockSessionState, kind: 'thinking' | 'text' | 'tool' | 'waiting' | 'idle', extra: { tool?: string; title?: string; tps?: number; step?: number; turnStartedAt?: number } = {}): void {
    this.emit({
      type: 'session_activity',
      session_id: st.session.id,
      kind,
      tool: extra.tool ?? null,
      title: extra.title ?? null,
      tokens_per_sec: extra.tps ?? null,
      step: extra.step ?? 0,
      turn_started_at: kind === 'idle' ? null : (extra.turnStartedAt ?? Date.now()),
      last_token_at: kind === 'thinking' || kind === 'text' ? Date.now() : null,
    });
  }

  /** Stream text into a part at the configured token rate (≈4 chars per token, 16 ms frames). */
  private async streamInto(st: MockSessionState, m: Message, index: number, kind: 'text' | 'reasoning' | 'tool_input' | 'tool_output', textToStream: string, signal: AbortSignal, tps = this.opts.tokensPerSecond): Promise<void> {
    const frameMs = 16;
    const charsPerFrame = Math.max(1, Math.round(((tps * 4) / 1000) * frameMs));
    for (let i = 0; i < textToStream.length; i += charsPerFrame) {
      this.delta(st, m, index, { kind, text: textToStream.slice(i, i + charsPerFrame) });
      await this.sleep(frameMs, signal);
    }
  }

  private waitPermission(req: PermissionRequest, signal: AbortSignal): Promise<{ decision: PermissionDecision; note: string | null }> {
    return new Promise((resolve, reject) => {
      this.permissionWaiters.set(req.id, resolve);
      signal.addEventListener('abort', () => {
        this.permissionWaiters.delete(req.id);
        reject(new Aborted());
      });
    });
  }

  /**
   * Emit one `session_activity` per running session (what a client sees within 1 s of connecting
   * to a real daemon). Called by the mock transport on connect, also when streams are off.
   */
  emitInitialActivity(): void {
    const now = Date.now();
    const act = (sid: SessionId, kind: 'thinking' | 'text' | 'tool' | 'waiting', extra: { tool?: string; title?: string; tps?: number; step: number; started: number; lastToken: number | null }) => {
      const st = this.world.sessions.get(sid);
      if (!st || (st.session.status !== 'running' && st.session.status !== 'awaiting_permission')) return;
      this.emit({ type: 'session_activity', session_id: sid, kind, tool: extra.tool ?? null, title: extra.title ?? null, tokens_per_sec: extra.tps ?? null, step: extra.step, turn_started_at: extra.started, last_token_at: extra.lastToken });
    };
    act('ses_01JMOCK00000000000000S01', 'thinking', { tps: 84, step: 37, started: now - 252_000, lastToken: now });
    act('ses_01JMOCK00000000000000S02', 'tool', { tool: 'shell', title: 'cargo bench -p codado-store', step: 41, started: now - 372_000, lastToken: now - 2_000 });
    act('ses_01JMOCK00000000000000S07', 'waiting', { step: 12, started: now - 5 * 3_600_000, lastToken: now - 6 * 60_000 });
    act('ses_01JMOCK00000000000000S09', 'text', { tps: 64, step: 214, started: now - 27_660_000, lastToken: now });
    // The running agent of S13 (a child session): searching.
    act('ses_01JMOCK00000000000000S14', 'tool', { tool: 'grep', title: 'max_retries in crates/', step: 6, started: now - 208_000, lastToken: now - 3_000 });
  }

  // ------------------------------------------------------------------ scripted turns

  private startBackground(): void {
    const live = this.world.liveSessionId;
    if (live) {
      const t = setTimeout(() => void this.runTurn(live, (st, signal) => this.liveContinuation(st, signal)), 700 / this.opts.speed);
      this.timers.add(t);
    }
    // Background sessions report activity at 1 Hz (PROTOCOL_ADDITIONS #1).
    const tick = () => {
      if (this.stopped) return;
      const now = Date.now();
      const bg: Array<[SessionId, () => void]> = [
        [
          'ses_01JMOCK00000000000000S02',
          () => {
            const st = this.world.sessions.get('ses_01JMOCK00000000000000S02');
            if (st?.session.status === 'running') this.activity(st, 'tool', { tool: 'shell', title: 'cargo bench -p codado-store', step: 41, turnStartedAt: now - 372_000 });
          },
        ],
        [
          'ses_01JMOCK00000000000000S09',
          () => {
            const st = this.world.sessions.get('ses_01JMOCK00000000000000S09');
            if (st?.session.status === 'running') this.activity(st, 'text', { tps: 61 + Math.round(Math.random() * 8), step: 214, turnStartedAt: now - 27_660_000 });
          },
        ],
        [
          'ses_01JMOCK00000000000000S14',
          () => {
            const st = this.world.sessions.get('ses_01JMOCK00000000000000S14');
            if (st?.session.status === 'running') this.activity(st, 'tool', { tool: 'grep', title: 'max_retries in crates/', step: 6, turnStartedAt: now - 208_000 });
          },
        ],
        [
          'ses_01JMOCK00000000000000S07',
          () => {
            const st = this.world.sessions.get('ses_01JMOCK00000000000000S07');
            if (st?.session.status === 'running')
              this.emit({ type: 'session_activity', session_id: st.session.id, kind: 'waiting', tool: null, title: null, tokens_per_sec: null, step: 12, turn_started_at: now - 5 * 3_600_000, last_token_at: now - 6 * 60_000 });
          },
        ],
      ];
      for (const [, f] of bg) f();
      const t = setTimeout(tick, 1000);
      this.timers.add(t);
    };
    tick();
  }

  private async runTurn(sid: SessionId, script: (st: MockSessionState, signal: AbortSignal) => Promise<void>): Promise<void> {
    const st = this.world.sessions.get(sid);
    if (!st) return;
    this.turns.get(sid)?.abort();
    const ctrl = new AbortController();
    this.turns.set(sid, ctrl);
    try {
      await script(st, ctrl.signal);
      if (this.turns.get(sid) === ctrl) {
        this.turns.delete(sid);
        this.setStatus(st, 'idle');
        this.activity(st, 'idle');
        await this.runQueued(st);
      }
    } catch (e) {
      if (!(e instanceof Aborted)) {
        if (!(e instanceof TurnFailed)) console.error('[mock daemon] turn failed', e);
        if (this.turns.get(sid) === ctrl) this.turns.delete(sid);
        this.setStatus(st, 'error');
        this.activity(st, 'idle');
      }
    }
  }

  private async runQueued(st: MockSessionState): Promise<void> {
    const next = st.session.queued.shift();
    if (!next) return;
    this.upsert(st);
    this.startMessage(st, 'user', [{ type: 'text', text: next.text }], next.origin, next.client_msg_id ?? null);
    void this.runTurn(st.session.id, (s, sig) => this.genericTurn(s, next.text, sig));
  }

  /** Continue s1's live message: more thinking, an answer with a table + code, a shell call, done. */
  private async liveContinuation(st: MockSessionState, signal: AbortSignal): Promise<void> {
    const m = st.messages[st.messages.length - 1];
    if (!m || m.role !== 'assistant' || m.finish !== null) return;
    const turnStart = Date.now() - 300_000;
    let idx = m.parts.findIndex((p) => p.type === 'reasoning' && p.text === S1_LIVE_THINKING);
    if (idx < 0) idx = this.startPart(st, m, { type: 'reasoning', text: '', duration_ms: null });
    this.activity(st, 'thinking', { tps: 84, step: 37, turnStartedAt: turnStart });
    await this.streamInto(st, m, idx, 'reasoning', S1_LIVE_CONTINUATION.thinkingTail, signal);
    const r = m.parts[idx] as Extract<Part, { type: 'reasoning' }>;
    this.updatePart(st, m, idx, { ...r, duration_ms: 14_000 });
    const ti = this.startPart(st, m, { type: 'text', text: '' });
    this.activity(st, 'text', { tps: 300, step: 37, turnStartedAt: turnStart });
    await this.streamInto(st, m, ti, 'text', S1_LIVE_CONTINUATION.answer, signal);
    await this.runShell(st, m, S1_LIVE_CONTINUATION.shellCommand, S1_LIVE_CONTINUATION.shellOutput, signal, turnStart);
    const fi = this.startPart(st, m, { type: 'text', text: '' });
    await this.streamInto(st, m, fi, 'text', S1_LIVE_CONTINUATION.finalText, signal);
    this.finishMessage(st, m, 'stop');
  }

  private async runShell(st: MockSessionState, m: Message, command: string, out: string, signal: AbortSignal, turnStart: number): Promise<void> {
    const call: ToolCallPart = { type: 'tool_call', call_id: mockId('call'), name: 'shell', input: '', state: 'streaming', title: null, output: null, started_at: null, ended_at: null };
    const ci = this.startPart(st, m, call);
    await this.streamInto(st, m, ci, 'tool_input', JSON.stringify({ command }), signal, 600);
    const started = Date.now();
    this.updatePart(st, m, ci, { ...(m.parts[ci] as ToolCallPart), state: 'running', title: command, started_at: started });
    this.activity(st, 'tool', { tool: 'shell', title: command, step: 38, turnStartedAt: turnStart });
    for (const line of out.split('\n')) {
      this.delta(st, m, ci, { kind: 'tool_output', text: `${line}\n` });
      await this.sleep(180, signal);
    }
    const done = m.parts[ci] as ToolCallPart;
    this.updatePart(st, m, ci, {
      ...done,
      state: 'completed',
      ended_at: Date.now(),
      output: output(out, { exit_code: 0, timed_out: false, cancelled: false, duration_ms: Date.now() - started, shell: 'Git Bash', output_chars: out.length }),
    });
  }

  /** Reply to a user message: think, answer in markdown, read a file, ask to edit, finish. */
  /** Removing and restoring need an idle session, like the daemon. */
  private refuseHistoryChange(st: MockSessionState): void {
    if (this.turns.has(st.session.id) || st.session.status === 'running' || st.session.status === 'awaiting_permission') {
      throw new ProtocolError({ code: 'invalid', message: 'the session is running; stop it first' });
    }
  }

  /** A prompt helper's answer: questions for a rough first draft, then a prompt. */
  private async helperTurn(st: MockSessionState, text: string, signal: AbortSignal): Promise<void> {
    this.setStatus(st, 'running');
    await this.sleep(60, signal);
    const m = this.startMessage(st, 'assistant');
    const ti = this.startPart(st, m, { type: 'text', text: '' });
    const first = st.messages.filter((x) => x.role === 'user').length === 1;
    const answer = first && /website|site/i.test(text) ? MOCK_HELPER_QUESTIONS : mockHelperPrompt(text);
    await this.streamInto(st, m, ti, 'text', answer, signal);
    this.finishMessage(st, m, 'stop');
    st.session.usage = { ...st.session.usage, cost_usd: st.session.usage.cost_usd + 0.0004 };
    this.upsert(st);
  }

  private async genericTurn(st: MockSessionState, prompt: string, signal: AbortSignal): Promise<void> {
    const turnStart = Date.now();
    this.setStatus(st, 'running');
    await this.sleep(250, signal);
    const m = this.startMessage(st, 'assistant');
    // `[scenario:error-429]` (as in codado-mock): the first attempt fails after a few words; a
    // `retry_turn` (or any later attempt) answers normally.
    const fail = /\[scenario:error-(429|500|400)\]/.exec(prompt);
    if (fail && (this.failures.get(st.session.id) ?? 0) === 0) {
      this.failures.set(st.session.id, 1);
      const ti = this.startPart(st, m, { type: 'text', text: '' });
      await this.streamInto(st, m, ti, 'text', 'Looking into it', signal);
      const msg = fail[1] === '429' ? 'HTTP 429: rate limited (retries exhausted)' : `HTTP ${fail[1]}: provider error`;
      this.finishMessage(st, m, 'error', msg);
      this.emit({ type: 'notice', session_id: st.session.id, level: 'error', message: msg });
      throw new TurnFailed(msg);
    }
    const ri = this.startPart(st, m, { type: 'reasoning', text: '', duration_ms: null });
    this.activity(st, 'thinking', { tps: 300, step: 1, turnStartedAt: turnStart });
    const thinking = `The user wrote: "${prompt.slice(0, 120)}". Look at the relevant code first, then propose a concrete change. Keep the answer short and show the diff.`;
    const tThink = Date.now();
    await this.streamInto(st, m, ri, 'reasoning', thinking, signal);
    this.updatePart(st, m, ri, { ...(m.parts[ri] as Extract<Part, { type: 'reasoning' }>), duration_ms: Date.now() - tThink });
    if (/\[scenario:browser\]/.test(prompt)) await this.browserStep(st, m, turnStart, signal);

    const read: ToolCallPart = { type: 'tool_call', call_id: mockId('call'), name: 'read', input: JSON.stringify({ path: 'apps/desktop/src/lib/api.ts' }), state: 'running', title: 'apps/desktop/src/lib/api.ts', output: null, started_at: Date.now(), ended_at: null };
    const rdi = this.startPart(st, m, read);
    this.activity(st, 'tool', { tool: 'read', title: read.title!, step: 1, turnStartedAt: turnStart });
    await this.sleep(300, signal);
    this.updatePart(st, m, rdi, { ...read, state: 'completed', ended_at: Date.now(), output: output('     1\timport { store } from "./store/store";\n     2\t…', { start_line: 1, end_line: 120, total_lines: 640 }) });

    const ti = this.startPart(st, m, { type: 'text', text: '' });
    this.activity(st, 'text', { tps: 300, step: 2, turnStartedAt: turnStart });
    await this.streamInto(
      st,
      m,
      ti,
      'text',
      `Here is what I would change for **${prompt.slice(0, 60) || 'this'}**:\n\n- keep the store outside React\n- batch deltas once per frame\n- subscribe per message\n\n\`\`\`ts\nexport const useMessage = (sid: string, mid: string) =>\n  useSyncExternalStore((cb) => store.subscribe(\`m:\${mid}\`, cb), () => store.get(sid, mid));\n\`\`\`\n\nApplying the edit now.`,
      signal,
    );

    const diff = '--- a/apps/desktop/src/lib/api.ts\n+++ b/apps/desktop/src/lib/api.ts\n@@ -10,3 +10,4 @@\n import { store } from "./store/store";\n-const EMPTY = [];\n+const EMPTY: readonly string[] = Object.freeze([]);\n+export const VERSION = 2;\n export function useIds() {}';
    const edit: ToolCallPart = { type: 'tool_call', call_id: mockId('call'), name: 'edit', input: '', state: 'streaming', title: null, output: null, started_at: null, ended_at: null };
    const ei = this.startPart(st, m, edit);
    await this.streamInto(st, m, ei, 'tool_input', JSON.stringify({ path: 'apps/desktop/src/lib/api.ts', old_string: 'const EMPTY = [];', new_string: 'const EMPTY: readonly string[] = Object.freeze([]);' }), signal, 900);
    let current = m.parts[ei] as ToolCallPart;
    let decision: PermissionDecision = 'allow_once';
    let note: string | null = null;
    if (st.session.permission_mode === 'ask_writes' || st.session.permission_mode === 'read_only') {
      if (st.session.permission_mode === 'read_only') decision = 'deny';
      else {
        this.updatePart(st, m, ei, (current = { ...current, state: 'awaiting_permission', title: 'apps/desktop/src/lib/api.ts' }));
        const req: PermissionRequest = { id: mockId('req'), session_id: st.session.id, message_id: m.id, call_id: current.call_id, tool: 'edit', title: 'Edit apps/desktop/src/lib/api.ts', detail: diff, pattern: `${st.session.cwd}/apps/desktop/src/lib/api.ts`, created_at: Date.now() };
        st.permissions.push(req);
        this.setStatus(st, 'awaiting_permission');
        this.emit({ type: 'permission_requested', session_id: st.session.id, request: clone(req) });
        this.activity(st, 'waiting', { step: 2, turnStartedAt: turnStart });
        ({ decision, note } = await this.waitPermission(req, signal));
        this.setStatus(st, 'running');
      }
    }
    if (decision === 'deny') {
      this.updatePart(st, m, ei, { ...current, state: 'denied', title: 'apps/desktop/src/lib/api.ts', ended_at: Date.now(), output: output(note ? `Denied by the user: "${note}"` : 'Denied by the user.', {}, { is_error: true }) });
    } else {
      const started = Date.now();
      this.updatePart(st, m, ei, (current = { ...current, state: 'running', title: 'apps/desktop/src/lib/api.ts', started_at: started }));
      await this.sleep(400, signal);
      const stat = countDiff(diff);
      this.updatePart(st, m, ei, { ...current, state: 'completed', ended_at: Date.now(), output: output('Edited apps/desktop/src/lib/api.ts.', { path: 'apps/desktop/src/lib/api.ts', diff, added: stat.added, removed: stat.removed, created: false }) });
    }
    const fi = this.startPart(st, m, { type: 'text', text: '' });
    await this.streamInto(st, m, fi, 'text', decision === 'deny' ? 'Understood, I left the file unchanged.' : 'Done. The change is in place.', signal);
    this.finishMessage(st, m, 'stop');
  }

  /**
   * `desktop_activity`: `desktopLog` when a test set one, otherwise a few calls in the first two
   * listed sessions (Notepad done, the whole screen refused, Paint stopped by the hotkey, a terminal
   * taken over), newest first.
   */
  desktopActivity(): DesktopActivityEntry[] {
    if (this.desktopLog) return clone(this.desktopLog);
    const ids = [...this.world.sessions.values()]
      .map((st) => st.session)
      .filter((s) => !s.parent_id && !isHiddenSession(s))
      .sort((x, y) => y.updated_at - x.updated_at)
      .map((s) => s.id);
    const a = ids[0];
    if (!a) return [];
    const b = ids[1] ?? a;
    const now = Date.now();
    return [
      { session_id: a, app: 'notepad.exe', at: now - 40_000, duration_ms: 2_300, actions: 4, outcome: 'done' },
      { session_id: a, app: null, at: now - 95_000, duration_ms: 120, actions: 0, outcome: 'refused' },
      { session_id: b, app: 'mspaint.exe', at: now - 26 * 60_000, duration_ms: 7_800, actions: 12, outcome: 'stopped' },
      { session_id: b, app: 'WindowsTerminal.exe', at: now - 3 * 3_600_000, duration_ms: 1_400, actions: 2, outcome: 'taken_over' },
    ];
  }

  // ------------------------------------------------------------------ commands

  async handle<C extends Command>(cmd: C): Promise<CommandResults[C['type']]> {
    if (this.opts.latencyMs > 0) await new Promise((r) => setTimeout(r, this.opts.latencyMs));
    return this.dispatch(cmd) as CommandResults[C['type']];
  }

  /** Agents (child sessions with `meta.agent`) below a session, any depth. */
  private agentsBelow(sid: SessionId): SessionId[] {
    const out: SessionId[] = [];
    const stack = [sid];
    while (stack.length) {
      const p = stack.pop()!;
      for (const st of this.world.sessions.values()) {
        const s = st.session;
        const isAgent = !!s.meta && typeof s.meta === 'object' && !Array.isArray(s.meta) && !!(s.meta as Record<string, JsonValue>).agent;
        if (s.parent_id === p && isAgent && s.id !== sid && !out.includes(s.id)) {
          out.push(s.id);
          stack.push(s.id);
        }
      }
    }
    return out;
  }

  /** Stop a session's turn like `abort`: open tool calls aborted, prompts denied, status idle. Returns its queue. */
  private stopTurn(st: MockSessionState): QueuedMessage[] {
    const sid = st.session.id;
    const ctrl = this.turns.get(sid);
    this.turns.delete(sid);
    ctrl?.abort();
    const last = st.messages[st.messages.length - 1];
    if (last && last.role === 'assistant' && last.finish === null) {
      last.parts.forEach((p, i) => {
        if (p.type === 'tool_call' && !['completed', 'error', 'denied', 'aborted'].includes(p.state)) this.updatePart(st, last, i, { ...p, state: 'aborted', ended_at: Date.now() });
      });
      this.finishMessage(st, last, 'aborted');
    }
    for (const r of st.permissions) this.emit({ type: 'permission_resolved', session_id: sid, request_id: r.id, decision: 'deny' });
    st.permissions = [];
    const returned = st.session.queued;
    st.session.queued = [];
    this.setStatus(st, 'idle');
    this.activity(st, 'idle');
    this.upsert(st);
    return returned;
  }

  /** Takes messages out of the context (`discard_messages`; the caller refused a running session). */
  private discard(st: MockSessionState, mid: MessageId, scope: DiscardScope, allowSummaryReset: boolean): DiscardMessagesResult {
    const at = st.messages.findIndex((m) => m.id === mid);
    if (at < 0) throw new ProtocolError({ code: 'not_found', message: `message ${mid} not found` });
    if (st.messages[at]!.discarded) throw new ProtocolError({ code: 'invalid', message: 'this message was already removed' });
    const [from, to] = scope === 'from_here' ? [at, st.messages.length] : turnRange(st.messages, at);
    // `answer`: the model's messages of the turn only; the user's stay.
    const chosen = st.messages.slice(from, to).filter((m) => !m.discarded && (scope !== 'answer' || m.role === 'assistant'));
    if (!chosen.length) throw new ProtocolError({ code: 'invalid', message: 'this turn has no answer to remove' });
    const c = compactionFromMeta(st.session.meta);
    const summaryReset = !!c && chosen.some((m) => m.seq < c.first_kept_seq);
    if (summaryReset && !allowSummaryReset) throw new ProtocolError({ code: 'invalid', message: 'this part of the chat is in the compaction summary' });
    if (summaryReset) delete (st.session.meta as Record<string, unknown>).compaction;
    const removedAt = Date.now();
    for (const m of chosen) {
      m.discarded = true;
      m.removed_at = removedAt;
    }
    const ids = chosen.map((m) => m.id);
    this.emit({ type: 'messages_discarded', session_id: st.session.id, message_ids: ids, removed_at: removedAt });
    this.upsert(st);
    const first = chosen.find((m) => m.role === 'user');
    return {
      message_ids: ids,
      removed_at: removedAt,
      changed_files: filesChangedIn(chosen),
      summary_reset: summaryReset,
      draft: first ? draftOf(first) : null,
      context_tokens: st.session.usage.last_context_tokens,
    };
  }

  /** The session's agents that are running (a rewind waits for them, like the daemon). */
  private runningAgents(sid: SessionId): SessionId[] {
    return this.agentsBelow(sid).filter((id) => {
      const s = this.world.sessions.get(id)?.session;
      return this.turns.has(id) || s?.status === 'running' || s?.status === 'awaiting_permission';
    });
  }

  /** Paths a standing (not undone) rewind of this session put back: they are as they were now. */
  private rewoundPaths(sid: SessionId): Set<string> {
    const out = new Set<string>();
    for (const r of this.rewinds.values()) if (r.sid === sid && !r.undone) for (const f of r.files) out.add(f.path);
    return out;
  }

  /** `preview_file_rewind`: the session's changes from the message on, its agents' since its time; or the undo of a rewind. */
  private filePreview(st: MockSessionState, target: { message_id?: MessageId; rewind_id?: string }): FileRewindPreview {
    if (!!target.message_id === !!target.rewind_id) throw new ProtocolError({ code: 'invalid', message: 'name exactly one of message_id and rewind_id' });
    if (target.rewind_id) {
      const r = this.rewinds.get(target.rewind_id);
      if (!r || r.sid !== st.session.id) throw new ProtocolError({ code: 'not_found', message: `rewind ${target.rewind_id} not found` });
      if (r.undone) throw new ProtocolError({ code: 'invalid', message: 'that rewind was undone already' });
      const files = r.files.map(
        (f): RewindFile => ({
          ...f,
          action: f.size_now == null ? 'delete' : 'restore',
          state: 'ready',
          reason: null,
          diff: f.diff ? reverseDiffs([f.diff], f.display) : null,
          added: f.removed,
          removed: f.added,
          size_now: f.size_after,
          size_after: f.size_now,
          changed_between: false,
          sessions: [st.session.id],
          changes: 1,
        }),
      );
      return { files, commands: [], command_count: 0, agents: 0, truncated: false };
    }
    const at = st.messages.findIndex((m) => m.id === target.message_id);
    if (at < 0) throw new ProtocolError({ code: 'not_found', message: `message ${target.message_id} not found` });
    const since = st.messages[at]!.created_at;
    const own = changesIn(st.messages.slice(at), st.session.cwd);
    const changes = own.changes.map((c) => ({ ...c, sid: st.session.id }));
    const commands = own.commands.map((command) => ({ session_id: st.session.id, command }));
    let agents = 0;
    for (const id of this.agentsBelow(st.session.id)) {
      const a = this.world.sessions.get(id);
      if (!a) continue;
      const theirs = changesIn(
        a.messages.filter((m) => m.created_at >= since),
        a.session.cwd,
      );
      if (theirs.changes.length || theirs.commands.length) agents++;
      changes.push(...theirs.changes.map((c) => ({ ...c, sid: id })));
      commands.push(...theirs.commands.map((command) => ({ session_id: id, command })));
    }
    const rewound = this.rewoundPaths(st.session.id);
    const byPath = new Map<string, typeof changes>();
    for (const c of changes) byPath.set(c.path, [...(byPath.get(c.path) ?? []), c]);
    const files = [...byPath.values()].map((list): RewindFile => {
      const first = list[0]!;
      const binary = BINARY_FILE.test(first.path);
      const diffs = list.flatMap((c) => (c.diff ? [c.diff] : []));
      const diff = binary || !diffs.length ? null : reverseDiffs(diffs, first.display);
      const sides = diff ? diffSides(diff) : { now: binary ? 2048 : 0, after: binary ? 1536 : 0 };
      const stat = diff ? countDiff(diff) : { added: 0, removed: 0 };
      const base = {
        path: first.path,
        display: first.display,
        reason: null,
        diff,
        added: stat.added,
        removed: stat.removed,
        binary,
        size_now: sides.now,
        size_after: first.created ? null : sides.after,
        changed_between: false,
        sessions: [...new Set(list.map((c) => c.sid))],
        changes: list.length,
      };
      if (rewound.has(first.path)) return { ...base, action: 'none', state: 'unchanged', diff: null, added: 0, removed: 0, size_now: base.size_after, size_after: base.size_after };
      if (!binary && !diffs.length) return { ...base, action: 'none', state: 'unavailable', reason: 'its earlier content was not kept' };
      const action = first.created ? 'delete' : 'restore';
      // A formatter ran over it after the agent: the mock's conflict, changed between edits too.
      if (/\.toml$/i.test(first.path)) return { ...base, action, state: 'conflict', reason: "changed since the agent's last change", changed_between: true };
      return { ...base, action, state: 'ready' };
    });
    return { files, commands: commands.slice(0, 20), command_count: commands.length, agents, truncated: false };
  }

  /** `rewind_files`: the preview's plan, with the user's overwrite and skip; recorded in `meta.file_rewinds` for its undo. */
  private rewindFiles(cmd: CommandOf<'rewind_files'>): RewindFilesResult {
    const st = this.state(cmd.session_id);
    this.refuseHistoryChange(st);
    if (this.runningAgents(st.session.id).length) throw new ProtocolError({ code: 'invalid', message: 'an agent of this session is still running; stop it first' });
    if (cmd.conversation && !cmd.message_id) throw new ProtocolError({ code: 'invalid', message: 'the conversation rewinds to a message: name message_id' });
    const preview = this.filePreview(st, cmd);
    // The conversation's refusals come before any file is touched.
    const discarded = cmd.conversation ? this.discard(st, cmd.message_id!, 'from_here', !!cmd.allow_summary_reset) : null;
    const overwrite = new Set(cmd.overwrite ?? []);
    const skip = new Set(cmd.skip ?? []);
    const result: RewindFilesResult = { rewind_id: null, restored: [], deleted: [], kept: [], failed: [], discarded };
    const changed: RewindFile[] = [];
    for (const f of preview.files) {
      if (f.state === 'unchanged') continue;
      const go = (f.state === 'ready' && !skip.has(f.path)) || (f.state === 'conflict' && overwrite.has(f.path));
      if (!go || (f.action !== 'restore' && f.action !== 'delete')) {
        result.kept.push(f.path);
        continue;
      }
      (f.action === 'delete' ? result.deleted : result.restored).push(f.path);
      changed.push(f);
    }
    if (changed.length) {
      const id = mockId('rwd');
      const now = Date.now();
      this.rewinds.set(id, { id, sid: st.session.id, undone: false, files: changed });
      let list: FileRewindRecord[] = [...fileRewindsFromMeta(st.session.meta)];
      if (cmd.rewind_id) {
        const undone = this.rewinds.get(cmd.rewind_id);
        if (undone) undone.undone = true;
        list = list.map((r) => (r.id === cmd.rewind_id ? { ...r, undone_at: now } : r));
      }
      list = [{ id, message_id: cmd.message_id ?? null, undoes: cmd.rewind_id ?? null, at: now, files: changed.length, undone_at: null }, ...list].slice(0, 20);
      // On the wire as Rust writes it: absent rather than null.
      const wire = list.map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)) as unknown as JsonValue);
      const meta: Record<string, JsonValue> = st.session.meta && typeof st.session.meta === 'object' && !Array.isArray(st.session.meta) ? { ...st.session.meta } : {};
      meta[FILE_REWINDS_META_KEY] = wire;
      st.session.meta = meta;
      result.rewind_id = id;
    }
    this.upsert(st);
    return result;
  }

  private dispatch(cmd: Command): unknown {
    const w = this.world;
    if (isMcpCommand(cmd)) return (this.mcp ??= new MockMcp((ev) => this.emit(ev), w.now, (name, mime, text, source) => {
      const bytes = new TextEncoder().encode(text);
      const meta: AttachmentMeta = { id: mockId('att'), name, mime, size: bytes.byteLength, sha256: '', kind: { type: 'text' }, source_path: source };
      w.attachments.set(meta.id, { meta, bytes: () => bytes });
      return meta;
    })).handle(cmd);
    if (isTerminalCommand(cmd)) return this.terminals.handle(cmd);
    if (isMemoryCommand(cmd)) return this.memory.handle(cmd);
    if (isAgentTypeCommand(cmd)) return this.agentTypes.handle(cmd);
    switch (cmd.type) {
      case 'hello':
        return {
          protocol_version: 1,
          daemon_version: this.version,
          pid: this.pid,
          features: [FEATURE_CLIENT_MSG_ID],
          build: this.build,
          ...(this.appContainer ? { app_container: this.appContainer } : {}),
        };
      case 'list_sessions':
        return [...w.sessions.values()].map((s) => clone(s.session));
      case 'create_session': {
        const session = mkSession(
          {
            id: mockId('ses'),
            title: cmd.title ?? 'New session',
            cwd: cmd.cwd,
            model: cmd.model ?? w.config.default_model,
            effort: cmd.effort ?? w.config.default_effort,
            permission_mode: cmd.permission_mode ?? w.config.permission_mode,
            created_at: Date.now(),
          },
          Date.now(),
        );
        if (w.config.agent_models?.length) session.meta = { ...(session.meta as object), agent_options: { worktrees: false, manager: false, models: [...w.config.agent_models] } };
        w.sessions.set(session.id, { session, messages: [], permissions: [] });
        this.emit({ type: 'session_upserted', session: clone(session) });
        return clone(session);
      }
      case 'get_session': {
        const st = this.state(cmd.session_id);
        return clone({ session: st.session, messages: st.messages, pending_permissions: st.permissions });
      }
      case 'delete_session': {
        this.state(cmd.session_id);
        // Like the daemon: deleting a parent deletes its agents (after the parent).
        const gone = [cmd.session_id, ...this.agentsBelow(cmd.session_id)];
        for (const sid of gone) {
          this.turns.get(sid)?.abort();
          this.turns.delete(sid);
          w.sessions.delete(sid);
          this.subscribed.delete(sid);
          this.emit({ type: 'session_deleted', session_id: sid });
        }
        return {};
      }
      case 'archive_session': {
        const tree = [cmd.session_id, ...this.agentsBelow(cmd.session_id)];
        const states = tree.map((sid) => this.state(sid));
        if (states.some((st) => st.session.status === 'running' || st.session.status === 'awaiting_permission')) {
          throw new ProtocolError({ code: 'invalid', message: 'the session or one of its agents is running; stop it first' });
        }
        const at = cmd.archived ? Date.now() : null;
        for (const st of states) {
          st.session.archived_at = at;
          this.upsert(st);
        }
        return {};
      }
      case 'rename_session': {
        const st = this.state(cmd.session_id);
        st.session.title = cmd.title;
        this.upsert(st);
        return {};
      }
      case 'subscribe':
        this.state(cmd.session_id);
        this.subscribed.add(cmd.session_id);
        return {};
      case 'unsubscribe':
        this.subscribed.delete(cmd.session_id);
        return {};
      case 'send_message': {
        const st = this.state(cmd.session_id);
        const delivery = cmd.delivery ?? 'queue';
        const cid = cmd.client_msg_id ?? null;
        // Like the daemon: a re-send of a client id the session has (queued or in the history) adds nothing.
        if (cid) {
          const q = st.session.queued.find((x) => x.client_msg_id === cid);
          if (q) return { message_id: q.id, queued: true, duplicate: true };
          const u = [...st.messages].reverse().find((m) => m.role === 'user' && m.client_msg_id === cid);
          if (u) return { message_id: u.id, queued: false, duplicate: true };
        }
        // Like the daemon: the user acting, at once, also when the message has to wait.
        if ((cmd.origin ?? 'user') === 'user') st.session.last_user_at = Date.now();
        const busy = this.turns.has(cmd.session_id);
        if (busy && delivery === 'queue') {
          const q: QueuedMessage = { id: mockId('msg'), text: cmd.text, attachments: cmd.attachments ?? [], delivery, origin: cmd.origin ?? 'user', created_at: Date.now(), client_msg_id: cid };
          st.session.queued.push(q);
          this.upsert(st);
          return { message_id: q.id, queued: true };
        }
        if (busy && delivery === 'interrupt') this.turns.get(cmd.session_id)?.abort();
        const parts: Part[] = (cmd.attachments ?? []).flatMap((id) => {
          const a = w.attachments.get(id);
          return a ? [{ type: 'attachment' as const, attachment: clone(a.meta) }] : [];
        });
        parts.push({ type: 'text', text: cmd.text });
        const m = this.startMessage(st, 'user', parts, cmd.origin ?? 'user', cid);
        if (isHiddenSession(st.session)) void this.runTurn(cmd.session_id, (s, sig) => this.helperTurn(s, cmd.text, sig));
        else if (!busy || delivery === 'interrupt') void this.runTurn(cmd.session_id, (s, sig) => this.genericTurn(s, cmd.text, sig));
        return { message_id: m.id, queued: false };
      }
      case 'abort': {
        const st = this.state(cmd.session_id);
        // Stop on a parent stops its running agents too (one kill switch); their queues are dropped.
        // With `keep_agents` only this session stops.
        for (const sid of cmd.keep_agents ? [] : this.agentsBelow(cmd.session_id)) {
          const a = w.sessions.get(sid);
          if (a && (a.session.status === 'running' || a.session.status === 'awaiting_permission')) this.stopTurn(a);
        }
        return { returned_queue: clone(this.stopTurn(st)) } satisfies AbortResult;
      }
      case 'respond_permission': {
        for (const st of w.sessions.values()) {
          const req = st.permissions.find((r) => r.id === cmd.request_id);
          if (!req) continue;
          st.permissions = st.permissions.filter((r) => r.id !== req.id);
          this.emit({ type: 'permission_resolved', session_id: st.session.id, request_id: req.id, decision: cmd.decision });
          if (cmd.decision === 'allow_always' && req.pattern) {
            const rules = w.allowRules.get(st.session.id) ?? [];
            // A broader choice the request offered (an MCP server's every tool), else its own pattern.
            const wide = req.always_options?.find((o) => o.pattern === cmd.pattern);
            rules.push({ id: mockId('rule'), tool: wide ? wide.pattern : req.tool, pattern: wide ? '*' : req.pattern, created_at: Date.now() });
            w.allowRules.set(st.session.id, rules);
          }
          const waiter = this.permissionWaiters.get(req.id);
          if (waiter) {
            this.permissionWaiters.delete(req.id);
            waiter({ decision: cmd.decision, note: cmd.note ?? null });
          } else {
            // A fixture request with no running script: settle the tool call and the session.
            void this.settleFixturePermission(st, req, cmd.decision, cmd.note ?? null);
          }
          return {};
        }
        throw new ProtocolError({ code: 'not_found', message: `permission request not found: ${cmd.request_id}` });
      }
      case 'set_model': {
        const st = this.state(cmd.session_id);
        st.session.model = cmd.model;
        if (cmd.effort) st.session.effort = cmd.effort;
        this.upsert(st);
        return {};
      }
      case 'set_permission_mode': {
        const st = this.state(cmd.session_id);
        st.session.permission_mode = cmd.mode;
        this.upsert(st);
        return {};
      }
      case 'list_models':
      case 'refresh_models':
        return clone(w.models);
      case 'scrub_store':
      case 'shutdown':
        return {};
      case 'list_files': {
        const cwd = cmd.session_id ? w.sessions.get(cmd.session_id)?.session.cwd : cmd.cwd;
        const all = (cwd && w.files.get(cwd)) || w.files.values().next().value || [];
        const q = cmd.query.toLowerCase();
        const files = q ? all.filter((f) => subsequence(f.path.toLowerCase(), q)).sort((a, b) => score(b.path, q) - score(a.path, q)) : all;
        return { files: clone(files.slice(0, cmd.limit ?? 50)), truncated: files.length > (cmd.limit ?? 50) };
      }
      case 'get_config':
        return { config: clone(w.config) };
      case 'update_config': {
        // Built from settings a hand edit has changed since: refused, so it never writes over them.
        if (cmd.base_revision != null && cmd.base_revision !== (w.config.revision ?? 0))
          throw new ProtocolError({ code: 'stale', message: 'the settings changed since this change was made; read them again and retry' });
        // The daemon's allowlist (crates/codado-daemon/src/settings.rs `check_patch`).
        const p = cmd.patch as Record<string, unknown>;
        const allowed = new Set(['ui', 'default_model', 'default_effort', 'permission_mode', 'resume_on_start', 'quick_reply', 'providers', 'search', 'desktop', 'browser', 'safety', 'lsp', 'memory', 'agent_models']);
        for (const k of Object.keys(p)) if (!allowed.has(k)) throw new ProtocolError({ code: 'forbidden_field', message: `${k} cannot be changed from a client; edit config.toml by hand` });
        checkDesktopPatch(p.desktop);
        checkBrowserPatch(p.browser);
        for (const f of Object.keys((p.lsp ?? {}) as Record<string, unknown>))
          if (!['enabled', 'warnings', 'trusted_dirs'].includes(f)) throw new ProtocolError({ code: 'forbidden_field', message: `lsp.${f} cannot be changed from a client` });
        for (const [id, entry] of Object.entries((p.providers ?? {}) as Record<string, Record<string, unknown> | null>)) {
          if (!w.config.providers[id]) throw new ProtocolError({ code: 'forbidden_field', message: `provider ${id} is not configured` });
          for (const f of Object.keys(entry ?? {}))
            if (!['model_filter', 'curate_models', 'discover_models', 'context_sizes'].includes(f)) throw new ProtocolError({ code: 'forbidden_field', message: `providers.${id}.${f} cannot be changed from a client` });
        }
        if (typeof p.default_model === 'string' && !w.config.providers[p.default_model.split('/')[0]!]) throw new ProtocolError({ code: 'invalid', message: 'default_model must name a configured provider' });
        w.config = mergePatch(clone(w.config) as unknown as JsonValue, cmd.patch as unknown as JsonValue, DEFAULT_CONFIG_FIELDS as unknown as JsonValue) as unknown as ConfigView;
        w.config.revision = (w.config.revision ?? 0) + 1;
        for (const [id, entry] of Object.entries((p.providers ?? {}) as Record<string, { context_sizes?: Record<string, number | null> } | null>))
          for (const [model, size] of Object.entries(entry?.context_sizes ?? {})) {
            const m = w.models.find((x) => x.provider === id && x.id === model);
            if (m?.context_source) Object.assign(m, { context_window: size ?? 131_072, context_source: size ? 'user' : 'assumed' });
            this.emit({ type: 'models_updated', count: w.models.length });
          }
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { config: clone(w.config) };
      }
      case 'dismiss_config_notice': {
        const notices = w.config.notices ?? [];
        if (!notices.some((n) => n.id === cmd.id)) throw new ProtocolError({ code: 'not_found', message: `there is no notice \`${cmd.id}\`` });
        w.config.notices = notices.filter((n) => n.id !== cmd.id);
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { config: clone(w.config) };
      }
      case 'set_api_key': {
        const prov = w.config.providers[cmd.provider];
        if (!prov) throw new ProtocolError({ code: 'provider_not_found', message: `unknown provider ${cmd.provider}` });
        if (cmd.key !== null && !/^[\x21-\x7e]{8,512}$/.test(cmd.key)) throw new ProtocolError({ code: 'invalid', message: 'keys are 8–512 printable characters without spaces' });
        prov.has_api_key = cmd.key !== null;
        prov.api_key_hint = cmd.key ? `…${cmd.key.slice(-4)}` : null;
        const status = w.providers.find((x) => x.id === cmd.provider);
        if (status) {
          status.has_api_key = prov.has_api_key;
          status.connected = prov.has_api_key ? true : null;
          status.last_error = null;
          this.emit({ type: 'provider_status', status: clone(status) });
        }
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { provider: cmd.provider, has_api_key: prov.has_api_key, api_key_hint: prov.api_key_hint };
      }
      case 'test_provider': {
        const s = w.providers.find((x) => x.id === cmd.provider);
        if (!s) throw new ProtocolError({ code: 'provider_not_found', message: `unknown provider ${cmd.provider}` });
        if (!s.has_api_key) return { ok: false, latency_ms: null, models: null, error: 'no API key: set one in Settings › Providers' };
        return s.last_error?.code === '401' ? { ok: false, latency_ms: null, models: null, error: '401: key rejected' } : { ok: true, latency_ms: s.latency_ms ?? 200, models: s.models, error: null };
      }
      case 'list_search_engines':
        return { engines: mockSearchEngines(w.config, this.searchKeys) };
      case 'lsp_status':
        return mockLspStatus(w.config);
      case 'desktop_activity':
        return { entries: this.desktopActivity() };
      case 'set_search_key': {
        const known = mockSearchEngines(w.config, this.searchKeys).find((e) => e.id === cmd.engine);
        if (!known) throw new ProtocolError({ code: 'invalid', message: `\`${cmd.engine}\` is not a search engine` });
        if (cmd.engine === 'deepseek') throw new ProtocolError({ code: 'invalid', message: "DeepSeek search uses the DeepSeek provider's key; set it under Providers" });
        if (!known.takes_key) throw new ProtocolError({ code: 'invalid', message: `${known.label} does not use a key` });
        if (cmd.key !== null && !/^[\x21-\x7e]{8,512}$/.test(cmd.key)) throw new ProtocolError({ code: 'invalid', message: 'keys are 8–512 printable characters without spaces' });
        if (cmd.key) this.searchKeys.set(cmd.engine, cmd.key);
        else this.searchKeys.delete(cmd.engine);
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { engine: cmd.engine, has_api_key: cmd.key !== null, api_key_hint: cmd.key ? `…${cmd.key.slice(-4)}` : null };
      }
      case 'test_search_engine': {
        const e = mockSearchEngines(w.config, this.searchKeys).find((x) => x.id === cmd.engine);
        if (!e) throw new ProtocolError({ code: 'invalid', message: `\`${cmd.engine}\` is not a search engine` });
        if (e.needs_key && !e.has_api_key) return { ok: false, latency_ms: null, results: null, error: `${e.label} has no API key yet.` };
        return this.searchKeys.get(cmd.engine)?.startsWith('bad') ? { ok: false, latency_ms: null, results: null, error: `${e.label} rejected its API key.` } : { ok: true, latency_ms: 412, results: 10, error: null };
      }
      case 'browser_status':
        return mockBrowserStatus(this.browser);
      case 'install_browser': {
        const b = this.browser;
        if (!b.canInstall) throw new ProtocolError({ code: 'invalid', message: 'no Chrome for Testing build for this platform' });
        return this.sleep(b.installMs).then(() => {
          b.installed ??= { name: 'Chrome for Testing', path: 'C:\\Users\\alice\\AppData\\Local\\codado\\browser\\chrome-win64\\chrome.exe', source: 'codado' };
          return mockBrowserStatus(b);
        });
      }
      case 'clear_browser_profile':
        this.browser.running = false;
        this.browser.profileBytes = 0;
        return mockBrowserStatus(this.browser);
      case 'set_solver_key': {
        const s = MOCK_SOLVERS.find((x) => x.id === cmd.service);
        if (!s) throw new ProtocolError({ code: 'invalid', message: `\`${String(cmd.service)}\` is not a captcha-solving service` });
        if (cmd.key != null && !/^[\x21-\x7e]{8,512}$/.test(cmd.key)) throw new ProtocolError({ code: 'invalid', message: 'keys are 8–512 printable characters without spaces' });
        if (cmd.key) this.browser.keys.set(s.id, cmd.key);
        else this.browser.keys.delete(s.id);
        return { service: s.id, has_api_key: !!cmd.key, api_key_hint: cmd.key ? `…${cmd.key.slice(-4)}` : null };
      }
      case 'test_solver': {
        const s = MOCK_SOLVERS.find((x) => x.id === cmd.service);
        if (!s) throw new ProtocolError({ code: 'invalid', message: `\`${String(cmd.service)}\` is not a captcha-solving service` });
        const key = this.browser.keys.get(s.id);
        if (!key) return { ok: false, balance_usd: null, error: `${s.label} has no API key yet.` };
        return key.startsWith('bad') ? { ok: false, balance_usd: null, error: `${s.label} rejected its API key (ERROR_KEY_DOES_NOT_EXIST).` } : { ok: true, balance_usd: 4.12, error: null };
      }
      case 'set_browser_login': {
        const name = typeof cmd.name === 'string' ? cmd.name.trim() : '';
        const site = mockSite(typeof cmd.site === 'string' ? cmd.site : '');
        if (!name) throw new ProtocolError({ code: 'invalid', message: 'a saved login needs a name' });
        if (!site) throw new ProtocolError({ code: 'invalid', message: 'a saved login needs a site, such as github.com' });
        const at = this.browser.logins.findIndex((l) => l.name === name);
        const before = at >= 0 ? this.browser.logins[at]! : null;
        const password = cmd.password ?? before?.password;
        if (!password) throw new ProtocolError({ code: 'invalid', message: 'a new login needs a password' });
        const login = { name, site, username: typeof cmd.username === 'string' ? cmd.username : '', created_at: before?.created_at ?? Date.now(), generated: cmd.password == null && !!before?.generated, password };
        if (at >= 0) this.browser.logins[at] = login;
        else this.browser.logins.push(login);
        return { logins: mockLogins(this.browser) };
      }
      case 'remove_browser_login': {
        const at = this.browser.logins.findIndex((l) => l.name === cmd.name);
        if (at < 0) throw new ProtocolError({ code: 'not_found', message: `no saved login named ${String(cmd.name)}` });
        this.browser.logins.splice(at, 1);
        return { logins: mockLogins(this.browser) };
      }
      case 'reveal_browser_login': {
        const l = this.browser.logins.find((x) => x.name === cmd.name);
        if (!l) throw new ProtocolError({ code: 'not_found', message: `no saved login named ${String(cmd.name)}` });
        return { name: l.name, username: l.username, password: l.password };
      }
      case 'browser_client':
        this.view.dock = cmd.dock ?? false;
        return {};
      case 'browser_view': {
        const sid = cmd.session_id ?? null;
        const state = this.browserViewState(sid);
        if (!sid) {
          this.view.viewing = null;
          this.view.pendingFrame = false;
          return state;
        }
        const before = this.view.viewing;
        this.view.viewing = { session: sid, tab: cmd.tab ?? null, width: cmd.width ?? null, height: cmd.height ?? null, scale: cmd.scale ?? null };
        if (!before || before.session !== sid) this.view.acked = this.view.frame; // a new view: nothing in flight
        const viewed = this.browserViewState(sid);
        // After the answer, like the daemon's screencast.
        this.defer(() => this.sendBrowserFrame());
        return viewed;
      }
      case 'browser_view_ack':
        this.view.acked = Math.max(this.view.acked, cmd.frame);
        this.pumpFrame();
        return {};
      case 'browser_input':
        this.browserInput(cmd.session_id, cmd.tab ?? null, cmd.input);
        return {};
      case 'browser_window': {
        this.view.windows.push({ session: cmd.session_id, popped: cmd.popped });
        const cur = this.view.sessions.get(cmd.session_id);
        if (cur) cur.popped = cmd.popped;
        const state = this.browserViewState(cmd.session_id);
        this.viewChanged(cmd.session_id);
        return state;
      }
      case 'search_sessions': {
        const q = cmd.query.toLowerCase();
        const results = [];
        for (const st of w.sessions.values()) {
          let snippet = '';
          let at = -1;
          let messageId: string | null = null;
          if (st.session.title.toLowerCase().includes(q)) {
            snippet = st.session.title;
            at = snippet.toLowerCase().indexOf(q);
          } else {
            for (const m of st.messages) {
              for (const p of m.parts) {
                if (p.type !== 'text' && p.type !== 'reasoning') continue;
                const i = p.text.toLowerCase().indexOf(q);
                if (i >= 0) {
                  const from = Math.max(0, i - 40);
                  snippet = (from > 0 ? '…' : '') + p.text.slice(from, i + q.length + 60) + '…';
                  at = i - from + (from > 0 ? 1 : 0);
                  messageId = m.id;
                  break;
                }
              }
              if (at >= 0) break;
            }
          }
          if (at >= 0) {
            // Like the daemon: highlight ranges count Unicode scalar values, not UTF-16 units.
            const start = Array.from(snippet.slice(0, at)).length;
            const len = Array.from(snippet.slice(at, at + q.length)).length;
            results.push({ session_id: st.session.id, title: st.session.title, snippet, highlights: [[start, start + len]] as Array<[number, number]>, message_id: messageId, updated_at: st.session.updated_at });
          }
        }
        return { results: results.slice(0, cmd.limit ?? 30) };
      }
      case 'usage_summary':
        return clone(w.usage);
      case 'list_providers':
        return { providers: clone(w.providers) };
      case 'list_provider_presets':
        return { presets: clone(MOCK_PRESETS) };
      case 'add_provider': {
        if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(cmd.id)) throw new ProtocolError({ code: 'invalid', message: 'provider names are 1 to 32 characters of a-z, 0-9 and -' });
        if (w.config.providers[cmd.id]) throw new ProtocolError({ code: 'invalid', message: `a provider \`${cmd.id}\` exists already; pick another name` });
        const preset = cmd.preset ? MOCK_PRESETS.find((p) => p.id === cmd.preset) : undefined;
        if (cmd.preset && !preset) throw new ProtocolError({ code: 'invalid', message: `unknown preset \`${cmd.preset}\`` });
        const base = cmd.base_url ?? preset?.base_url ?? null;
        if (!base) throw new ProtocolError({ code: 'invalid', message: 'a base URL is needed (or a preset)' });
        if (cmd.api_key !== null && !/^[!-~]{8,512}$/.test(cmd.api_key)) throw new ProtocolError({ code: 'invalid', message: 'keys are 8–512 printable characters without spaces' });
        // Mock rule: a key containing "bad" is rejected by the "provider"; keyless cloud presets fail.
        const fails = (cmd.api_key ?? '').includes('bad') ? '401: key rejected' : preset?.requires_key && !cmd.api_key ? `no API key: paste one, or set ${preset.api_key_env}` : null;
        const test = fails ? { ok: false, latency_ms: null, models: null, error: fails } : { ok: true, latency_ms: 240, models: 6, error: null };
        if (fails && !cmd.force) return { provider: cmd.id, added: false, test };
        w.config.providers[cmd.id] = {
          profile: 'openai_compat',
          preset: preset?.id ?? null,
          base_url: base,
          api_key_env: cmd.api_key ? (preset?.api_key_env ?? `${cmd.id.toUpperCase().replace(/[^A-Z0-9]/g, '_')}_API_KEY`) : null,
          headers: {},
          max_retries: 5,
          connect_timeout_secs: 15,
          idle_timeout_secs: 300,
          models: [],
          discover_models: true,
          model_filter: [],
          curate_models: true,
          max_concurrent: null,
          requests_per_minute: null,
          has_api_key: cmd.api_key !== null,
          api_key_hint: cmd.api_key ? `…${cmd.api_key.slice(-4)}` : null,
        };
        const status = { id: cmd.id, profile: 'openai_compat', has_api_key: cmd.api_key !== null, connected: test.ok ? true : null, latency_ms: test.latency_ms, rate_limited_until: null, last_error: null, models: test.models ?? 0 };
        w.providers.push(status);
        this.emit({ type: 'provider_status', status: clone(status) });
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { provider: cmd.id, added: true, test };
      }
      case 'update_provider': {
        const prov = w.config.providers[cmd.id];
        if (!prov) throw new ProtocolError({ code: 'provider_not_found', message: `unknown provider ${cmd.id}` });
        if (cmd.api_key != null && !/^[!-~]{8,512}$/.test(cmd.api_key)) throw new ProtocolError({ code: 'invalid', message: 'keys are 8–512 printable characters without spaces' });
        const base = cmd.base_url?.trim().replace(/\/+$/, '') || prov.base_url;
        // Like the daemon: another origin keeps neither the key nor the header values it had.
        const origin = (u: string) => {
          try {
            return new URL(u).origin;
          } catch {
            return u;
          }
        };
        const moved = base !== prov.base_url && origin(base) !== origin(prov.base_url);
        const headers: Record<string, string> = moved ? {} : { ...prov.headers };
        for (const [k, v] of Object.entries(cmd.headers ?? {})) {
          for (const h of Object.keys(headers)) if (h.toLowerCase() === k.toLowerCase()) delete headers[h];
          if (v !== null) headers[k] = '<redacted>';
        }
        const connection = base !== prov.base_url || JSON.stringify(headers) !== JSON.stringify(prov.headers) || cmd.api_key != null;
        // Mock rule (as add_provider): a key containing "bad", or an address on port 9, fails the test.
        const fails = (cmd.api_key ?? '').includes('bad') ? '401: key rejected' : /:9\//.test(`${base}/`) ? 'error sending request: connection refused' : null;
        const test = !connection ? null : fails ? { ok: false, latency_ms: null, models: null, error: fails } : { ok: true, latency_ms: 180, models: 6, error: null };
        if (test && !test.ok && !cmd.force) return { provider: cmd.id, updated: false, test, key_cleared: false };
        const hadKey = prov.has_api_key;
        const hasKey = cmd.api_key != null || (!moved && hadKey);
        w.config.providers[cmd.id] = {
          ...prov,
          base_url: base,
          headers,
          model_filter: cmd.model_filter ?? prov.model_filter,
          curate_models: cmd.curate_models ?? prov.curate_models,
          discover_models: cmd.discover_models ?? prov.discover_models,
          max_concurrent: (cmd.max_concurrent ?? prov.max_concurrent) || null,
          requests_per_minute: (cmd.requests_per_minute ?? prov.requests_per_minute) || null,
          api_key_env: moved ? `${cmd.id.toUpperCase().replace(/[^A-Z0-9]/g, '_')}_API_KEY_2` : prov.api_key_env,
          has_api_key: hasKey,
          api_key_hint: cmd.api_key ? `…${cmd.api_key.slice(-4)}` : hasKey ? prov.api_key_hint : null,
        };
        const status = w.providers.find((x) => x.id === cmd.id);
        if (status && connection) {
          Object.assign(status, { has_api_key: hasKey, connected: test?.ok ? true : null, last_error: null, latency_ms: test?.latency_ms ?? null });
          this.emit({ type: 'provider_status', status: clone(status) });
        }
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return { provider: cmd.id, updated: true, test, key_cleared: moved && hadKey && cmd.api_key == null };
      }
      case 'remove_provider': {
        if (!w.config.providers[cmd.id]) throw new ProtocolError({ code: 'provider_not_found', message: `unknown provider ${cmd.id}` });
        if (w.config.default_model.split('/')[0] === cmd.id) throw new ProtocolError({ code: 'invalid', message: `\`${cmd.id}\` serves the default model; choose another default model first` });
        delete w.config.providers[cmd.id];
        w.providers = w.providers.filter((p) => p.id !== cmd.id);
        this.emit({ type: 'config_updated', config: clone(w.config) });
        return {};
      }
      case 'get_workspace_info':
        return clone(w.workspaces.get(cmd.cwd) ?? { cwd: cmd.cwd, is_git: false, branch: null, dirty_count: 0, ahead: 0, behind: 0, remote_host: null, dirty_known: false, upstream: null });
      case 'list_allow_rules':
        return { rules: clone(w.allowRules.get(cmd.session_id) ?? []) };
      case 'remove_allow_rule': {
        const rules = w.allowRules.get(cmd.session_id) ?? [];
        if (!rules.some((r) => r.id === cmd.rule_id)) throw new ProtocolError({ code: 'not_found', message: `allow rule not found: ${cmd.rule_id}` });
        w.allowRules.set(cmd.session_id, rules.filter((r) => r.id !== cmd.rule_id));
        return {};
      }
      case 'list_jobs':
        return { jobs: clone(w.jobs.filter((j) => !cmd.session_id || j.session_id === cmd.session_id)) };
      case 'update_queued': {
        const st = this.state(cmd.session_id);
        const q = st.session.queued.find((x) => x.id === cmd.message_id);
        if (!q) throw new ProtocolError({ code: 'not_found', message: 'queued message not found' });
        q.text = cmd.text;
        this.upsert(st);
        return {};
      }
      case 'remove_queued': {
        const st = this.state(cmd.session_id);
        if (!st.session.queued.some((x) => x.id === cmd.message_id)) throw new ProtocolError({ code: 'not_found', message: 'queued message not found (delivered or removed)' });
        st.session.queued = st.session.queued.filter((x) => x.id !== cmd.message_id);
        this.upsert(st);
        return {};
      }
      case 'promote_queued': {
        const st = this.state(cmd.session_id);
        const q = st.session.queued.find((x) => x.id === cmd.message_id);
        if (!q) throw new ProtocolError({ code: 'not_found', message: 'queued message not found' });
        st.session.queued = st.session.queued.filter((x) => x.id !== cmd.message_id);
        this.upsert(st);
        this.startMessage(st, 'user', [{ type: 'text', text: q.text }], q.origin, q.client_msg_id ?? null);
        return {};
      }
      case 'retry_turn': {
        // Mirrors turn::retry_plan: walking back from the end (skipping discarded messages), failed
        // answers (error, aborted, never finished) are discarded (kept, flagged) until the first kept
        // message; the retry runs when that one still needs a reply: the user message itself (the
        // turn failed before any answer) or an answer with tool calls the model has not seen.
        const st = this.state(cmd.session_id);
        if (this.turns.has(cmd.session_id)) throw new ProtocolError({ code: 'invalid', message: 'a turn is running; stop it before retrying' });
        let lastUser = -1;
        for (let i = st.messages.length - 1; i >= 0; i--) {
          if (st.messages[i]!.role === 'user' && !st.messages[i]!.discarded) {
            lastUser = i;
            break;
          }
        }
        if (lastUser < 0) throw new ProtocolError({ code: 'invalid', message: 'nothing to retry: the session has no message yet' });
        const failed: Message[] = [];
        let kept = st.messages[lastUser]!;
        for (let i = st.messages.length - 1; i > lastUser; i--) {
          const m = st.messages[i]!;
          if (m.discarded) continue;
          if (m.role === 'assistant' && (m.finish === 'error' || m.finish === 'aborted' || m.finish === null)) {
            failed.unshift(m);
            continue;
          }
          kept = m;
          break;
        }
        // (The daemon checks for tool-call parts; its tool steps end with `tool_calls`. This mock puts
        // a whole turn in one message, so only the finish reason tells unseen tool results here.)
        const needsReply = kept.role === 'user' || kept.finish === 'tool_calls';
        if (!needsReply) throw new ProtocolError({ code: 'invalid', message: 'nothing to retry: the last turn completed' });
        for (const m of failed) m.discarded = true;
        if (failed.length) this.emit({ type: 'messages_discarded', session_id: st.session.id, message_ids: failed.map((m) => m.id) });
        const user = st.messages[lastUser]!;
        const text = user.parts.map((p) => (p.type === 'text' ? p.text : '')).join('');
        void this.runTurn(cmd.session_id, (s, sig) => this.genericTurn(s, text, sig));
        return {};
      }
      case 'kill_job': {
        const j = w.jobs.find((x) => x.job_id === cmd.job_id);
        if (!j) throw new ProtocolError({ code: 'not_found', message: `job not found: ${cmd.job_id}` });
        if (j.status !== 'running') return { job: clone(j) };
        j.status = 'exited';
        j.exit_code = null;
        j.ended_at = Date.now();
        this.emit({ type: 'job_exited', job: clone(j) });
        return { job: clone(j) };
      }
      // The watchguard: stored and announced like the daemon does; the mock never checks.
      case 'set_watch': {
        const st = this.state(cmd.session_id);
        const objective = cmd.objective.trim();
        if (!objective) throw new ProtocolError({ code: 'invalid', message: 'invalid request: the objective must not be empty' });
        const old = watchFromMeta(st.session.meta);
        const settings = { ...defaultWatchSettings(), ...cmd.settings };
        const now = Date.now();
        const base: WatchStatus = old && old.objective === objective ? old : { ...WatchStatusSchema.parse({}), id: `wg_${mockId('msg').slice(4)}`, objective, started_at: now };
        const watch: WatchStatus = { ...base, settings, state: settings.enabled ? 'watching' : 'off', stop_reason: null, updated_at: now };
        st.session.meta = withWatch(st.session.meta, watch);
        this.emit({ type: 'watch_status', session_id: st.session.id, watch: clone(watch), notify: false });
        return { watch: clone(watch) };
      }
      case 'clear_watch': {
        const st = this.state(cmd.session_id);
        if (watchFromMeta(st.session.meta)) {
          st.session.meta = withWatch(st.session.meta, null);
          this.emit({ type: 'watch_status', session_id: st.session.id, watch: null, notify: false });
        }
        return {};
      }
      case 'get_watch':
        return { watch: watchFromMeta(this.state(cmd.session_id).session.meta) };
      case 'fork_session': {
        const st = this.state(cmd.session_id);
        const at = st.messages.findIndex((m) => m.id === cmd.message_id);
        if (at < 0) throw new ProtocolError({ code: 'not_found', message: `message ${cmd.message_id} not found` });
        const point = st.messages[at]!;
        const position = cmd.position ?? 'before';
        const end = position === 'before' ? at : at + 1;
        const id = mockId('ses');
        const copied = st.messages
          .slice(0, end)
          .filter((m) => !m.discarded)
          .map((m, seq): Message => ({ ...clone(m), id: mockId('msg'), session_id: id, seq, usage: null, client_msg_id: null }));
        const later = filesChangedIn(st.messages.slice(end).filter((m) => !m.discarded));
        const session = mkSession(
          {
            id,
            title: st.session.title.endsWith(' (fork)') ? st.session.title : `${st.session.title} (fork)`,
            cwd: st.session.cwd,
            model: cmd.model ?? st.session.model,
            effort: cmd.effort ?? st.session.effort,
            permission_mode: st.session.permission_mode,
            parent_id: st.session.id,
            created_at: Date.now(),
            message_count: copied.length,
            last_user_at: Date.now(),
            usage: { ...emptyUsageTotals(), last_context_tokens: st.session.usage.last_context_tokens },
            meta: { fork: { from_session: st.session.id, from_message: point.id, from_seq: point.seq, position, forked_at: Date.now(), changed_files: later } },
          },
          Date.now(),
        );
        w.sessions.set(id, { session, messages: copied, permissions: [] });
        this.emit({ type: 'session_upserted', session: clone(session) });
        return { session: clone(session), draft: position === 'before' ? draftOf(point) : null, changed_files: later, copied_messages: copied.length } satisfies ForkSessionResult;
      }
      case 'discard_messages': {
        const st = this.state(cmd.session_id);
        this.refuseHistoryChange(st);
        return this.discard(st, cmd.message_id, cmd.scope, !!cmd.allow_summary_reset);
      }
      case 'preview_file_rewind':
        return this.filePreview(this.state(cmd.session_id), cmd);
      case 'rewind_files':
        return this.rewindFiles(cmd);
      case 'restore_messages': {
        const st = this.state(cmd.session_id);
        this.refuseHistoryChange(st);
        const chosen = st.messages.filter((m) => cmd.message_ids.includes(m.id));
        if (chosen.some((m) => m.removed_at == null)) throw new ProtocolError({ code: 'invalid', message: 'only messages removed from the context can be restored' });
        for (const m of chosen) {
          m.discarded = false;
          m.removed_at = null;
        }
        this.emit({ type: 'messages_restored', session_id: st.session.id, message_ids: chosen.map((m) => m.id) });
        this.upsert(st);
        return { message_ids: chosen.map((m) => m.id), summary_reset: false, context_tokens: st.session.usage.last_context_tokens } satisfies RestoreMessagesResult;
      }
      case 'erase_messages': {
        const st = this.state(cmd.session_id);
        const chosen = st.messages.filter((m) => cmd.message_ids.includes(m.id));
        if (chosen.some((m) => !m.discarded)) throw new ProtocolError({ code: 'invalid', message: 'remove a message from the context before erasing it' });
        for (const m of chosen) m.parts = [];
        this.emit({ type: 'messages_erased', session_id: st.session.id, message_ids: chosen.map((m) => m.id) });
        return { message_ids: chosen.map((m) => m.id) };
      }
      case 'start_prompt_helper': {
        if (!cmd.draft?.trim()) throw new ProtocolError({ code: 'invalid', message: 'there is nothing to optimize: the draft is empty' });
        const parent = cmd.session_id ? this.state(cmd.session_id) : null;
        const model = cmd.model ?? parent?.session.model ?? w.config.default_model;
        const id = mockId('ses');
        const session = mkSession(
          {
            id,
            title: 'Optimize prompt',
            cwd: parent?.session.cwd ?? cmd.cwd ?? '/mock',
            model,
            parent_id: parent?.session.id ?? null,
            created_at: Date.now(),
            meta: { prompt_helper: { of: parent?.session.id ?? null } },
          },
          Date.now(),
        );
        const st: MockSessionState = { session, messages: [], permissions: [] };
        w.sessions.set(id, st);
        this.emit({ type: 'session_upserted', session: clone(session) });
        this.startMessage(st, 'user', [{ type: 'text', text: `<draft>\n${cmd.draft}\n</draft>` }], 'user', null);
        void this.runTurn(id, (s, sig) => this.helperTurn(s, cmd.draft, sig));
        return { helper_id: id, model, session: clone(st.session) };
      }
      case 'agent_worktree_diff': {
        const st = this.state(cmd.session_id);
        const wt = agentFromMeta(st.session.meta)?.worktree;
        if (!wt) throw new ProtocolError({ code: 'invalid', message: `${cmd.session_id} is not an agent with a git worktree` });
        const done = wt.state === 'merged' || wt.state === 'discarded';
        return {
          worktree: wt,
          commits: done ? 0 : 1,
          files: done ? [] : [{ path: 'src/retry.rs', status: 'modified', additions: 3, deletions: 1, binary: false }],
          uncommitted: 0,
          patch: done ? '' : MOCK_WORKTREE_PATCH,
          truncated: false,
        };
      }
      case 'resolve_agent_worktree': {
        const st = this.state(cmd.session_id);
        const agent = agentFromMeta(st.session.meta);
        const wt = agent?.worktree;
        if (!agent || !wt) throw new ProtocolError({ code: 'invalid', message: `agent ${cmd.session_id} has no git worktree` });
        if (cmd.action !== 'keep' && (st.session.status === 'running' || st.session.status === 'awaiting_permission')) {
          throw new ProtocolError({ code: 'invalid', message: `agent ${cmd.session_id} is still running; wait for it or stop it first` });
        }
        const next = { merge: 'merged', keep: 'kept', discard: 'discarded' } as const;
        const outcome = cmd.action === 'merge' ? (wt.carried ? 'applied' : 'merged') : next[cmd.action];
        const meta = st.session.meta && typeof st.session.meta === 'object' && !Array.isArray(st.session.meta) ? { ...st.session.meta } : {};
        meta.agent = { ...agent, worktree: { ...wt, state: next[cmd.action], resolved_at: Date.now() } } as unknown as JsonValue;
        st.session.meta = meta;
        this.upsert(st);
        const message = { merge: `Merged ${wt.branch} into ${wt.lead_branch ?? 'your checkout'}.`, keep: `Kept branch ${wt.branch}.`, discard: `Discarded branch ${wt.branch}.` }[cmd.action];
        return { outcome, message, conflicts: [], commit: cmd.action === 'merge' && !wt.carried ? 'f00dfeed' : null };
      }
      case 'set_agent_options': {
        const st = this.state(cmd.session_id);
        const prev = agentOptionsFromMeta(st.session.meta);
        const opts = { worktrees: cmd.worktrees ?? prev.worktrees, manager: cmd.manager ?? prev.manager, models: cmd.models ?? prev.models ?? [] };
        const meta = st.session.meta && typeof st.session.meta === 'object' && !Array.isArray(st.session.meta) ? { ...st.session.meta } : {};
        meta.agent_options = opts;
        st.session.meta = meta;
        this.upsert(st);
        return opts;
      }
      case 'get_agent_group': {
        let root = this.state(cmd.session_id).session;
        for (let i = 0; i < 100 && root.parent_id && agentFromMeta(root.meta); i++) {
          const parent = w.sessions.get(root.parent_id);
          if (!parent) break;
          root = parent.session;
        }
        return { root: root.id, board: [], links: [] };
      }
      case 'close_prompt_helper': {
        const st = this.state(cmd.helper_id);
        const of = (st.session.meta as { prompt_helper?: { of?: SessionId | null } } | null)?.prompt_helper?.of;
        const parent = of ? w.sessions.get(of) : undefined;
        if (parent) {
          parent.session.usage = { ...parent.session.usage, cost_usd: parent.session.usage.cost_usd + st.session.usage.cost_usd };
          this.upsert(parent);
        }
        this.turns.get(cmd.helper_id)?.abort();
        this.turns.delete(cmd.helper_id);
        w.sessions.delete(cmd.helper_id);
        this.subscribed.delete(cmd.helper_id);
        this.emit({ type: 'session_deleted', session_id: cmd.helper_id });
        return {};
      }
      case 'compact_session': {
        const st = this.state(cmd.session_id);
        if (this.turns.has(cmd.session_id) || st.session.status === 'running' || st.session.status === 'awaiting_permission') {
          throw new ProtocolError({ code: 'invalid', message: 'a turn is running; stop it before compacting' });
        }
        if (!st.messages.length) {
          throw new ProtocolError({ code: 'invalid', message: 'nothing to compact: the session has no messages yet' });
        }
        const prev = compactionFromMeta(st.session.meta);
        const tokensBefore = Math.max(st.session.usage.last_context_tokens, 24_000);
        const tokensAfter = Math.max(4_000, Math.round(tokensBefore * 0.25));
        const splitIdx = Math.max(0, st.messages.length - 2);
        const firstKeptSeq = st.messages[splitIdx]?.seq ?? 0;
        const messagesCompacted = Math.max(1, st.messages.filter((m) => !m.discarded && m.seq < firstKeptSeq).length);
        const now = Date.now();
        const compaction: CompactionState = {
          first_kept_seq: firstKeptSeq,
          checkpoint: '# Compaction Checkpoint\n## Primary Objective & User Requirements\nContinue the active plan.',
          count: (prev?.count ?? 0) + 1,
          compacted_at: now,
          tokens_before: tokensBefore,
          tokens_after: tokensAfter,
          focus: cmd.focus?.trim() || null,
        };
        const baseMeta: Record<string, JsonValue> =
          st.session.meta && typeof st.session.meta === 'object' && !Array.isArray(st.session.meta) ? { ...st.session.meta } : {};
        baseMeta[COMPACTION_META_KEY] = compaction as unknown as JsonValue;
        st.session.meta = baseMeta;
        st.session.usage = { ...st.session.usage, last_context_tokens: tokensAfter };
        if (st.session.status === 'error') {
          this.setStatus(st, 'idle');
        }
        const context = {
          system: 18_900,
          tools: 0,
          conversation: Math.max(0, tokensAfter - 18_900),
          reasoning: 0,
        };
        this.emit({ type: 'usage_updated', session_id: st.session.id, totals: clone(st.session.usage), context });
        this.upsert(st);
        this.emit({
          type: 'notice',
          session_id: st.session.id,
          level: 'info',
          message: `Session compacted: ${messagesCompacted} messages summarized (${tokensBefore} → ${tokensAfter} tokens).`,
        });
        return {
          session: clone(st.session),
          context,
          tokens_before: tokensBefore,
          tokens_after: tokensAfter,
          messages_compacted: messagesCompacted,
        } satisfies CompactSessionResult;
      }
    }
  }

  private async settleFixturePermission(st: MockSessionState, req: PermissionRequest, decision: PermissionDecision, note: string | null): Promise<void> {
    const m = st.messages.find((x) => x.id === req.message_id);
    const idx = m ? m.parts.findIndex((p) => p.type === 'tool_call' && p.call_id === req.call_id) : -1;
    if (!m || idx < 0) return;
    const call = m.parts[idx] as ToolCallPart;
    if (decision === 'deny') {
      this.updatePart(st, m, idx, { ...call, state: 'denied', ended_at: Date.now(), output: output(note ? `Denied by the user: "${note}"` : 'Denied by the user.', {}, { is_error: true }) });
      this.finishMessage(st, m, 'stop');
      this.setStatus(st, 'idle');
      return;
    }
    const started = Date.now();
    this.setStatus(st, 'running');
    this.updatePart(st, m, idx, { ...call, state: 'running', started_at: started });
    await new Promise((r) => setTimeout(r, 800 / this.opts.speed));
    const out = 'live: 20 sessions · 60 s · p50 first token 410 ms · p99 1.9 s · 0 errors · 3 retries (429) recovered';
    this.updatePart(st, m, idx, { ...call, state: 'completed', started_at: started, ended_at: Date.now(), output: output(out, { exit_code: 0, duration_ms: Date.now() - started }) });
    this.finishMessage(st, m, 'stop');
    this.setStatus(st, 'idle');
  }
}

function subsequence(hay: string, needle: string): boolean {
  let i = 0;
  for (const ch of hay) if (ch === needle[i]) i++;
  return i === needle.length;
}

function score(path: string, q: string): number {
  const base = path.slice(path.lastIndexOf('/') + 1).toLowerCase();
  return (base.includes(q) ? 100 : 0) + (path.toLowerCase().includes(q) ? 10 : 0) - path.length / 100;
}

/** Defaults `update_config` resets a field to when the patch sets it to null (mirrors `Config::default`). */
/** What `list_search_engines` answers, from the same facts the daemon has (codado-tools `engines.rs`). */
const MOCK_ENGINES: ReadonlyArray<Pick<SearchEngineStatus, 'id' | 'label' | 'host' | 'role' | 'needs_key' | 'takes_key' | 'key_var' | 'key_url' | 'price_per_1000' | 'note'>> = [
  { id: 'serper', label: 'Serper', host: 'google.serper.dev', role: 'api', needs_key: true, takes_key: true, key_var: 'SERPER_API_KEY', key_url: 'https://serper.dev/api-key', price_per_1000: 1, note: 'Google results. 2,500 free searches once, no card.' },
  { id: 'deepseek', label: 'DeepSeek', host: 'api.deepseek.com', role: 'api', needs_key: true, takes_key: true, key_var: 'DEEPSEEK_API_KEY', key_url: 'https://platform.deepseek.com/api_keys', price_per_1000: 0.75, note: 'Billed only when results come back.' },
  { id: 'brave', label: 'Brave Search', host: 'api.search.brave.com', role: 'api', needs_key: true, takes_key: true, key_var: 'BRAVE_API_KEY', key_url: 'https://api-dashboard.search.brave.com/app/keys', price_per_1000: 5, note: 'Own index. Monthly free credit; a card is reported to be needed.' },
  { id: 'tavily', label: 'Tavily', host: 'api.tavily.com', role: 'api', needs_key: true, takes_key: true, key_var: 'TAVILY_API_KEY', key_url: 'https://app.tavily.com/home', price_per_1000: 8, note: '1,000 free searches a month, no card.' },
  { id: 'exa', label: 'Exa', host: 'api.exa.ai', role: 'api', needs_key: true, takes_key: true, key_var: 'EXA_API_KEY', key_url: 'https://dashboard.exa.ai/api-keys', price_per_1000: 7, note: 'Semantic search. $10 free credit a month, no card.' },
  { id: 'langsearch', label: 'LangSearch', host: 'api.langsearch.com', role: 'api', needs_key: true, takes_key: true, key_var: 'LANGSEARCH_API_KEY', key_url: 'https://langsearch.com/dashboard', price_per_1000: 0, note: 'Made for AI agents. Free, with a daily allowance; the key is free too.' },
  { id: 'searxng', label: 'SearXNG', host: '', role: 'api', needs_key: false, takes_key: false, key_var: null, key_url: null, price_per_1000: 0, note: 'Your own server. Free.' },
  { id: 'github', label: 'GitHub', host: 'api.github.com', role: 'named_only', needs_key: false, takes_key: true, key_var: 'GITHUB_SEARCH_TOKEN', key_url: 'https://github.com/settings/tokens', price_per_1000: 0, note: 'GitHub issues and pull requests, when the agent asks for them. 10 searches a minute, 30 with a token.' },
  { id: 'codado', label: 'Codado Search', host: 'search.proxycore.io', role: 'backup', needs_key: false, takes_key: false, key_var: null, key_url: null, price_per_1000: 0, note: "Free, no key. Used when the engines above cannot answer. Searches go through codado's own server, which keeps no record of them, to Bing, GitHub, Stack Overflow and others." },
  { id: 'bing', label: 'Bing', host: 'www.bing.com', role: 'last_resort', needs_key: false, takes_key: false, key_var: null, key_url: null, price_per_1000: 0, note: 'No key. Only when nothing else could answer: Bing often answers scripts with unrelated pages.' },
  { id: 'duckduckgo', label: 'DuckDuckGo', host: 'html.duckduckgo.com', role: 'last_resort', needs_key: false, takes_key: false, key_var: null, key_url: null, price_per_1000: 0, note: 'No key. Off by default: it refused every automated request when measured.' },
];

function mockSearchEngines(config: ConfigView, keys: ReadonlyMap<string, string>): SearchEngineStatus[] {
  const search = config.search;
  const order = search?.order ?? [];
  const rank = (id: string) => {
    const i = order.indexOf(id);
    return i < 0 ? order.length + MOCK_ENGINES.findIndex((e) => e.id === id) : i;
  };
  return [...MOCK_ENGINES]
    .sort((a, b) => rank(a.id) - rank(b.id))
    .map((e) => {
      const key = e.id === 'deepseek' ? (config.providers.deepseek?.has_api_key ? (config.providers.deepseek.api_key_hint ?? '…') : null) : (keys.get(e.id) ?? null);
      const enabled = !(search?.disabled ?? []).includes(e.id);
      const url = search?.searxng_url ?? '';
      const state = !enabled ? 'off' : e.id === 'searxng' && !url ? 'needs_url' : e.needs_key && !key ? 'needs_key' : 'ready';
      const host = e.id === 'searxng' && url ? (URL.canParse(url) ? new URL(url).hostname : '') : e.host;
      return { ...e, host, enabled, state, detail: null, resting_until: null, has_api_key: !!key, api_key_hint: key ? `…${key.slice(-4)}` : null };
    });
}

type EventOfView = Extract<Event, { type: 'browser_frame' | 'browser_view_state' }>;

/** One session's browser as the pane sees it. */
export interface MockBrowserViewSession {
  tabs: BrowserViewTab[];
  current: string | null;
  popped: boolean;
  busy: boolean;
  handoff: boolean;
  dialog: BrowserViewDialog | null;
}

/** The browser pane's side of the mock (one connection: the app). */
export interface MockBrowserView {
  /** The connection's `browser_client` claim. */
  dock: boolean;
  /** `[browser] headless`: no windows to pop out (frames still come). */
  headless: boolean;
  sessions: Map<SessionId, MockBrowserViewSession>;
  /** The connection's live view (`browser_view`). */
  viewing: { session: SessionId; tab: string | null; width: number | null; height: number | null; scale: number | null } | null;
  /** The last frame sent, the last one acknowledged, and whether a new picture is due. */
  frame: number;
  acked: number;
  pendingFrame: boolean;
  /** Every `browser_input` and `browser_window`, in order (tests). */
  inputs: Array<{ session: SessionId; tab: string | null; input: BrowserInputEvent }>;
  windows: Array<{ session: SessionId; popped: boolean }>;
}

function base64(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

/** The mock's `browser` tool state: what `browser_status` reports, plus the saved passwords. */
export interface MockBrowserState {
  /** Browsers "installed" on the machine, by preference. */
  found: FoundBrowser[];
  /** Chrome for Testing, once `install_browser` ran. */
  installed: FoundBrowser | null;
  canInstall: boolean;
  running: boolean;
  profileBytes: number;
  spentTodayUsd: number;
  /** Solving-service keys by service id. */
  keys: Map<string, string>;
  logins: Array<BrowserLogin & { password: string }>;
  /** How long `install_browser` takes, in ms (divided by `speed`). */
  installMs: number;
}

function initialBrowserState(): MockBrowserState {
  return {
    found: [{ name: 'Edge', path: 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe', source: 'installed' }],
    installed: null,
    canInstall: true,
    running: false,
    profileBytes: 48_234_496,
    spentTodayUsd: 0.0029,
    keys: new Map(),
    logins: [
      { name: 'github', site: 'github.com', username: 'alice@example.com', created_at: Date.UTC(2026, 11, 2, 9, 30), generated: false, password: 'mock-password-not-real-1' },
      { name: 'tidepool-staging', site: 'tidepool.dev', username: 'alice+agent@example.com', created_at: Date.UTC(2026, 11, 12, 16, 5), generated: true, password: 'Gx7-mock-generated-Qp2' },
    ],
    installMs: 1_200,
  };
}

/** What `browser_status` lists per service (codado-tools `captcha/prices.rs`). */
const MOCK_SOLVERS: ReadonlyArray<Omit<SolverStatus, 'has_api_key' | 'api_key_hint'>> = [
  { id: '2captcha', label: '2Captcha', key_var: 'TWOCAPTCHA_API_KEY', key_url: 'https://2captcha.com/enterpage', note: 'reCAPTCHA $1–2.99, Turnstile $1.45 per 1,000; reports the real cost; refunds failures.' },
  { id: 'capmonster', label: 'CapMonster Cloud', key_var: 'CAPMONSTER_API_KEY', key_url: 'https://capmonster.cloud/', note: 'reCAPTCHA $0.60–0.90, Turnstile $1.30 per 1,000; AI only.' },
];

function mockLogins(b: MockBrowserState): BrowserLogin[] {
  return b.logins.map(({ name, site, username, created_at, generated }) => ({ name, site, username, created_at, generated }));
}

function mockBrowserStatus(b: MockBrowserState): BrowserStatusResult {
  const found = clone(b.installed ? [...b.found, b.installed] : b.found);
  return {
    browser: found[0] ?? null,
    found,
    running: b.running,
    profile_bytes: b.profileBytes,
    can_install: b.canInstall,
    solvers: MOCK_SOLVERS.map((s) => {
      const key = b.keys.get(s.id);
      return { ...s, has_api_key: !!key, api_key_hint: key ? `…${key.slice(-4)}` : null };
    }),
    spent_today_usd: b.spentTodayUsd,
    logins: mockLogins(b),
  };
}

/** `https://www.GitHub.com/login` → `github.com` (the daemon keeps the registrable domain). */
function mockSite(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/^[a-z][a-z0-9+.-]*:\/\//, '')
    .replace(/[/?#:].*$/, '')
    .replace(/^www\./, '');
}

/** The daemon's `[browser]` rules for `update_config` (settings.rs): never `path`, values in range. */
/** `[desktop]` as clients may change it (crates/codado-daemon/src/settings.rs `check_desktop_patch`). */
function checkDesktopPatch(patch: unknown): void {
  if (patch == null) return;
  for (const [f, v] of Object.entries(patch as Record<string, unknown>)) {
    if (!['enabled', 'signal', 'whole_screen', 'allow_apps', 'deny_apps'].includes(f)) throw new ProtocolError({ code: 'forbidden_field', message: `\`desktop.${f}\` cannot be changed from a client; edit config.toml by hand` });
    if (v === null) continue;
    if ((f === 'enabled' || f === 'whole_screen') && typeof v !== 'boolean') throw new ProtocolError({ code: 'invalid', message: `\`desktop.${f}\` is true or false` });
    if (f === 'signal' && v !== 'turn' && v !== 'call') throw new ProtocolError({ code: 'invalid', message: '`desktop.signal` is "turn" or "call"' });
    if (f === 'allow_apps' || f === 'deny_apps') {
      if (!Array.isArray(v)) throw new ProtocolError({ code: 'invalid', message: `\`desktop.${f}\` is a list of app names` });
      if (v.length > 64) throw new ProtocolError({ code: 'invalid', message: `\`desktop.${f}\` holds at most 64 apps` });
      for (const app of v) {
        const name = typeof app === 'string' ? app.trim() : '';
        const plain = !!name && new TextEncoder().encode(name).length <= 64 && !/[/\\:*?\p{Cc}]/u.test(name);
        if (!plain) throw new ProtocolError({ code: 'invalid', message: `\`desktop.${f}\` takes app names like \`notepad\` or \`notepad.exe\` (no paths, no wildcards); ${JSON.stringify(app)} is not one` });
      }
    }
  }
}

function checkBrowserPatch(patch: unknown): void {
  if (patch == null) return;
  for (const [f, v] of Object.entries(patch as Record<string, unknown>)) {
    if (!['enabled', 'headless', 'idle_minutes', 'solver', 'daily_cap_usd', 'insecure'].includes(f)) throw new ProtocolError({ code: 'forbidden_field', message: `browser.${f} cannot be changed from a client` });
    if (v === null) continue;
    if (f === 'idle_minutes' && !(Number.isInteger(v) && (v as number) >= 1 && (v as number) <= 1440)) throw new ProtocolError({ code: 'invalid', message: 'browser.idle_minutes is 1 to 1440' });
    if (f === 'solver' && !['', '2captcha', 'capmonster'].includes(v as string)) throw new ProtocolError({ code: 'invalid', message: 'browser.solver is "", "2captcha" or "capmonster"' });
    if (f === 'daily_cap_usd' && !(typeof v === 'number' && v >= 0 && v <= 100)) throw new ProtocolError({ code: 'invalid', message: 'browser.daily_cap_usd is 0 to 100' });
  }
}

/** What `lsp_status` answers: rust-analyzer found and running in the codado project, the others not installed. */
function mockLspStatus(config: ConfigView): LspStatusResult {
  const lang = (language: string, label: string, server: string, command: string[], install_hint: string, path: string | null = null): LspLanguageStatus => ({
    language,
    label,
    enabled: config.lsp?.servers[language]?.enabled ?? true,
    server,
    command,
    path,
    install_hint,
    servers: [],
  });
  const rust = lang('rust', 'Rust', 'rust-analyzer', ['rust-analyzer'], 'rustup component add rust-analyzer', 'C:\\Users\\alice\\.cargo\\bin\\rust-analyzer.exe');
  rust.servers = [{ root: 'C:\\Users\\alice\\Documents\\codado', state: 'running', pid: 4242, started_at: Date.now() - 600_000, detail: null, open_files: 3 }];
  return {
    enabled: config.lsp?.enabled ?? true,
    languages: [
      rust,
      lang('typescript', 'TypeScript and JavaScript', 'typescript-language-server', ['typescript-language-server', '--stdio'], 'npm install -g typescript-language-server typescript'),
      lang('python', 'Python', 'pyright', ['pyright-langserver', '--stdio'], 'npm install -g pyright (or: pip install basedpyright)'),
      lang('go', 'Go', 'gopls', ['gopls'], 'go install golang.org/x/tools/gopls@latest'),
      lang('c', 'C and C++', 'clangd', ['clangd', '--background-index=false', '--log=error'], 'install clangd (it comes with LLVM)'),
    ],
  };
}

const DEFAULT_CONFIG_FIELDS = {
  default_model: 'deepseek/deepseek-flash',
  default_effort: 'high',
  permission_mode: 'ask_writes',
  resume_on_start: true,
  quick_reply: true,
  agent_models: [],
  ui: { collapse_reasoning: true, fps: 60, mouse: true, inline_images: true, theme: 'dark', font_size: 14, notifications: true },
  search: { mode: 'all', order: ['serper', 'deepseek', 'brave', 'tavily', 'exa', 'searxng'], disabled: ['duckduckgo'], max_results: 8, cache_minutes: 15, searxng_url: '' },
  desktop: { enabled: false, deny_apps: [], allow_apps: [], signal: 'turn', whole_screen: true },
  browser: { enabled: false, headless: false, path: '', idle_minutes: 10, solver: '', daily_cap_usd: 1, insecure: false },
  safety: { download_run: 'ask', install: 'ask', new_dependency: 'note', persistence: 'ask', weakening: 'ask', credentials: 'ask', hidden: 'ask', auto_waits: false, tighten_after_untrusted: true, allow: [] },
};

/** RFC 7396 merge-patch; `null` resets to `defaults` (the daemon rewrites config.toml without the key). */
export function mergePatch(target: JsonValue, patch: JsonValue, defaults: JsonValue = null): JsonValue {
  if (patch === null || typeof patch !== 'object' || Array.isArray(patch)) return patch;
  const out: { [k: string]: JsonValue } = target && typeof target === 'object' && !Array.isArray(target) ? { ...target } : {};
  const defs: { [k: string]: JsonValue } = defaults && typeof defaults === 'object' && !Array.isArray(defaults) ? defaults : {};
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) {
      if (k in defs) out[k] = structuredClone(defs[k]!);
      else delete out[k];
    } else out[k] = mergePatch(out[k] ?? null, v, defs[k] ?? null);
  }
  return out;
}
