/**
 * Agents are child sessions the daemon runs for a parent session (docs/SUBAGENTS_PLAN.md): an
 * ordinary session with `parent_id` set and a daemon-owned `meta.agent`. Their state is the
 * session's own `status`, their activity its `session_activity`. Pure helpers shared by the
 * sidebar nesting, the agents strip, the agent banner, tool cards, the approval tray and the
 * header cost. Owner: data lane.
 */
import { formatTokens, formatElapsed } from './format';
import { agentFromMeta } from './protocol/schemas';
import { PROMPT_HELPER_META_KEY } from './protocol/types';
import type { AgentKind, AgentLink, AgentMeta, AgentWorktree, Job, JsonValue, Session, SessionActivity, SessionId, SessionStatus, ToolCallPart, WorktreeState } from './protocol/types';
import { metadataOf, parseToolInput, toolDisplayName } from './tools';

/** Parsed `meta.agent` per session object (a changed session arrives as a new object). */
const metaCache = new WeakMap<object, AgentMeta | null>();

/**
 * The session's agent state, or null when it is not an agent: no `parent_id` (top-level), or a
 * `parent_id` without `meta.agent` (a fork a client created; the daemon marks only its agents).
 */
export function agentMetaOf(s: Pick<Session, 'parent_id' | 'meta'>): AgentMeta | null {
  if (!s.parent_id) return null;
  const cached = metaCache.get(s);
  if (cached !== undefined) return cached;
  const meta = agentFromMeta(s.meta);
  metaCache.set(s, meta);
  return meta;
}

/** A prompt helper (`meta.prompt_helper`): a hidden session behind the composer's Optimize panel. */
export function isHiddenSession(s: Pick<Session, 'meta'>): boolean {
  const meta = s.meta as Record<string, unknown> | null | undefined;
  return !!meta && typeof meta === 'object' && PROMPT_HELPER_META_KEY in meta;
}

export function isAgentSession(s: Pick<Session, 'parent_id' | 'meta'>): boolean {
  return agentMetaOf(s) !== null;
}

/** Agents of `parentId` in spawn order (`created_at`, then id). */
export function agentsOf(sessions: Iterable<Session>, parentId: SessionId): Session[] {
  const out: Session[] = [];
  for (const s of sessions) if (s.parent_id === parentId && s.id !== parentId && isAgentSession(s)) out.push(s);
  return out.sort(bySpawn);
}

export function bySpawn(a: Pick<Session, 'created_at' | 'id'>, b: Pick<Session, 'created_at' | 'id'>): number {
  return a.created_at - b.created_at || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/** "explore" / "general" (an unknown kind from a newer daemon reads "agent"). */
export function agentKindLabel(kind: AgentKind): string {
  return kind === 'unknown' ? 'agent' : kind;
}

/** Its type's name, or the plain kind. */
export function agentTypeLabel(meta: Pick<AgentMeta, 'kind' | 'type'> | null | undefined): string {
  return meta?.type?.name || agentKindLabel(meta?.kind ?? 'unknown');
}

/** What to know about an agent's report: parts it lacks, limits it passed. Empty when all is well. */
export function agentRemarks(meta: Pick<AgentMeta, 'missing' | 'over'> | null | undefined): string[] {
  const out: string[] = [];
  if (meta?.missing?.length) out.push(`Report incomplete: no ${meta.missing.join(', ')}`);
  if (meta?.over?.length) out.push(`Past its limits: ${meta.over.join(', ')}`);
  return out;
}

/** What the agent is called: its description, else its session title. */
export function agentName(s: Pick<Session, 'title' | 'parent_id' | 'meta'>): string {
  return agentMetaOf(s)?.description.trim() || s.title.trim() || 'Agent';
}

/** Whether a session status means the agent is still working (or waiting for the user). */
export function isAgentLive(status: SessionStatus): boolean {
  return status === 'running' || status === 'awaiting_permission';
}

export type AgentState = 'running' | 'needs_you' | 'done' | 'failed' | 'stopped' | 'unknown';

/**
 * One word for an agent's state: `needs_you` (a permission prompt or question waits), `running`,
 * `done` (idle: its turn ended), `failed` (error), `stopped` (interrupted by a daemon restart, or
 * an unknown status).
 */
export function agentState(status: SessionStatus, pendingPermissions = 0): AgentState {
  if (pendingPermissions > 0 || status === 'awaiting_permission') return 'needs_you';
  if (status === 'running') return 'running';
  if (status === 'idle') return 'done';
  if (status === 'error') return 'failed';
  if (status === 'interrupted') return 'stopped';
  return 'unknown';
}

export const AGENT_STATE_LABEL: Record<AgentState, string> = {
  running: 'Running',
  needs_you: 'Needs you',
  done: 'Done',
  failed: 'Failed',
  stopped: 'Interrupted',
  unknown: 'Unknown',
};

/** A turn whose request waits because its provider takes no more for now (the daemon's request gate). */
export function waitsForProvider(a: SessionActivity | null | undefined): boolean {
  return a?.kind === 'waiting' && a.title === 'for the provider';
}

/** What a running agent does right now, from its `session_activity` ("Search · retry in crates/"). */
export function agentActivityText(a: SessionActivity | null | undefined): string | null {
  if (!a) return null;
  switch (a.kind) {
    case 'tool':
      if (!a.tool) return 'Running a tool';
      return a.title ? `${toolDisplayName(a.tool)} · ${a.title}` : toolDisplayName(a.tool);
    case 'thinking':
      return 'Thinking';
    case 'text':
      return 'Writing';
    case 'waiting':
      if (a.title === 'for a free place') return 'Waiting for a free place';
      return waitsForProvider(a) ? 'Waiting: the provider is busy' : 'Waiting for the model';
    default:
      return null;
  }
}

/** Tokens the agent has used so far (input + output, every request): "48k tok". */
export function agentTokensText(s: Pick<Session, 'usage'>): string | null {
  const n = s.usage.input_tokens + s.usage.output_tokens;
  return n > 0 ? `${formatTokens(n)} tok` : null;
}

/**
 * Elapsed time: a live agent counts from its current turn's start (else its creation); a finished
 * one shows how long it ran (created → last update).
 */
export function agentElapsedMs(s: Pick<Session, 'status' | 'created_at' | 'updated_at'>, activity: SessionActivity | null | undefined, now: number): number {
  if (isAgentLive(s.status)) return Math.max(0, now - (activity?.turn_started_at ?? s.created_at));
  return Math.max(0, s.updated_at - s.created_at);
}

export function agentElapsedText(s: Pick<Session, 'status' | 'created_at' | 'updated_at'>, activity: SessionActivity | null | undefined, now: number): string {
  return formatElapsed(agentElapsedMs(s, activity, now));
}

// ---------------------------------------------------------------------------------------------
// cost including agents

export interface CostWithAgents {
  /** The session's own cost plus every agent below it. */
  total: number;
  own: number;
  /** The agents' part (0 without agents). */
  agents: number;
  /** The estimated part of `total` (`UsageTotals.estimated_cost_usd`). */
  estimated: number;
  /** Agents below the session (any depth). */
  count: number;
}

/**
 * The session's cost including its agents (clients sum `usage.cost_usd` over a session and its
 * children; deeper agents count toward their top ancestor too). Null for an unknown session.
 */
export function costWithAgents(sessions: Iterable<Session>, sid: SessionId): CostWithAgents | null {
  const children = new Map<SessionId, Session[]>();
  let self: Session | undefined;
  for (const s of sessions) {
    if (s.id === sid) self = s;
    if (s.parent_id && s.parent_id !== s.id && isAgentSession(s)) {
      let list = children.get(s.parent_id);
      if (!list) children.set(s.parent_id, (list = []));
      list.push(s);
    }
  }
  if (!self) return null;
  const own = self.usage.cost_usd;
  let agents = 0;
  let estimated = self.usage.estimated_cost_usd ?? 0;
  let count = 0;
  const seen = new Set<SessionId>([sid]);
  const stack = [...(children.get(sid) ?? [])];
  while (stack.length) {
    const s = stack.pop()!;
    if (seen.has(s.id)) continue;
    seen.add(s.id);
    count++;
    agents += s.usage.cost_usd;
    estimated += s.usage.estimated_cost_usd ?? 0;
    stack.push(...(children.get(s.id) ?? []));
  }
  return { total: own + agents, own, agents, estimated, count };
}

// ---------------------------------------------------------------------------------------------
// tool calls (`task`, `agent_*`)

/** The parent's tools that start, read, message, wait for, stop, tidy or delete agents. */
export const AGENT_TOOLS: ReadonlySet<string> = new Set(['task', 'agent_read', 'agent_send', 'agent_wait', 'agent_stop', 'agent_manage', 'agent_delete', 'agent_merge', 'agent_board']);

export function isAgentTool(name: string): boolean {
  return AGENT_TOOLS.has(name);
}

function strings(v: unknown): string[] {
  if (typeof v === 'string') return v ? [v] : [];
  if (Array.isArray(v)) return v.filter((x): x is string => typeof x === 'string' && x.length > 0);
  return [];
}

/**
 * The agents a `task` / `agent_*` call is about, first known first: the result metadata
 * (`agent_id`, `agent_ids`, `agents[]` as ids or `{ agent_id }`), the call's input (`agent_id`, `agent_ids`), and
 * older `task` results' `session_id` (in-memory subagents, which are no sessions: callers check
 * the store before linking).
 */
export function agentIdsOfPart(part: Pick<ToolCallPart, 'name' | 'input' | 'output'>): string[] {
  if (!isAgentTool(part.name)) return [];
  const md = metadataOf<Record<string, JsonValue | undefined>>(part as ToolCallPart);
  const input = parseToolInput(part);
  // `agent_read` of all agents lists their ids; `agent_wait` lists `{ agent_id, finished, reported }`.
  const listed = Array.isArray(md.agents)
    ? md.agents.flatMap((a) => (typeof a === 'string' ? strings(a) : a && typeof a === 'object' && !Array.isArray(a) ? strings(a.agent_id ?? a.id) : []))
    : [];
  const ids = [...strings(md.agent_id), ...strings(md.agent_ids), ...listed, ...strings(input?.agent_id), ...strings(input?.agent_ids)];
  // `task { session_id }` continues an agent (now `agent_send`); an older result names its subagent.
  if (part.name === 'task') ids.push(...strings(md.session_id), ...strings(input?.session_id));
  return [...new Set(ids)];
}

/** The message an `agent_send` call sent. */
export function agentSendMessage(part: Pick<ToolCallPart, 'name' | 'input'>): string | null {
  if (part.name !== 'agent_send') return null;
  const m = parseToolInput(part)?.message;
  return typeof m === 'string' && m.trim() ? m : null;
}

// ---------------------------------------------------------------------------------------------
// jobs

/**
 * A background subagent listed as a job by daemons before child-session agents (`subagent
 * (<kind>): <description>`, the job id being the subagent's session id). Agents are sessions now:
 * the inspector does not list them as jobs.
 */
export function isSubagentJob(j: Pick<Job, 'job_id' | 'command'>): boolean {
  return j.job_id.startsWith('ses_') || /^subagent \((explore|general)\): /.test(j.command);
}

// ---------------------------------------------------------------------------------------------
// worktrees (docs/AGENT_WORKTREES_PLAN.md)

const WORKTREE_STATE_LABEL: Record<WorktreeState, string> = {
  active: 'Not merged',
  merged: 'Merged',
  kept: 'Kept',
  discarded: 'Discarded',
  unknown: 'Unknown',
};

export function worktreeStateLabel(state: WorktreeState): string {
  return WORKTREE_STATE_LABEL[state];
}

/**
 * What the user should know about where the worktree started: it has their uncommitted changes
 * (carried), or it does not have the ones they had (`warn`).
 */
export function worktreeNote(wt: AgentWorktree): { text: string; warn: boolean } | null {
  if (wt.state === 'merged' || wt.state === 'discarded') return null;
  const n = wt.dirty_at_start;
  const changes = `${n} uncommitted change${n === 1 ? '' : 's'}`;
  if (wt.carried) return { text: `Started with your ${changes}; merging applies its work as uncommitted changes`, warn: false };
  const from = `${wt.lead_branch ? `${wt.lead_branch} at ` : ''}${wt.base.slice(0, 7)}`;
  if (n > 0) return { text: `Cut from ${from}: your ${changes} at the time are not in it`, warn: true };
  return { text: `Cut from ${from}`, warn: false };
}

/** One file of a multi-file unified diff (`agent_worktree_diff`'s patch). */
export interface PatchFile {
  path: string;
  /** The file's part of the patch, headers included (DiffView skips them). */
  diff: string;
  binary: boolean;
}

/** Splits a `git diff` patch into its files (`diff --git a/x b/x` headers). */
export function patchFiles(patch: string): PatchFile[] {
  const out: PatchFile[] = [];
  let cur: string[] | null = null;
  let path = '';
  const flush = () => {
    if (!cur) return;
    const diff = cur.join('\n');
    out.push({ path, diff, binary: /^(Binary files |GIT binary patch)/m.test(diff) });
  };
  for (const line of patch.split('\n')) {
    const m = /^diff --git a\/(.*) b\/(.*)$/.exec(line);
    if (m) {
      flush();
      cur = [line];
      path = m[2]!;
      continue;
    }
    cur?.push(line);
  }
  flush();
  return out;
}

// ---------------------------------------------------------------------------------------------
// the group (docs/CONNECTED_AGENTS_PLAN.md phase 2)

/** Links between two members, by kind, newest last. */
export interface EdgeTraffic {
  from: SessionId;
  to: SessionId;
  messages: number;
  reports: number;
  merges: number;
  /** When the latest link between them happened. */
  last: number;
}

/** The traffic on each directed edge (spawns are the tree itself; board posts go to everyone). */
export function edgeTraffic(links: readonly AgentLink[]): EdgeTraffic[] {
  const byKey = new Map<string, EdgeTraffic>();
  for (const l of links) {
    if (!l.to || l.kind === 'spawn' || l.kind === 'board' || l.kind === 'unknown') continue;
    const key = `${l.from}>${l.to}`;
    const e = byKey.get(key) ?? { from: l.from, to: l.to, messages: 0, reports: 0, merges: 0, last: 0 };
    if (l.kind === 'message') e.messages++;
    else if (l.kind === 'report') e.reports++;
    else if (l.kind === 'merge') e.merges++;
    e.last = Math.max(e.last, l.at);
    byKey.set(key, e);
  }
  return [...byKey.values()];
}

const LINK_VERB: Record<AgentLink['kind'], string> = {
  spawn: 'started',
  message: 'messaged',
  report: 'reported to',
  board: 'posted on the board',
  merge: 'was merged by',
  unknown: '→',
};

/** "Finder reported to Lead: …" for the activity list. */
export function linkText(l: AgentLink, nameOf: (id: SessionId) => string): string {
  const who = nameOf(l.from);
  const verb = LINK_VERB[l.kind];
  const whom = l.to && l.kind !== 'board' ? ` ${nameOf(l.to)}` : '';
  const what = l.text ? `: ${l.text}` : '';
  return `${who} ${verb}${whom}${what}`;
}
