import { ChevronRight, FileOutput, ShieldCheck, Square } from 'lucide-react';
import { memo, useLayoutEffect, useMemo, useRef, type MouseEvent, type ReactNode } from 'react';
import { agentIdsOfPart, agentName, agentSendMessage, isAgentTool } from '@/lib/agents';
import { getBridge } from '@/lib/bridge';
import { formatCount, formatDuration } from '@/lib/format';
import type { AllowRule, EditMetadata, ShellMetadata, ToolCallPart } from '@/lib/protocol/types';
import { browserUrl, diffStatOf, metadataOf, parseToolInput, shellExitCode, toolDurationMs, toolMeta } from '@/lib/tools';
import { useUiValue } from '@/lib/uiState';
import { requestStop } from '../../app/GlobalShortcuts';
import { useKnownSessions } from '../../agents/agentUi';
import { Segmented, Tag, cx } from '../../common';
import { useElementWidth, useStickOnCommit, useTranscript } from '../context';
import { CopyButton } from '../CopyButton';
import { AgentLinks } from './AgentLinks';
import { stripAnsi } from './ansi';
import { diagnosticErrors, DiagnosticsBadge, DiagnosticsPanel, diagnosticsOf } from './Diagnostics';
import { DiffView, type DiffLayout } from './DiffView';
import { Diffstat } from './Diffstat';
import { TerminalOutput } from './TerminalOutput';
import { StateMeta } from './ToolRow';
import { headerTarget, stateVerb } from './toolText';
import { ToolShots } from './ToolShots';
import { ToolStateSlot } from './ToolStateSlot';

/** Unified/Split appears when the card is at least this wide (DESIGN.md §6.10). */
const SPLIT_MIN_WIDTH = 720;
export const DIFF_LAYOUT_KEY = 'tx:diff-layout';

export interface ToolCardProps {
  part: ToolCallPart;
  uiKey: string;
  cwd?: string;
  /** The newest call of a running turn (a completed shell stays open until the next tool). */
  latest?: boolean;
  turnOpen?: boolean;
}

/** Word-prefix match, as the daemon's shell rules ("cargo test" / "cargo test *"). */
export function matchesShellRule(pattern: string, command: string): boolean {
  const p = pattern.trim().replace(/\s*\*$/, '').split(/\s+/).filter(Boolean);
  const c = command.trim().split(/\s+/);
  return p.length > 0 && p.length <= c.length && p.every((w, i) => w === c[i]);
}

function autoAllowedBy(part: ToolCallPart, rules: readonly AllowRule[] | null): string | null {
  if (!rules?.length || part.name !== 'shell') return null;
  const cmd = parseToolInput(part)?.command;
  if (typeof cmd !== 'string') return null;
  return rules.find((r) => r.tool === 'shell' && matchesShellRule(r.pattern, cmd))?.pattern ?? null;
}

function defaultOpen(part: ToolCallPart, latest: boolean, turnOpen: boolean): boolean {
  if (part.state === 'running' || part.state === 'error') return true;
  // Agent tools: the header carries the agent's live state; the text ("Started agent …") stays folded.
  if (isAgentTool(part.name) && (part.name !== 'task' || typeof metadataOf<{ agent_id?: unknown }>(part).agent_id === 'string')) return false;
  // A subagent waiting for approval stays as open as it was while running.
  if (part.name === 'task' && part.state === 'awaiting_permission') return true;
  if (part.name === 'shell' || part.name === 'job_kill' || part.name === 'task') {
    const exit = shellExitCode(part);
    if (exit != null && exit !== 0) return true;
    return part.state === 'completed' && latest && turnOpen;
  }
  // The latest desktop or browser call of a running turn shows what it saw.
  if (part.name === 'desktop' || part.name === 'browser' || part.name === 'canvas') return part.state === 'completed' && latest && turnOpen;
  if (part.name === 'edit' || part.name === 'write') {
    // The language server found errors: the user sees them without opening the card.
    if (part.state === 'completed' && diagnosticErrors(diagnosticsOf(part)) > 0) return true;
    const s = diffStatOf(part);
    // Tiny edits (≤ 2 lines) stay one line; the reference shows +2 collapsed, +13 −4 open.
    return part.state === 'completed' && !!s && s.added + s.removed > 2;
  }
  return false;
}

function ShellFooter({ part, rule }: { part: ToolCallPart; rule: string | null }) {
  const out = part.output;
  const md = metadataOf<ShellMetadata>(part);
  const text = out?.content ?? '';
  const chars = md.output_chars ?? text.length;
  const lines = text ? text.replace(/\n$/, '').split('\n').length : 0;
  const fullPath = md.full_output_path;
  if (!rule && !out?.truncated && !text) return null;
  return (
    <div className="tx-term-foot">
      {rule ? (
        <span className="tx-term-foot-item">
          <ShieldCheck size={12} strokeWidth={1.75} aria-hidden />
          Auto-allowed by rule <code>{rule}</code>
        </span>
      ) : out?.truncated ? (
        <span>Output truncated to head + tail</span>
      ) : null}
      <span className="flex-1" />
      {text ? (
        <span className="tnum">
          {formatCount(chars)} chars · {formatCount(lines)} {lines === 1 ? 'line' : 'lines'}
        </span>
      ) : null}
      {out?.truncated && fullPath ? (
        <button type="button" className="tx-ghost-btn" onClick={() => void getBridge().openPath(fullPath)} title={fullPath}>
          <FileOutput size={13} strokeWidth={1.75} aria-hidden />
          Full output
        </button>
      ) : null}
      {text ? <CopyButton text={() => stripAnsi(text)} label="Copy output" /> : null}
    </div>
  );
}

function TaskFooter({ part }: { part: ToolCallPart }) {
  const text = part.output?.content ?? '';
  const lines = text ? text.split('\n').length : 0;
  const chars = text.length;
  // Agents as sessions: `agent_id`; older in-memory subagents: `session_id`.
  const md = metadataOf<{ agent_id?: string; session_id?: string; steps?: number; tool_calls?: number }>(part);
  return (
    <div className="tx-term-foot">
      {typeof md.agent_id === 'string' && md.agent_id ? (
        <span className="tx-term-foot-item text-fg-2">
          Agent <code>{md.agent_id}</code>
        </span>
      ) : md.session_id ? (
        <span className="tx-term-foot-item text-fg-2">
          Subagent <code>{md.session_id}</code>
        </span>
      ) : null}
      <span className="flex-1" />
      {text ? (
        <span className="tnum">
          {formatCount(chars)} chars · {formatCount(lines)} {lines === 1 ? 'line' : 'lines'}
        </span>
      ) : null}
      {text ? <CopyButton text={() => text} label="Copy output" /> : null}
    </div>
  );
}

/** Under a `browser` card's text: the address its tab ended on. */
function BrowserFooter({ url }: { url: string }) {
  return (
    <div className="tx-term-foot">
      <span className="tx-term-foot-item text-fg-2" title={url}>
        <span className="truncate font-mono">{url}</span>
      </span>
      <span className="flex-1" />
      <CopyButton text={() => url} label="Copy address" />
    </div>
  );
}

/** Under an `agent_send` card's message: what the daemon answered (delivered, started a turn, refused). */
function AgentSendFooter({ text, error }: { text: string; error: boolean }) {
  const first = text.split('\n')[0]!;
  return (
    <div className="tx-term-foot">
      <span className={cx('tx-term-foot-item', error && 'text-danger')} title={text}>
        {first}
      </span>
    </div>
  );
}

/**
 * Outlined card (36 px header, --border-subtle, radius 10, no shadow) for edit, write, shell and
 * job_kill (DESIGN.md §6.10): state slot · verb · mono target · meta (diffstat + "new file",
 * duration, exit badge, Unified/Split on wide cards, Stop while running) · chevron. Body: word-level
 * diff or terminal with footer. Shell: running → live tail; exit 0 → collapsed (except the newest
 * shell of a running turn); non-zero → expanded. Lane "transcript".
 */
const CardTextOutput = memo(function CardTextOutput({
  text,
  live,
  error,
  footer,
}: {
  text: string;
  live: boolean;
  error: boolean;
  footer?: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  // Follows the tail only while the output grows; a finished output opens at its start.
  const stuck = useRef(true);
  useStickOnCommit(live);
  useLayoutEffect(() => {
    const el = ref.current;
    if (el && live && stuck.current) el.scrollTop = el.scrollHeight;
  }, [text, live]);
  return (
    <>
      <div
        ref={ref}
        onScroll={() => {
          const el = ref.current;
          if (!el) return;
          stuck.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
        }}
        className={cx('tx-card-text selectable', error && 'is-error')}
      >
        {text}
      </div>
      {footer}
    </>
  );
});

export const ToolCard = memo(function ToolCard({ part, uiKey, cwd, latest = false, turnOpen = false }: ToolCardProps) {
  const { sessionId, allowRules } = useTranscript();
  const ref = useRef<HTMLDivElement>(null);
  const width = useElementWidth(ref);
  const [layoutPref, setLayout] = useUiValue<DiffLayout>(DIFF_LAYOUT_KEY, 'unified');
  const [open, setOpen] = useUiValue<boolean | null>(`${uiKey}:open`, null);
  const isEdit = part.name === 'edit' || part.name === 'write';
  const isShell = part.name === 'shell' || part.name === 'job_kill';
  const isTask = part.name === 'task';
  const agentTool = isAgentTool(part.name);
  const live = part.state === 'running';
  const md = metadataOf<EditMetadata>(part);
  const diag = diagnosticsOf(part);
  const stat = diffStatOf(part);
  const exit = shellExitCode(part);
  const dur = toolDurationMs(part);
  // `task` / `agent_*`: the agents the call is about, live from the store (header state + link).
  const agentIds = useMemo(() => (agentTool ? agentIdsOfPart(part) : []), [agentTool, part]);
  const agents = useKnownSessions(agentIds);
  const sent = agentSendMessage(part);
  const pageUrl = browserUrl(part);
  const shotTool = part.name === 'desktop' || part.name === 'browser' || part.name === 'canvas';
  // An `agent_*` call about known agents names them (their descriptions) instead of their ids; "all
  // agents" / "running agents" (no ids given) stay as they are.
  const plainTarget = headerTarget(part, cwd);
  const target =
    agentTool && !isTask && agents.length > 0 && agents.length === agentIds.length && !/^(all|running) agents$/.test(plainTarget) ? agents.map(agentName).join(', ') : plainTarget;
  const hasBody =
    // A task whose subagent waits for approval keeps showing what it has so far.
    (part.state !== 'awaiting_permission' || (isTask && !!part.output?.content)) &&
    part.state !== 'streaming' &&
    part.state !== 'pending' &&
    part.state !== 'denied' &&
    (isEdit ? !!md.diff || !!part.output?.content : isShell || isTask ? !!part.output?.content || live : !!part.output?.content || !!sent || !!pageUrl);
  const isOpen = hasBody && (open ?? defaultOpen(part, latest, turnOpen));
  const wide = width >= SPLIT_MIN_WIDTH;
  const layout: DiffLayout = wide ? layoutPref : 'unified';
  const showSegment = isEdit && isOpen && !!md.diff && wide;
  const rule = isShell && isOpen ? autoAllowedBy(part, allowRules) : null;
  const toggle = () => hasBody && setOpen(!isOpen);
  // The shared stop path (Esc, composer Stop, palette): queued messages the abort hands back go
  // into the composer draft instead of vanishing. An explicit click skips the arm-twice step.
  const stop = (e: MouseEvent) => {
    e.stopPropagation();
    if (sessionId) requestStop(sessionId, { force: true });
  };
  const verb = stateVerb(part);
  return (
    <div ref={ref} className={cx('tx-card', isOpen && 'is-open')}>
      <div
        role="button"
        tabIndex={hasBody ? 0 : -1}
        aria-expanded={hasBody ? isOpen : undefined}
        aria-label={`${verb} ${target}, ${part.state.replace('_', ' ')}`}
        aria-disabled={!hasBody || undefined}
        onClick={toggle}
        onKeyDown={(e) => {
          if (e.target !== e.currentTarget) return;
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            toggle();
          }
        }}
        className={cx('tx-card-head', hasBody && 'is-toggle')}
      >
        <ToolStateSlot name={part.name} state={part.state} part={part} />
        <span className="tx-tool-verb">{verb}</span>
        <span className="tx-tool-target" title={target}>
          {target}
        </span>
        <span className="tx-tool-meta">
          {part.state === 'completed' || part.state === 'error' ? (
            <>
              {stat && (stat.added || stat.removed) ? <Diffstat added={stat.added} removed={stat.removed} /> : null}
              {md.created ? <Tag tone="outline">new file</Tag> : null}
              {diag ? <DiagnosticsBadge d={diag} /> : null}
              {(agentTool || shotTool) && toolMeta(part) ? <span className="tnum">{toolMeta(part)}</span> : null}
              {dur != null && (dur >= 1000 || isShell) ? <span className="tnum">{formatDuration(dur)}</span> : null}
              {exit != null ? <span className={cx('tx-exit', exit === 0 ? 'is-ok' : 'is-bad')}>exit {exit}</span> : null}
              {part.state === 'error' && exit == null ? <span className="text-danger">failed</span> : null}
            </>
          ) : (
            <StateMeta part={part} />
          )}
          {showSegment ? (
            <span onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()} className="contents">
              <Segmented<DiffLayout>
                label="Diff layout"
                value={layout}
                onChange={(v) => setLayout(v)}
                items={[
                  { value: 'unified', label: 'Unified' },
                  { value: 'split', label: 'Split' },
                ]}
                className="tx-seg"
              />
            </span>
          ) : null}
          {agentTool ? <AgentLinks sessions={agents} /> : null}
          {live && sessionId ? (
            <button type="button" className="tx-ghost-btn" onClick={stop} title="Stop the turn">
              <Square size={10} strokeWidth={0} fill="currentColor" aria-hidden />
              Stop
            </button>
          ) : null}
        </span>
        {hasBody ? <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', isOpen && 'is-open')} /> : <span className="tx-chev-space" aria-hidden />}
      </div>
      {isOpen ? (
        <div className="tx-card-body animate-fade-in">
          {isEdit && md.diff ? (
            <>
              <DiffView diff={md.diff} path={md.path ?? target} uiKey={uiKey} layout={layout} newFile={!!md.created} />
              {diag ? <DiagnosticsPanel d={diag} /> : null}
            </>
          ) : isShell ? (
            <TerminalOutput
              text={part.output?.content ?? ''}
              live={live}
              uiKey={uiKey}
              defaultView="tail"
              error={part.state === 'error'}
              // Counted once the output is final (not on every delta of a running command).
              footer={live ? null : <ShellFooter part={part} rule={rule} />}
            />
          ) : isTask ? (
            <CardTextOutput
              text={part.output?.content ?? ''}
              live={live || part.state === 'awaiting_permission'}
              error={part.state === 'error'}
              footer={live ? null : <TaskFooter part={part} />}
            />
          ) : shotTool ? (
            <>
              <ToolShots part={part} />
              <CardTextOutput text={part.output?.content ?? ''} live={live} error={part.state === 'error'} footer={pageUrl ? <BrowserFooter url={pageUrl} /> : null} />
            </>
          ) : sent ? (
            <CardTextOutput text={sent} live={false} error={false} footer={part.output?.content ? <AgentSendFooter text={part.output.content} error={part.state === 'error'} /> : null} />
          ) : (
            <CardTextOutput text={part.output?.content ?? ''} live={live} error={part.state === 'error'} />
          )}
        </div>
      ) : null}
    </div>
  );
});
