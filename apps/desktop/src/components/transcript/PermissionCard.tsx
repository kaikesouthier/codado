import { ArrowUpRight, Bot, Clock, Folder, GitBranch, MessageCircleQuestion, MessageSquare, ShieldAlert } from 'lucide-react';
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  answeredInThisWindow,
  getMessage,
  respondPermission,
  stoppedRecently,
  useActiveSessionId,
  useNow,
  useServerEvents,
  useSession,
  useStoreValue,
  useWorkspaceInfo,
} from '@/lib/api';
import { displayPath, formatElapsed, relativeToCwd } from '@/lib/format';
import { own } from '@/lib/own';
import type { PermissionDecision, PermissionRequest } from '@/lib/protocol/types';
import { parseAskUser, parseToolInput, splitSubagentTitle, type AskUserSpec } from '@/lib/tools';
import { useUiValue } from '@/lib/uiState';
import { pushToast } from '../app/toastStore';
import { Button, Tag, Tooltip, cx, useNarrow } from '../common';
import { isEditable, KEY_GUARD_MS, registerPermissionTarget, useIsPrimaryTarget, type PermissionKeyAction } from './permissionKeys';
import { DiffView } from './tools/DiffView';

export interface PermissionCardProps {
  request: PermissionRequest;
  /** `inline`: replaces the tool body in the transcript. `tray`: docked above the composer for another session. */
  variant: 'inline' | 'tray';
  /** Tray only: the requesting session's title ("<title> wants to run a shell command"). */
  sessionTitle?: string;
  /**
   * Tray only: the request comes from an agent (a child session): it is labelled with the agent's
   * description ("Agent <description> wants to …", "of <parent title>") and the link reads "Open agent".
   */
  agent?: { name: string; parentTitle: string | null } | null;
  /** Tray only: "Open session ↗" ("Open agent ↗" for an agent's request). */
  onOpenSession?(): void;
  /** Tray only: number of further pending requests behind this one ("+2 more", deck edge). */
  moreCount?: number;
  /** Force "Alt ⏎"-style chips (otherwise derived from the composer draft). */
  altKeys?: boolean;
}

/**
 * The note an `ask_user` card's Dismiss sends with its deny: a deny WITH a note lets the turn go
 * on (the agent reads "The user said: …"); a bare deny stops the turn (turn.rs `DenyStop`).
 */
export const ASK_DECLINED_NOTE = 'The user declined to answer.';

/** uiState key of an `ask_user` card's typed answer (kept while the card scrolls out or the session changes). */
export const askAnswerKey = (requestId: string) => `perm-answer:${requestId}`;

/** Middle-ellipsize so the trailing `*` of a pattern stays visible (≈ 240 px of mono). */
export function middleEllipsis(s: string, max = 32): string {
  if (s.length <= max) return s;
  const tail = Math.ceil(max * 0.4);
  return `${s.slice(0, max - tail - 1)}…${s.slice(-tail)}`;
}

export interface PermissionView {
  /** "Run a shell command?" / "Edit src/x.rs?" / "Write outside the workspace?" / the question. */
  heading: string;
  /** Tray: "wants to run a shell command". */
  what: string;
  /** One line under the title (edit summary, fetch notes). */
  detail: string | null;
  /** Command well text (shell, fetch, others). */
  well: string | null;
  /** Unified diff preview (edit / write). */
  diff: string | null;
  prompt: boolean;
  cwd: string | null;
  timeoutMs: number | null;
  background: boolean;
  /** The subagent that raised the request (`[subagent: …]` title prefix), shown on its own line. */
  subagent: string | null;
  /** `ask_user`: the question (the tray shows it under its "<session> wants to ask you something" line). */
  question: string | null;
}

/** "wants to …" for tools without a dedicated description. */
const WHAT: Record<string, string> = {
  task: 'start a subagent',
  job_kill: 'stop a background job',
  web_search: 'search the web',
  git: 'run a git command',
  desktop: 'operate apps on your screen',
  browser: 'use the browser',
};

function insideCwd(path: string, cwd: string | undefined): boolean {
  if (!cwd) return true;
  const p = path.replace(/\\/g, '/').toLowerCase();
  const c = cwd.replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
  return !/^([a-z]:)?\//i.test(p) || p === c || p.startsWith(`${c}/`);
}

/** How a request reads, from `PermissionRequest` + the call's input (codado-tools shapes). Pure. */
export function describePermission(rawReq: PermissionRequest, input: Record<string, unknown> | null, sessionCwd?: string): PermissionView {
  // A subagent's request carries `[subagent: <description>] ` in front of the tool's own title.
  const { subagent, title } = splitSubagentTitle(rawReq.title);
  const req = subagent ? { ...rawReq, title } : rawReq;
  const lines = req.detail.replace(/\r\n/g, '\n').split('\n');
  const base: PermissionView = {
    heading: `${req.title}?`,
    what: own(WHAT, req.tool) ?? `use ${req.tool}`,
    detail: null,
    well: req.detail || null,
    diff: null,
    prompt: false,
    cwd: null,
    timeoutMs: null,
    background: false,
    subagent,
    question: null,
  };
  if (req.tool === 'shell') {
    // The daemon ends the detail with where the command runs (`(in <folder>)`), after
    // `(background job)` for a background job (shell.rs `permission`). Only those last lines
    // count: a line of the command that reads `(in …)` is part of the command, never the folder.
    const cmd = [...lines];
    let cwd: string | null = typeof input?.workdir === 'string' ? input.workdir : null;
    let background = input?.background === true;
    const where = /^\(in (.+)\)$/.exec(cmd[cmd.length - 1] ?? '');
    if (where) {
      cwd = where[1]!;
      cmd.pop();
      if (cmd[cmd.length - 1] === '(background job)') {
        background = true;
        cmd.pop();
      }
    }
    const timeout = typeof input?.timeout_ms === 'number' ? input.timeout_ms : null;
    return { ...base, heading: 'Run a shell command?', what: 'run a shell command', well: cmd.join('\n').trim() || req.title.replace(/^Run:\s*/, ''), prompt: true, cwd: cwd ?? sessionCwd ?? null, timeoutMs: timeout, background };
  }
  if (req.tool === 'edit' || req.tool === 'write') {
    const rawPath = typeof input?.path === 'string' ? input.path : req.title.replace(/^(Edit|Write|Create)\s+/, '');
    const rel = sessionCwd ? relativeToCwd(rawPath, sessionCwd) : rawPath;
    const abs = req.pattern ?? rawPath;
    const outside = !insideCwd(abs, sessionCwd);
    const verb = req.tool === 'edit' ? 'Edit' : /^Create /.test(lines[0] ?? '') ? 'Create' : 'Write';
    const diffStart = lines.findIndex((l) => l.startsWith('@@') || l.startsWith('--- '));
    const summary = lines[0] && diffStart !== 0 ? lines[0].replace(abs, rel).replace(rawPath, rel) : null;
    return {
      ...base,
      heading: outside ? `${verb === 'Edit' ? 'Edit' : 'Write'} outside the workspace?` : `${verb} ${rel}?`,
      what: `${verb.toLowerCase()} ${rel}`,
      detail: outside ? rel : summary && diffStart > 0 ? summary : diffStart < 0 ? null : null,
      well: diffStart < 0 ? (summary ?? req.detail) : null,
      diff: diffStart >= 0 ? lines.slice(diffStart).join('\n') : null,
    };
  }
  if (req.tool === 'webfetch') {
    const notes = lines.slice(1).map((l) => l.replace(/^\((.*)\)$/, '$1'));
    return { ...base, heading: 'Fetch a web page?', what: 'fetch a web page', well: lines[0] ?? req.title.replace(/^Fetch\s+/, ''), detail: notes.join(' · ') || null };
  }
  const mcp = /^mcp__(.+?)__(.+)$/.exec(req.tool);
  if (mcp) return { ...base, what: `use ${mcp[2]} of the MCP server ${mcp[1]}` };
  if (req.tool === 'ask_user') {
    const ask = parseAskUser(req, input);
    return { ...base, heading: ask.question, what: 'ask you a question', detail: null, well: null, question: ask.question };
  }
  return base;
}

/** Cards that already said "answered elsewhere" (inline and tray may both be mounted). */
const closedNoted = new Set<string>();

/** A request this window did not answer closed (another window answered it): say so instead of vanishing. */
function noteClosedElsewhere(req: PermissionRequest, decision: PermissionDecision, label: string) {
  if (closedNoted.has(req.id) || answeredInThisWindow(req.id)) return;
  // This window stopped the turn: its requests close as denied, which needs no note.
  if (decision === 'deny' && stoppedRecently(req.session_id)) return;
  closedNoted.add(req.id);
  if (closedNoted.size > 200) closedNoted.delete(closedNoted.values().next().value!);
  const ask = req.tool === 'ask_user';
  pushToast({
    kind: 'info',
    key: `perm-closed:${req.id}`,
    title: ask ? (decision === 'deny' ? 'Question dismissed elsewhere' : 'Question answered elsewhere') : decision === 'deny' ? 'Request denied elsewhere' : 'Request approved elsewhere',
    body: `${label} · from another window or client, or the turn ended`,
    sessionId: req.session_id,
    ttl: 5000,
  });
}

const ACTION_DECISION: Record<Exclude<PermissionKeyAction, 'note'>, PermissionDecision> = { allow: 'allow_once', always: 'allow_always', deny: 'deny' };

/**
 * The only raised element in the transcript (DESIGN.md §6.11): shield badge · title · "Waiting 38s"
 * / detail line / command well (`$` prompt, wraps without breaking flags) or the diff preview for
 * edit/write / chips (cwd · timeout · branch) / action band: Allow once · Always allow `<pattern>`
 * · Deny · note (Deny with a note). Keys per the focus rule (./permissionKeys): chips show the live
 * keys ("⏎" for the in-session card while the composer is empty, bare letters while the card has
 * focus, "Alt …" otherwise). The ui lane's ApprovalTray renders
 * it with variant="tray" (header "<session> wants to …", Open session ↗, deck edge, "+N more").
 *
 * `ask_user` is a question, not an approval: the card shows the options (1–9 pick one while focus
 * is in the card) and an answer field, and the answer goes back as the note of `allow_once`.
 * There is no Allow once: Enter / Alt+Enter focus the answer field instead of approving (an
 * approval without an answer is not an answer). Dismiss sends `deny` with `ASK_DECLINED_NOTE`, so
 * the agent goes on without an answer instead of the turn stopping. A typed answer is kept in
 * uiState (`askAnswerKey`). The composer of the session sends its text as the answer too (see
 * Composer `submit`).
 */
export function PermissionCard({ request, variant, sessionTitle, agent = null, onOpenSession, moreCount = 0, altKeys = false }: PermissionCardProps) {
  const now = useNow(1000);
  const session = useSession(request.session_id);
  const activeSid = useActiveSessionId();
  const [draft] = useUiValue(`draft:${variant === 'inline' ? request.session_id : (activeSid ?? '')}`, '');
  const ws = useWorkspaceInfo(session?.cwd);
  const ref = useRef<HTMLElement>(null);
  const noteRef = useRef<HTMLInputElement>(null);
  const answerRef = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState<PermissionDecision | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [noteOpen, setNoteOpen] = useState(false);
  const [note, setNote] = useState('');
  const [answer, setAnswer] = useUiValue(askAnswerKey(request.id), '');
  /** Focus is inside the card on something that is not a text field (bare A / D / N act then). */
  const [cardFocus, setCardFocus] = useState(false);
  /** A pointer press inside the card is in progress (focus changes wait for its click). */
  const pointerDown = useRef(false);
  const mountedAt = useRef(performance.now());
  const id = `${request.id}:${variant}`;
  const primary = useIsPrimaryTarget(id);
  const narrow = useNarrow(ref, 600);

  // The call's input, only when the part is the requesting tool: a subagent's request points at
  // the parent `task` call, whose input says nothing about the subagent's edit or command.
  const inputJson = useStoreValue(
    [`m:${request.message_id}`],
    () => {
      const p = getMessage(request.session_id, request.message_id)?.parts.find((x) => x.type === 'tool_call' && x.call_id === request.call_id);
      return p?.type === 'tool_call' && p.name === request.tool ? p.input : null;
    },
    [request.session_id, request.message_id, request.call_id, request.tool],
  );
  const input = useMemo(() => (inputJson ? parseToolInput({ input: inputJson }) : null), [inputJson]);
  const view = useMemo(() => describePermission(request, input, session?.cwd), [request, input, session?.cwd]);
  const ask: AskUserSpec | null = useMemo(() => (request.tool === 'ask_user' ? parseAskUser({ title: splitSubagentTitle(request.title).title, detail: request.detail }, input) : null), [request.tool, request.title, request.detail, input]);

  // Another window (or the turn ending) closed this request: say so instead of vanishing.
  useServerEvents((ev) => {
    if (ev.type === 'permission_resolved' && ev.request_id === request.id && !busy) noteClosedElsewhere(request, ev.decision, ask ? ask.question : view.heading);
  });

  const respond = async (decision: PermissionDecision, noteText?: string, pattern?: string) => {
    if (busy) return;
    setBusy(decision);
    setError(null);
    try {
      await respondPermission(request.id, decision, noteText?.trim() || undefined, ...(pattern ? [pattern] : []));
      if (ask) setAnswer('');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(null);
    }
  };
  const sendAnswer = (text: string) => {
    const t = text.trim();
    if (t) void respond('allow_once', t);
  };
  const dismiss = () => void respond('deny', ASK_DECLINED_NOTE);
  // Options only: focus the options group itself, never its first button (a second Enter would
  // natively click that button and answer option 1 without the key guard). From the group, 1–9
  // pick (guarded) and Tab reaches the buttons.
  const focusAnswer = () =>
    requestAnimationFrame(() => {
      if (answerRef.current) answerRef.current.focus();
      else ref.current?.querySelector<HTMLElement>('.tx-ask-options')?.focus();
    });
  const openNote = () => {
    if (ask) {
      focusAnswer();
      return;
    }
    setNoteOpen(true);
    requestAnimationFrame(() => noteRef.current?.focus());
  };
  const act = (a: PermissionKeyAction) => {
    if (ask) {
      // Keys never answer a question for the user: allow / note go to the answer field.
      if (a === 'deny') dismiss();
      else focusAnswer();
      return;
    }
    if (a === 'note') openNote();
    else void respond(ACTION_DECISION[a]);
  };
  const handlers = useRef({ act, openNote });
  handlers.current = { act, openNote };

  // Alt+N from the global keymap (GlobalShortcuts) asks the target card to open its note field.
  const [noteRequested, setNoteRequested] = useUiValue(`perm-note:${request.id}`, false);
  useEffect(() => {
    if (!noteRequested) return;
    setNoteRequested(false);
    handlers.current.openNote();
  }, [noteRequested, setNoteRequested]);

  useEffect(
    () =>
      registerPermissionTarget({
        id,
        variant,
        createdAt: request.created_at,
        mountedAt: performance.now(),
        element: () => ref.current,
        canAlways: !!request.pattern && !ask,
        act: (a) => handlers.current.act(a),
      }),
    [id, variant, request.created_at, request.pattern, ask],
  );

  // Chips show only keys that work right now (./permissionKeys):
  // - Enter: bare "⏎" for the in-session card while the composer is empty, else "Alt ⏎";
  // - A / D / N: bare letters only while focus is inside the card, else "Alt A" / "Alt D" / "Alt N".
  // A narrow card (split pane, small window) drops the key chips from its buttons so the action
  // band stays on one row; the hint row under the composer still lists the keys.
  const live = (primary || cardFocus) && !narrow;
  const bareEnter = !altKeys && variant === 'inline' && draft.trim().length === 0;
  const bareLetters = !altKeys && cardFocus;
  const k = (key: string) => (live ? ((key === 'Enter' ? bareEnter : bareLetters) ? key : `Alt+${key}`) : undefined);
  const titleText =
    variant === 'tray'
      ? agent
        ? `Agent ${agent.name}${agent.parentTitle ? ` of ${agent.parentTitle}` : ''} wants to ${view.what}`
        : `${sessionTitle ?? 'A session'} wants to ${view.what}`
      : view.heading;
  const onNoteKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void respond('deny', note);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      setNoteOpen(false);
    }
  };
  // 1–9 pick an option while focus is in the card (not in a text field), after the 400 ms guard.
  const onCardKey = (e: KeyboardEvent<HTMLElement>) => {
    if (!ask || !ask.options.length || busy) return;
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || e.repeat || e.nativeEvent.isComposing || isEditable(e.target as Element)) return;
    if (!/^[1-9]$/.test(e.key)) return;
    const opt = ask.options[Number(e.key) - 1];
    if (!opt || performance.now() - mountedAt.current < KEY_GUARD_MS) return;
    e.preventDefault();
    e.stopPropagation();
    sendAnswer(opt);
  };

  return (
    <div className={cx('tx-perm-wrap', variant === 'tray' && 'is-tray')}>
      <section
        ref={ref}
        role="alertdialog"
        aria-label={titleText}
        aria-busy={busy ? true : undefined}
        data-narrow={narrow || undefined}
        data-ask={ask ? '' : undefined}
        className="tx-perm"
        onKeyDown={onCardKey}
        onPointerDown={() => {
          // A press focuses the button on pointerdown; switching the chips to bare letters right
          // then can re-wrap the action band (narrower chips), so the button moves away before
          // pointerup and the click never fires (seen in the tray with a long "Always allow" path).
          // Apply the focus state once the click has been dispatched.
          pointerDown.current = true;
          const up = () => {
            pointerDown.current = false;
            window.removeEventListener('pointerup', up, true);
            window.removeEventListener('pointercancel', up, true);
            setTimeout(() => {
              const el = ref.current;
              const a = document.activeElement;
              setCardFocus(!!el && !!a && el.contains(a) && !isEditable(a));
            }, 0);
          };
          window.addEventListener('pointerup', up, true);
          window.addEventListener('pointercancel', up, true);
        }}
        onFocus={(e) => {
          if (!pointerDown.current) setCardFocus(!isEditable(e.target));
        }}
        onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setCardFocus(false);
        }}
      >
        <div className="tx-perm-head">
          <span className="tx-perm-badge" aria-hidden>
            {ask ? <MessageCircleQuestion size={16} strokeWidth={1.75} /> : <ShieldAlert size={16} strokeWidth={1.75} />}
          </span>
          {variant === 'tray' ? (
            agent ? (
              <span className="tx-perm-from">
                <Tag tone="outline" className="mr-1.5 align-[1px]">
                  <Bot size={11} strokeWidth={2} aria-hidden />
                  Agent
                </Tag>
                <b>{agent.name}</b> wants to {view.what}
              </span>
            ) : (
              <span className="tx-perm-from">
                <b>{sessionTitle ?? 'A session'}</b> wants to {view.what}
              </span>
            )
          ) : (
            <span className={cx('tx-perm-title', ask && 'is-question')}>{view.heading}</span>
          )}
          <span className="flex-1" />
          <Tag tone="warn" className="tnum">
            Waiting {formatElapsed(Math.max(0, now - request.created_at))}
          </Tag>
          {variant === 'tray' && moreCount > 0 ? <span className="tx-perm-more tnum">+{moreCount} more</span> : null}
          {variant === 'tray' && onOpenSession ? (
            <button type="button" onClick={onOpenSession} className="tx-link-btn">
              {agent ? 'Open agent' : 'Open session'} <ArrowUpRight size={12} strokeWidth={1.75} aria-hidden />
            </button>
          ) : null}
        </div>
        {variant === 'tray' && agent?.parentTitle ? (
          <div className="tx-perm-detail">
            An agent of <q>{agent.parentTitle}</q>
          </div>
        ) : null}
        {variant === 'tray' && view.question ? <div className="tx-perm-question selectable">{view.question}</div> : null}
        {view.subagent ? (
          <div className="tx-perm-detail">
            From the subagent <q>{view.subagent}</q>
          </div>
        ) : null}
        {view.detail ? <div className="tx-perm-detail">{view.detail}</div> : null}
        {view.diff ? (
          <div className="tx-perm-diff">
            <DiffView diff={view.diff} path={typeof view.what === 'string' ? view.what.replace(/^\w+ /, '') : null} uiKey={`perm:${request.id}`} />
          </div>
        ) : view.well ? (
          <div className="tx-perm-cmd selectable">
            {view.prompt ? (
              <span className="tx-perm-prompt" aria-hidden>
                ${' '}
              </span>
            ) : null}
            {view.well}
          </div>
        ) : null}
        {view.cwd || view.timeoutMs || ws?.branch || view.background ? (
          <div className="tx-perm-chips">
            {view.cwd ? (
              <span title={view.cwd}>
                <Folder size={12} strokeWidth={1.75} aria-hidden />
                <code>{displayPath(view.cwd)}</code>
              </span>
            ) : null}
            {view.timeoutMs ? (
              <span className="tnum">
                <Clock size={12} strokeWidth={1.75} aria-hidden />
                in the background after {Math.round(view.timeoutMs / 1000)}s
              </span>
            ) : null}
            {ws?.branch && request.tool === 'shell' ? (
              <span>
                <GitBranch size={12} strokeWidth={1.75} aria-hidden />
                <code>{ws.branch}</code>
              </span>
            ) : null}
            {view.background ? <span>background job</span> : null}
          </div>
        ) : null}
        {ask ? (
          <div className="tx-ask-panel">
            {ask.options.length > 0 ? (
              <div className="tx-ask-options" role="group" aria-label="Answers" tabIndex={-1}>
                {ask.options.map((opt, i) => (
                  <button
                    key={`${i}:${opt}`}
                    type="button"
                    disabled={!!busy}
                    className="tx-ask-opt-btn"
                    aria-keyshortcuts={i < 9 ? String(i + 1) : undefined}
                    onClick={() => sendAnswer(opt)}
                  >
                    {i < 9 ? (
                      <span className="tx-ask-opt-num tnum" aria-hidden>
                        {i + 1}
                      </span>
                    ) : null}
                    <span className="tx-ask-opt-label">{opt}</span>
                  </button>
                ))}
              </div>
            ) : null}
            {ask.allowCustom ? (
              <div className="tx-ask-input-row">
                <input
                  ref={answerRef}
                  type="text"
                  value={answer}
                  disabled={!!busy}
                  aria-label={ask.options.length ? 'Your own answer' : 'Your answer'}
                  onChange={(e) => setAnswer(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.nativeEvent.isComposing && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
                      e.preventDefault();
                      sendAnswer(answer);
                    }
                  }}
                  placeholder={ask.options.length > 0 ? 'Or type your own answer…' : 'Type your answer…'}
                  className="tx-perm-note-input"
                />
                <Button size="sm" variant="primary" disabled={!!busy || !answer.trim()} onClick={() => sendAnswer(answer)}>
                  Answer
                </Button>
              </div>
            ) : null}
          </div>
        ) : null}
        <div className="tx-perm-actions">
          {!ask ? (
            <Button variant="primary" kbd={k('Enter')} disabled={!!busy} onClick={() => void respond('allow_once')}>
              Allow once
            </Button>
          ) : null}
          {request.pattern && !ask && request.pattern === '*' && request.tool.startsWith('mcp__') ? (
            // An MCP tool: "always" means this tool with any arguments.
            <Tooltip content={<span className="font-mono">{request.tool}</span>} side="top">
              <Button variant="secondary" kbd={k('A')} disabled={!!busy} onClick={() => void respond('allow_always')} aria-label={`Always allow ${request.tool}`}>
                Always allow this tool
              </Button>
            </Tooltip>
          ) : request.pattern && !ask ? (
            <Tooltip content={<span className="font-mono">{request.pattern}</span>} side="top">
              <Button variant="secondary" kbd={k('A')} disabled={!!busy} onClick={() => void respond('allow_always')} aria-label={`Always allow ${request.pattern}`}>
                Always allow <code className="tx-perm-pattern">{middleEllipsis(request.pattern, narrow ? 20 : 32)}</code>
              </Button>
            </Tooltip>
          ) : null}
          {!ask
            ? (request.always_options ?? []).map((o) => (
                <Tooltip key={o.pattern} content={<span className="font-mono">{o.pattern}</span>} side="top">
                  <Button variant="secondary" disabled={!!busy} onClick={() => void respond('allow_always', undefined, o.pattern)}>
                    {o.label}
                  </Button>
                </Tooltip>
              ))
            : null}
          {ask ? (
            <Tooltip content="The agent goes on without an answer" side="top">
              <Button variant="ghost" kbd={k('D')} disabled={!!busy} onClick={dismiss}>
                Dismiss
              </Button>
            </Tooltip>
          ) : (
            <Button variant="danger" kbd={k('D')} disabled={!!busy} onClick={() => void respond('deny')}>
              Deny
            </Button>
          )}
          <span className="flex-1" />
          {error ? (
            <span className="tx-perm-error" role="status">
              {error}
            </span>
          ) : null}
          {!ask ? (
            <Tooltip content="Deny with a note" shortcut={primary || cardFocus ? (bareLetters ? 'N' : 'Alt N') : undefined} side="top">
              <button type="button" aria-label="Deny with a note" aria-expanded={noteOpen} className="tx-icon-btn" onClick={() => (noteOpen ? setNoteOpen(false) : openNote())}>
                <MessageSquare size={14} strokeWidth={1.75} aria-hidden />
              </button>
            </Tooltip>
          ) : null}
        </div>
        {noteOpen && !ask ? (
          <div className="tx-perm-note">
            <input
              ref={noteRef}
              value={note}
              onChange={(e) => setNote(e.target.value)}
              onKeyDown={onNoteKey}
              placeholder="Tell the agent why, or what to do instead"
              aria-label="Note for the agent"
              className="tx-perm-note-input"
            />
            <Button size="sm" variant="danger" disabled={!!busy} onClick={() => void respond('deny', note)}>
              Deny with note
            </Button>
          </div>
        ) : null}
      </section>
      {variant === 'tray' && moreCount > 0 ? <div className="tx-perm-deck" aria-hidden /> : null}
    </div>
  );
}
