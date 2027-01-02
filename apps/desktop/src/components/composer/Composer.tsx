import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent } from 'react';
import {
  estimateComposerTokens,
  isCompacting,
  pasteAttachments,
  pickAttachments,
  promoteQueued,
  removeAttachment,
  removeQueued,
  respondPermission,
  restoreAttachmentMetas,
  retryAttachment,
  attachmentDrafts,
  sendComposer,
  useAppSettings,
  useAttachmentDrafts,
  useCompacting,
  useFeature,
  useFileSearch,
  usePendingPermissions,
  useDaemonFeature,
  useQueued,
  useRunningAgentCount,
  useSession,
} from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { getMcpPrompt } from '@/lib/mcp';
import { expandTemplate } from '@/lib/uriTemplate';
import { FEATURE_ABORT_KEEP_AGENTS, type Delivery, type FileEntry, type ModelRef, type PermissionRequest, type SessionId } from '@/lib/protocol/types';
import { parseAskUser } from '@/lib/tools';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { requestStop } from '../app/GlobalShortcuts';
import { steerTarget } from '../dock/QueuedTab';
import { goHome, HOME_CWD_KEY, HOME_MODE_MENU_KEY, MODE_MENU_KEY, openModelPicker, openPalette, QUEUE_EDIT_KEY, RENAME_KEY, useActivePane, type PaneId } from '../app/route';
import { startCompaction } from '../app/compaction';
import { pushToast } from '../app/toastStore';
import { askAnswerKey } from '../transcript';
import { useAgentModels } from '../models/agentModels';
import { AttachmentChips } from './AttachmentChips';
import { caretCoords } from './caret';
import { COMMAND_INFO, CommandPopover, filterCommands, promptCommands, SLASH_COMMANDS, type SlashCommandItem } from './CommandPopover';
import { ComposerToolbar } from './ComposerToolbar';
import { forkWholeSession, rewindLastTurn } from '../transcript/messageActions';
import { nextEffort } from './EffortSegment';
import { exportTranscript } from './exportTranscript';
import { McpForm, mcpFormKey, nextFormId, type McpFormState } from './McpForm';
import { useMatchingResources, useMcpContext, type ResourceRow } from './mcpContext';
import { MENTION_LIMIT, MentionPopover, POPOVER_W, type PopoverAnchor } from './MentionPopover';
import { PromptHelperPanel, startOptimize, usePromptHelperPanel } from './PromptHelper';
import { draftKey, pendingQuestion, sendFromComposer, showNotes, startSession } from './send';
import { SendControls } from './SendControls';
import { useComposerTarget } from './target';
import { TextOnlyWarning } from './TextOnlyWarning';
import { applyMention, detectMention, detectSlash, isMentionPending, type MentionTrigger } from './triggers';

export interface ComposerProps {
  /** The session this composer sends to; null = Home (creates the session on send). */
  sessionId: SessionId | null;
  /** Home variant: larger input (min 72 px) and the permission-mode button next to Send. */
  variant?: 'dock' | 'home';
  pane?: PaneId;
}

const NO_MODELS: readonly ModelRef[] = [];

type Trigger = { kind: 'mention'; m: MentionTrigger } | { kind: 'slash'; query: string };

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** uiState key: a chat's message that is on its way (waiting for uploads, resources or the daemon). */
const sendingKey = (composerKey: string) => `composer-sending:${composerKey}`;

/** The last part of an address, readable: what sets one filled-in template apart from another. */
function decodeTail(uri: string): string {
  const tail = uri.replace(/[/?#]+$/, '').split(/[/:?#]/).pop() ?? '';
  try {
    return decodeURIComponent(tail);
  } catch {
    return tail;
  }
}

/**
 * The composer text as the answer to a pending question: the text itself, or (when the question
 * takes only its options) the option it names, by text or by number; null when it names none.
 */
export function composerAnswer(text: string, req: PermissionRequest): string | null {
  const spec = parseAskUser(req);
  if (spec.allowCustom) return text;
  const byText = spec.options.find((o) => o.toLowerCase() === text.toLowerCase());
  if (byText) return byText;
  return /^[1-9]$/.test(text) ? (spec.options[Number(text) - 1] ?? null) : null;
}

/**
 * Composer (DESIGN.md §6.14): radius 18, raised, border, composer shadow, 10 px padding; attachment
 * chips · text-only warning · auto-growing textarea (14/1.6, 44 px → 40 % of the window) · toolbar.
 * Keys: Enter send (running: into the turn at its next step, or queued: Settings › Keyboard), Ctrl Enter
 * steer now (idle: send; a long command moves to the background), Ctrl Shift Enter interrupt, Shift Enter
 * new line, Esc stop (double Esc after 60 s), ↑ on empty edits the last queued message, IME
 * composition never sends. Paste of images adds chips; `@` and `/` open caret-anchored popovers.
 * The draft lives in uiState (`draft:<session>`), so the composer re-renders only on its own input.
 */
export function Composer({ sessionId, variant = 'dock', pane = 'main' }: ComposerProps) {
  // In split view only the active pane's mode menu answers Ctrl Shift M.
  const activePane = useActivePane();
  const target = useComposerTarget(sessionId);
  const agentModels = useAgentModels(sessionId ? 'session' : 'home', sessionId);
  const key = target.key;
  const session = useSession(sessionId);
  const [draft, setDraft] = useUiValue<string>(draftKey(key), '');
  const drafts = useAttachmentDrafts(key);
  const queued = useQueued(sessionId);
  const listFiles = useFeature('list_files');
  // "Steer now" (Ctrl Enter in an empty composer while running): promote_queued, or its fallback.
  // Both hooks run on every render (a short-circuit `||` between them skipped the second one until
  // the probe said promote_queued is unsupported, changing the hook count: a render crash on daemons
  // without promote_queued).
  const promoteFeature = useFeature('promote_queued');
  const removeFeature = useFeature('remove_queued');
  const compactFeature = useFeature('compact_session');
  const forkFeature = useFeature('fork_session');
  const optimizeFeature = useFeature('start_prompt_helper');
  const helperPanel = usePromptHelperPanel(key);
  const [mcpForm, setMcpForm] = useUiValue<McpFormState | null>(mcpFormKey(key), null);
  const mcpWhere = { sessionId, cwd: target.cwd };
  // Per session in the store (inspector, palette and every composer of the session agree).
  const compacting = useCompacting(sessionId);
  // The session's active request when it is a question (ask_user): Enter sends the text as its
  // answer. Same selector as the hint row (send.ts `pendingQuestion`).
  const question = pendingQuestion(usePendingPermissions(sessionId ?? ''));
  const canSteer = promoteFeature !== false || removeFeature !== false;
  const joins = useAppSettings().enterWhileRunning === 'steer';
  const taRef = useRef<HTMLTextAreaElement>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const composing = useRef(false);
  const pendingCaret = useRef<number | null>(null);
  const [trigger, setTrigger] = useState<Trigger | null>(null);
  // Esc dismisses the popover of the token being typed until the trigger changes (ref: read by
  // handlers that may run with a stale closure, e.g. React's synthesized onSelect after keydown).
  const dismissed = useRef<string | null>(null);
  const lastSel = useRef('');
  /** Enter was pressed on this @ query while its results were pending: pick the first match when they land. */
  const pendingPick = useRef<string | null>(null);
  const [active, setActive] = useState(0);
  const [anchor, setAnchor] = useState<PopoverAnchor>({ left: 0, bottom: 0 });
  // One send at a time per chat (not per pane: this component stays when another chat opens in it):
  // a second Enter while uploads finish must not send the same attachments twice (the chips clear
  // only once the first send went through). 'busy' shows it on the button.
  const [sending, setSending] = useUiValue<'quiet' | 'busy' | null>(sendingKey(key), null);
  const isSending = () => getUiValue(sendingKey(key), null) !== null;
  const listId = useId();

  const running = target.running;
  const live = drafts.filter((d) => d.status !== 'error');
  const uploading = drafts.some((d) => d.status === 'uploading');
  const hasDraft = draft.trim().length > 0 || live.length > 0;
  const imageCount = live.filter((d) => d.kind === 'image').length;
  const tokens = useMemo(() => estimateComposerTokens(draft, drafts), [draft, drafts]);

  // --- popovers --------------------------------------------------------------------------
  const mentionQuery = trigger?.kind === 'mention' && listFiles !== false ? trigger.m.query : null;
  const files = useFileSearch(mentionQuery, { sessionId: sessionId ?? undefined, cwd: sessionId ? undefined : target.cwd ?? undefined });
  const mcp = useMcpContext(trigger !== null, mcpWhere);
  const resources = useMatchingResources(mcp, mentionQuery);
  const commands = useMemo<SlashCommandItem[]>(() => {
    if (trigger?.kind !== 'slash') return [];
    const noSession = sessionId ? null : 'Start the session first';
    const items: SlashCommandItem[] = SLASH_COMMANDS.filter((c) => c !== '/effort' || (target.modelInfo?.effort_levels.length ?? 0) > 0).map((c) => ({
      command: c,
      ...COMMAND_INFO[c],
      disabled:
        c === '/rename' || c === '/export'
          ? noSession
          : c === '/clear-queue'
            ? noSession ?? (queued.length ? null : 'Nothing is queued')
            : c === '/fork' || c === '/rewind'
              ? forkFeature === false
                ? 'Not supported by this daemon yet'
                : noSession ?? (session && session.message_count === 0 ? 'Nothing here yet' : null)
              : c === '/optimize'
                ? optimizeFeature === false
                  ? 'Not supported by this daemon yet'
                  : null
              : c === '/compact'
              ? compactFeature === false
                ? 'Not supported by this daemon yet'
                : noSession ??
                  (compacting ? 'Already compacting' : running ? 'Stop the turn before compacting' : session && session.message_count === 0 ? 'Nothing to compact yet' : null)
              : null,
    }));
    return filterCommands([...items, ...promptCommands(mcp.prompts)], trigger.query);
  }, [trigger, mcp.prompts, sessionId, queued.length, target.modelInfo, compactFeature, running, session, compacting, forkFeature, optimizeFeature]);
  const mentionOpen = mentionQuery !== null;
  const mentionPending = mentionOpen && isMentionPending(files, mentionQuery);
  const slashOpen = trigger?.kind === 'slash';
  const popoverOpen = mentionOpen || slashOpen;
  const fileCount = Math.min(files.files.length, MENTION_LIMIT);
  const itemCount = mentionOpen ? fileCount + resources.length : commands.length;

  useEffect(() => setActive(0), [trigger?.kind, mentionQuery, trigger?.kind === 'slash' ? trigger.query : null]);
  // A pending pick (Enter while "Searching…") resolves once the results for that query arrive;
  // a different query, Esc or blur cancels it, and no match never sends anything.
  useEffect(() => {
    if (pendingPick.current === null) return;
    if (mentionQuery !== pendingPick.current) {
      pendingPick.current = null;
      return;
    }
    if (mentionPending) return;
    pendingPick.current = null;
    const f = files.files[0];
    if (f && files.status === 'ready') pickMention(f);
    else if (resources[0]) pickResource(resources[0]);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- pickMention reads the current trigger
  }, [mentionPending, files.status, files.files, mentionQuery]);
  useEffect(() => {
    if (active >= itemCount && itemCount > 0) setActive(itemCount - 1);
  }, [active, itemCount]);

  const refreshTrigger = (value: string, caret: number) => {
    lastSel.current = `${caret}|${value}`;
    const slash = detectSlash(value, caret);
    const mention = slash ? null : detectMention(value, caret);
    const next: Trigger | null = slash ? { kind: 'slash', query: slash.query } : mention ? { kind: 'mention', m: mention } : null;
    if (next && dismissed.current === `${next.kind}:${next.kind === 'slash' ? 0 : next.m.start}`) {
      setTrigger(null);
      return;
    }
    if (!next) {
      dismissed.current = null;
      setTrigger(null);
      return;
    }
    setTrigger(next);
    const el = taRef.current;
    const box = boxRef.current;
    if (el && box) {
      const start = next.kind === 'mention' ? next.m.start : 0;
      const c = caretCoords(el, start);
      const taTop = el.offsetTop;
      const left = Math.min(el.offsetLeft + c.left - 8, box.clientWidth - POPOVER_W);
      const bottom = box.clientHeight - (taTop + c.top) + 6;
      setAnchor({ left: Math.max(0, left), bottom });
    }
  };

  // --- auto-grow -------------------------------------------------------------------------
  useLayoutEffect(() => {
    const el = taRef.current;
    if (!el) return;
    const box = boxRef.current;
    // Lock the composer box's height during the `height = 'auto'` measurement pass so the outer
    // flex container (`Stage` -> `Transcript` + `Dock`) never undergoes an intermediate layout reflow
    // while `el` is set to 'auto'. This prevents Chromium from clamping `.tx-scroller.scrollTop` and
    // shaking the transcript on each keystroke.
    const prevBoxH = box ? box.offsetHeight : 0;
    if (box && prevBoxH > 0) box.style.height = `${prevBoxH}px`;
    el.style.height = 'auto';
    const max = Math.round(window.innerHeight * 0.4);
    // +1: scrollHeight rounds down at fractional zoom (125 %, 150 %), which would show a scrollbar
    // for the last line.
    const h = Math.min(el.scrollHeight + 1, max);
    el.style.height = `${h}px`;
    el.style.overflowY = el.scrollHeight > max ? 'auto' : 'hidden';
    if (box && prevBoxH > 0) box.style.height = '';
    if (pendingCaret.current !== null) {
      el.setSelectionRange(pendingCaret.current, pendingCaret.current);
      pendingCaret.current = null;
    }
  }, [draft, variant]);

  // Focus the composer when its session opens (unless focus is in another field).
  useEffect(() => {
    const ae = document.activeElement;
    if (!ae || ae === document.body || variant === 'home') taRef.current?.focus({ preventScroll: true });
  }, [sessionId, variant]);

  // --- actions ---------------------------------------------------------------------------
  // Progress shows in the hint row and the inspector (per session); the daemon's notice reports the result.
  const runCompact = (sid: SessionId, focus?: string) => startCompaction(sid, focus);

  /** Send the composer text as the answer to the session's pending question. */
  const answerQuestion = (req: PermissionRequest, text: string) => {
    const answer = composerAnswer(text, req);
    if (answer === null) {
      pushToast({ kind: 'info', key: `answer:${req.id}`, title: 'Pick one of the answers', body: parseAskUser(req).options.join(' · '), ttl: 5000 });
      return;
    }
    setSending('quiet');
    setDraft('');
    setTrigger(null);
    void respondPermission(req.id, 'allow_once', answer)
      .then(() => setUiValue(askAnswerKey(req.id), ''))
      .catch((e) => {
        setDraft(text);
        pushToast({ kind: 'error', title: "Couldn't send the answer", body: errorText(e), ttl: 8000 });
      })
      .finally(() => setSending(null));
  };

  /** Opens the Optimize panel on `text`. The draft stays as it is until the user takes a result. */
  const optimize = (text: string) => {
    const attachments = live.map((d) => d.name);
    if (sessionId || target.cwd) {
      startOptimize({ composerKey: key, sessionId: sessionId ?? null, cwd: target.cwd ?? null, draft: text, attachments });
      return;
    }
    // A new chat with no folder yet: the helper needs to know which project it is about.
    void getBridge()
      .pickFolder({ title: 'Start a session in…' })
      .then((cwd) => {
        if (!cwd) return;
        setUiValue(HOME_CWD_KEY, cwd);
        startOptimize({ composerKey: key, sessionId: null, cwd, draft: text, attachments });
      });
  };

  /** "Use prompt": the result replaces the draft, and Undo brings the original back. */
  const takeOptimized = (text: string) => {
    const previous = draft;
    setDraft(text);
    pendingCaret.current = text.length;
    taRef.current?.focus();
    pushToast({ kind: 'info', title: 'Prompt replaced', ttl: 8000, actions: [{ label: 'Undo', onClick: () => setDraft(previous) }] });
  };

  /** "Send now": the result goes out as the message. Attachments of the draft ride along. */
  const sendOptimized = (text: string) => {
    setDraft('');
    if (sessionId) {
      void sendFromComposer(sessionId, text, 'queue').catch((e) => {
        setDraft(text);
        pushToast({ kind: 'error', title: "Couldn't send the message", body: errorText(e), ttl: 8000 });
      });
      return;
    }
    if (!target.cwd) {
      setDraft(text);
      return;
    }
    void startSession({ cwd: target.cwd, model: target.model, effort: target.effort, mode: target.mode, text }).catch((e) => {
      setDraft(text);
      pushToast({ kind: 'error', title: "Couldn't start the session", body: errorText(e), ttl: 8000 });
    });
  };

  const submit = (delivery: Delivery) => {
    const text = draft.trim();
    if (!text && !live.length) return;
    if (isSending()) {
      pushToast({ kind: 'info', key: sendingKey(key), title: 'Your last message is still being sent', body: text ? 'This one stays in the box: send it when that is done.' : undefined, ttl: 3000 });
      return;
    }
    if (!live.length) {
      // `/compact [focus]` typed out (the popover runs a bare /compact). No aliases: a message such
      // as "/summarize the README" is a prompt, not a command.
      const optimizeMatch = /^\/optimize(?:\s+([\s\S]*))?$/i.exec(text);
      if (optimizeMatch) {
        setTrigger(null);
        if (optimizeFeature === false) {
          pushToast({ kind: 'info', title: '/optimize is unavailable', body: 'Not supported by this daemon yet', ttl: 2500 });
          return;
        }
        const message = optimizeMatch[1]?.trim() ?? '';
        setDraft(message);
        if (message) optimize(message);
        else pushToast({ kind: 'info', title: 'Type your message first', body: 'Then click Optimize, or write /optimize followed by it.', ttl: 3500 });
        return;
      }
      const compactMatch = /^\/compact(?:\s+([\s\S]*))?$/i.exec(text);
      if (compactMatch) {
        if (!sessionId) {
          pushToast({ kind: 'info', title: '/compact is unavailable', body: 'Start the session first', ttl: 2500 });
          return;
        }
        if (compactFeature === false) {
          pushToast({ kind: 'info', title: '/compact is unavailable', body: 'Not supported by this daemon yet', ttl: 2500 });
          return;
        }
        if (running) {
          pushToast({ kind: 'info', title: '/compact is unavailable', body: 'Stop the turn before compacting', ttl: 2500 });
          return;
        }
        if (isCompacting(sessionId)) {
          pushToast({ kind: 'info', title: '/compact is unavailable', body: 'The session is already compacting', ttl: 2500 });
          return;
        }
        if (session && session.message_count === 0) {
          pushToast({ kind: 'info', title: '/compact is unavailable', body: 'Nothing to compact yet', ttl: 2500 });
          return;
        }
        setDraft('');
        setTrigger(null);
        runCompact(sessionId, compactMatch[1]?.trim() || undefined);
        return;
      }
    }
    // The session's actor is busy summarizing: the daemon would hold the message until it is done
    // (past the request timeout). Keep the draft and send afterwards.
    if (sessionId && isCompacting(sessionId)) {
      pushToast({ kind: 'info', key: `compacting:${sessionId}`, title: 'Compacting the context', body: 'Send when it is done; your message stays in the composer.', ttl: 3000 });
      return;
    }
    // A pending question: plain Enter answers it (Ctrl Enter still steers, Ctrl Shift Enter
    // interrupts). Commands and attachments are never an answer.
    if (sessionId && question && delivery === 'queue' && !live.length && text && !text.startsWith('/')) {
      answerQuestion(question, text);
      return;
    }
    setTrigger(null);
    setSending('quiet');
    if (sessionId) {
      if (uploading || live.some((d) => d.resource)) setSending('busy');
      // Plain Enter while codado works: into the running turn, without disturbing its commands.
      const join = running && joins && delivery === 'queue';
      void sendFromComposer(sessionId, text, join ? 'steer' : delivery, join)
        .catch((e) => pushToast({ kind: 'error', title: "Couldn't send the message", body: errorText(e), ttl: 8000 }))
        .finally(() => setSending(null));
      return;
    }
    void (async () => {
      try {
        let cwd = target.cwd;
        if (!cwd) {
          cwd = await getBridge().pickFolder({ title: 'Start a session in…' });
          if (!cwd) return;
          setUiValue(HOME_CWD_KEY, cwd);
        }
        setSending('busy');
        await startSession({ cwd, model: target.model, effort: target.effort, mode: target.mode, text });
      } catch (e) {
        pushToast({ kind: 'error', title: "Couldn't start the session", body: errorText(e), ttl: 8000 });
      } finally {
        setSending(null);
      }
    })();
  };

  // With agents running, Stop asks whether they stop too (a daemon that cannot keep them gets the plain Stop).
  const runningAgents = useRunningAgentCount(sessionId);
  const canKeepAgents = useDaemonFeature(FEATURE_ABORT_KEEP_AGENTS);
  const stop = (keepAgents = false) => {
    if (sessionId) requestStop(sessionId, { force: true, keepAgents });
  };

  const pickMention = (f: FileEntry) => {
    if (trigger?.kind !== 'mention') return;
    const el = taRef.current;
    const caret = el?.selectionStart ?? draft.length;
    const r = applyMention(draft, caret, trigger.m, f.is_dir ? `${f.path.replace(/[\\/]$/, '')}/` : f.path);
    if (el) lastSel.current = `${el.selectionStart}|${el.value}`;
    pendingCaret.current = r.caret;
    setDraft(r.text);
    setTrigger(null);
  };

  /** A server's resource becomes a chip (read when the message goes); a template first asks for its parts. */
  const pickResource = (r: ResourceRow) => {
    if (trigger?.kind !== 'mention') return;
    const el = taRef.current;
    const caret = el?.selectionStart ?? draft.length;
    const start = trigger.m.start;
    if (el) lastSel.current = `${el.selectionStart}|${el.value}`;
    pendingCaret.current = start;
    setDraft(draft.slice(0, start) + draft.slice(caret));
    setTrigger(null);
    if (r.kind === 'resource') attachmentDrafts.addResource(key, r.item);
    else setMcpForm({ kind: 'template', template: r.item, id: nextFormId(), values: {} });
  };

  const shownKey = useRef(key);
  shownKey.current = key;
  const closeMcpForm = () => {
    setMcpForm(null);
    // An answer may come when this pane shows another chat already.
    if (shownKey.current === key) taRef.current?.focus();
  };
  /** Whether a form is still open once its server answered: closing it means "never mind". */
  const stillOpen = (form: McpFormState) => {
    const now = getUiValue<McpFormState | null>(mcpFormKey(key), null);
    return now !== null && now.id === form.id;
  };

  /** "Edit first": the prompt goes into the message box, its files become chips. */
  const editPrompt = async (form: McpFormState, values: Record<string, string>) => {
    if (form.kind !== 'prompt') return;
    const p = await getMcpPrompt(mcpWhere, form.prompt.server, form.prompt.name, values);
    if (!stillOpen(form)) return;
    const typed = getUiValue<string>(draftKey(key), '').trim();
    setDraft(typed ? `${p.text}\n\n${typed}` : p.text);
    if (shownKey.current === key) pendingCaret.current = p.text.length;
    restoreAttachmentMetas(key, p.attachments);
    showNotes(p.notes);
    closeMcpForm();
  };

  /**
   * The form's main button. A template's address becomes a chip. A prompt goes out as the
   * person's message, with the chips of the composer; what is typed in the box stays there.
   */
  const sendMcpForm = async (form: McpFormState, values: Record<string, string>) => {
    if (form.kind === 'template') {
      const t = form.template;
      const uri = expandTemplate(t.uri_template, values);
      const tail = decodeTail(uri);
      attachmentDrafts.addResource(key, { server: t.server, uri, name: tail ? `${t.name} ${tail}` : t.name, mime: t.mime, size: null });
      closeMcpForm();
      return;
    }
    if (sessionId && isCompacting(sessionId)) throw new Error('Compacting the context: send when it is done.');
    const oneAtATime = () => {
      if (isSending()) throw new Error('Your last message is still being sent. Try again when that is done.');
    };
    oneAtATime();
    let cwd = target.cwd;
    if (!sessionId && !cwd) {
      cwd = await getBridge().pickFolder({ title: 'Start a session in…' });
      if (!cwd) return;
      setUiValue(HOME_CWD_KEY, cwd);
    }
    const p = await getMcpPrompt(sessionId ? mcpWhere : { cwd }, form.prompt.server, form.prompt.name, values);
    if (!stillOpen(form)) return;
    oneAtATime();
    setSending('quiet');
    try {
      restoreAttachmentMetas(key, p.attachments);
      showNotes(p.notes);
      setMcpForm(null);
      const typed = getUiValue<string>(draftKey(key), '');
      try {
        if (sessionId) {
          const join = running && joins;
          showNotes((await sendComposer(sessionId, p.text, { delivery: join ? 'steer' : 'queue', keepTools: join })).notes);
        } else {
          // In the box until the session exists: a session that cannot be created loses nothing.
          setDraft(typed ? `${p.text}\n\n${typed}` : p.text);
          const sid = await startSession({ cwd: cwd!, model: target.model, effort: target.effort, mode: target.mode, text: p.text });
          if (typed) setUiValue(draftKey(sid), typed);
        }
      } catch (e) {
        // The prompt is not lost: it waits in the message box (a new session keeps it in its own).
        if (sessionId) {
          const cur = getUiValue<string>(draftKey(key), '');
          setDraft(cur ? `${p.text}\n\n${cur}` : p.text);
        } else if (!getUiValue<string>(draftKey(key), '')) setDraft(typed);
        pushToast({ kind: 'error', title: "Couldn't send the prompt", body: errorText(e), ttl: 8000 });
      }
      if (shownKey.current === key) taRef.current?.focus();
    } finally {
      setSending(null);
    }
  };

  const runCommand = (item: SlashCommandItem) => {
    const el = taRef.current;
    if (el) lastSel.current = `${el.selectionStart}|${el.value}`;
    setDraft('');
    setTrigger(null);
    if (item.prompt) {
      setMcpForm({ kind: 'prompt', prompt: item.prompt, id: nextFormId(), values: {} });
      return;
    }
    switch (item.command) {
      case '/new':
        goHome(target.cwd);
        return;
      case '/model':
        openModelPicker('composer', sessionId ? 'session' : 'home');
        return;
      case '/effort': {
        const next = nextEffort(target.modelInfo, target.effort);
        if (next) target.setEffort(next);
        return;
      }
      case '/mode':
        setUiValue(sessionId ? MODE_MENU_KEY : HOME_MODE_MENU_KEY, true);
        return;
      case '/rename':
        if (sessionId) setUiValue(RENAME_KEY, sessionId);
        return;
      case '/clear-queue':
        if (sessionId) for (const q of queued) void removeQueued(sessionId, q.id).catch((e) => console.warn('[codado] remove queued failed', e));
        return;
      case '/export':
        if (session && !exportTranscript(session)) pushToast({ kind: 'info', title: 'Nothing to export yet', ttl: 2500 });
        return;
      case '/compact':
        if (sessionId) runCompact(sessionId);
        return;
      case '/fork':
        if (sessionId) void forkWholeSession(sessionId);
        return;
      case '/rewind':
        if (sessionId) void rewindLastTurn(sessionId);
        return;
      case '/optimize':
        pushToast({ kind: 'info', title: 'Type your message first', body: 'Then click Optimize, or write /optimize followed by it.', ttl: 3500 });
        return;
    }
  };

  const insertAtCaret = (text: string) => {
    const el = taRef.current;
    const start = el?.selectionStart ?? draft.length;
    const end = el?.selectionEnd ?? draft.length;
    const next = draft.slice(0, start) + text + draft.slice(end);
    pendingCaret.current = start + text.length;
    setDraft(next);
    el?.focus();
    // Open the popover for what was inserted.
    requestAnimationFrame(() => refreshTrigger(next, start + text.length));
  };

  // --- keyboard ----------------------------------------------------------------------------
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (composing.current || e.nativeEvent.isComposing || e.keyCode === 229) return;
    const mod = e.ctrlKey || e.metaKey;
    if (popoverOpen) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        if (itemCount) setActive((a) => (a + (e.key === 'ArrowDown' ? 1 : -1) + itemCount) % itemCount);
        return;
      }
      if ((e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey && !mod && !e.altKey) {
        if (mentionOpen) {
          const f = active < fileCount ? files.files[active] : undefined;
          if (f) {
            e.preventDefault();
            pickMention(f);
            return;
          }
          // A resource, unless files for what was typed may still come before it.
          const r = mentionPending && active === 0 ? undefined : resources[active - fileCount];
          if (r) {
            e.preventDefault();
            pickResource(r);
            return;
          }
          // Results pending ("Searching…", no rows yet): never send the half-typed mention; Enter
          // picks the first match once the results arrive, Tab does nothing.
          if (mentionPending) {
            e.preventDefault();
            if (e.key === 'Enter') pendingPick.current = mentionQuery;
            return;
          }
          if (e.key === 'Tab') {
            e.preventDefault();
            return;
          }
          // Ready with no match (or an error): Enter sends as usual.
        }
        if (slashOpen) {
          const item = commands[active];
          if (item) {
            // A highlighted command is never sent as text: run it, or say why it is unavailable.
            e.preventDefault();
            if (!item.disabled) runCommand(item);
            else if (e.key === 'Enter') pushToast({ kind: 'info', title: `${item.command} is unavailable`, body: item.disabled, ttl: 2500 });
            return;
          }
          if (e.key === 'Tab') {
            e.preventDefault();
            return;
          }
          // "No matching command": Enter sends the text (a message may start with a path like /etc).
        }
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        dismissed.current = trigger ? `${trigger.kind}:${trigger.kind === 'slash' ? 0 : trigger.m.start}` : null;
        setTrigger(null);
        return;
      }
    }
    if (mod && e.shiftKey && e.key.toLowerCase() === 'o' && !e.altKey) {
      e.preventDefault();
      if (draft.trim() && !draft.trim().startsWith('/') && optimizeFeature !== false) optimize(draft.trim());
      return;
    }
    if (e.key === 'Enter' && !e.altKey) {
      // Ctrl (Shift) Enter on a highlighted slash command never sends it as text.
      if (mod && slashOpen && commands[active]) {
        e.preventDefault();
        return;
      }
      if (mod && e.shiftKey) {
        e.preventDefault();
        submit(running ? 'interrupt' : 'queue');
        return;
      }
      if (e.shiftKey) return;
      // Ctrl Enter in an empty composer while running: "Steer now" for the next queued message.
      if (mod && running && sessionId && !hasDraft && canSteer) {
        const next = steerTarget(queued);
        if (next) {
          e.preventDefault();
          void promoteQueued(sessionId, next.id).catch((err) => pushToast({ kind: 'error', title: "Couldn't steer the message", body: errorText(err), ttl: 6000 }));
          return;
        }
      }
      e.preventDefault();
      submit(mod && running ? 'steer' : 'queue');
      return;
    }
    if (e.key === 'Escape' && !mod && !e.shiftKey && !e.altKey) {
      // An open sheet (inspector, narrow sidebar) is the topmost layer: its own Esc closes it.
      if (document.querySelector('[data-sheet]')) return;
      if (running && sessionId) {
        e.preventDefault();
        requestStop(sessionId);
      }
      return;
    }
    if (e.key === 'ArrowUp' && !mod && !e.shiftKey && !e.altKey && !draft && sessionId && queued.length) {
      e.preventDefault();
      setUiValue(QUEUE_EDIT_KEY(sessionId), queued[queued.length - 1]!.id);
    }
  };

  const onPaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const dt = e.clipboardData;
    if (dt.files.length) {
      e.preventDefault();
      void pasteAttachments(key, dt.files, sessionId);
      return;
    }
    // No text and no files (e.g. a native screenshot in Electron): try the native clipboard image.
    if (!dt.types.includes('text/plain') && !dt.types.includes('text/html')) {
      e.preventDefault();
      void pasteAttachments(key, null, sessionId);
    }
  };

  const home = variant === 'home';
  const placeholder = compacting
    ? 'Compacting the context… you can send when it is done'
    : question
      ? 'Type your answer to the question above…'
      : running
        ? joins
          ? 'Add to this turn: read at the next step…'
          : 'Reply, or queue a message for after this turn…'
        : 'Describe a task, paste a screenshot, or type / for commands…';
  const activeId = popoverOpen && itemCount ? `${listId}-${active}` : undefined;

  return (
    <>
      {helperPanel ? (
        <PromptHelperPanel
          composerKey={key}
          sessionId={sessionId ?? null}
          cwd={target.cwd ?? null}
          state={helperPanel}
          attachments={live.map((d) => d.name)}
          onUse={takeOptimized}
          onSend={sendOptimized}
        />
      ) : null}
      {mcpForm ? (
        <McpForm
          key={`${key} ${mcpForm.id}`}
          state={mcpForm}
          where={mcpWhere}
          onChange={(values) => setMcpForm({ ...mcpForm, values })}
          onClose={closeMcpForm}
          onSend={(values) => sendMcpForm(mcpForm, values)}
          onEdit={(values) => editPrompt(mcpForm, values)}
        />
      ) : null}
      <div
      ref={boxRef}
      data-focus-zone={home ? 'home-composer' : `${pane}-composer`}
      className="ui-composer relative rounded-2xl border border-border bg-raised px-2.5 pt-2.5 pb-2 shadow-composer"
    >
      <AttachmentChips drafts={drafts} onRemove={(id) => removeAttachment(key, id)} onRetry={(id) => retryAttachment(key, id)} />
      <TextOnlyWarning model={target.modelInfo} effort={target.effort} imageCount={imageCount} onSwitch={(ref, eff) => target.setModel(ref, eff)} />
      <textarea
        ref={taRef}
        aria-label="Message"
        data-composer=""
        role={popoverOpen ? 'combobox' : undefined}
        aria-expanded={popoverOpen ? true : undefined}
        aria-controls={popoverOpen ? listId : undefined}
        aria-autocomplete={popoverOpen ? 'list' : undefined}
        aria-activedescendant={activeId}
        value={draft}
        rows={1}
        spellCheck
        placeholder={placeholder}
        onChange={(e) => {
          setDraft(e.target.value);
          refreshTrigger(e.target.value, e.target.selectionStart);
        }}
        onSelect={(e) => {
          // Caret moves (clicks, arrows) re-evaluate the trigger; React also synthesizes onSelect
          // after keydown, so skip when nothing moved since the last evaluation.
          const el = e.currentTarget;
          if (lastSel.current === `${el.selectionStart}|${el.value}`) return;
          if (popoverOpen || el.value.includes('@') || el.value.startsWith('/')) refreshTrigger(el.value, el.selectionStart);
          else lastSel.current = `${el.selectionStart}|${el.value}`;
        }}
        onBlur={() => setTrigger(null)}
        onCompositionStart={() => (composing.current = true)}
        onCompositionEnd={() => (composing.current = false)}
        onKeyDown={onKeyDown}
        onPaste={onPaste}
        className={cx(
          'ui-composer-input block w-full resize-none bg-transparent px-2 pt-0.5 pb-1.5 text-md leading-[1.6] text-fg outline-none placeholder:text-fg-3',
          home ? 'min-h-18' : 'min-h-11',
        )}
      />
      <ComposerToolbar
        model={target.model}
        modelInfo={target.modelInfo}
        effort={target.effort}
        tokens={tokens}
        // What Stop and Queue take beside the usual Send button.
        actionsExtra={running ? (hasDraft ? 145 : 45) + (canKeepAgents && runningAgents ? 16 : 0) : 0}
        mode={{ value: target.mode, menuKey: home ? HOME_MODE_MENU_KEY : pane === activePane ? MODE_MENU_KEY : `${MODE_MENU_KEY}:${pane}`, onChange: target.setMode }}
        showMention={listFiles !== false}
        onAttach={() => void pickAttachments(key, sessionId).catch((e) => pushToast({ kind: 'error', title: "Couldn't attach files", body: errorText(e), ttl: 6000 }))}
        onMention={() => insertAtCaret(draft && !/\s$/.test(draft.slice(0, taRef.current?.selectionStart ?? draft.length)) ? ' @' : '@')}
        onCommands={() => {
          if (!draft.trim()) insertAtCaret('/');
          else openPalette('actions');
        }}
        onOptimize={draft.trim() && !draft.trim().startsWith('/') && optimizeFeature !== false && !helperPanel ? () => optimize(draft.trim()) : undefined}
        onModel={() => openModelPicker('composer', sessionId ? 'session' : 'home')}
        agentModels={agentModels.supported ? agentModels.list : NO_MODELS}
        onAgentModels={() => openModelPicker('composer', sessionId ? 'session' : 'home', true)}
        onEffort={target.setEffort}
        actions={
          <SendControls
            running={running}
            hasDraft={hasDraft}
            uploading={uploading}
            busy={sending === 'busy' || !!compacting}
            answer={!!question && !live.length && !draft.trim().startsWith('/')}
            onSend={() => submit('queue')}
            runningAgents={canKeepAgents ? runningAgents : 0}
            onStop={stop}
          />
        }
      />
      {mentionOpen ? (
        <MentionPopover
          id={listId}
          query={trigger?.kind === 'mention' ? trigger.m.query : ''}
          state={{ ...files, files: files.files.slice(0, MENTION_LIMIT) }}
          active={active}
          anchor={anchor}
          resources={resources}
          starting={mcp.starting}
          onActive={setActive}
          onPick={pickMention}
          onPickResource={pickResource}
        />
      ) : null}
      {slashOpen ? <CommandPopover id={listId} items={commands} active={active} anchor={anchor} starting={mcp.starting} onActive={setActive} onPick={runCommand} /> : null}
      </div>
    </>
  );
}

/** Focus the composer of a pane (F6 targets, "Reply" actions). */
export function focusComposer(pane: PaneId | 'home' = 'main'): void {
  const zone = pane === 'home' ? 'home-composer' : `${pane}-composer`;
  document.querySelector<HTMLTextAreaElement>(`[data-focus-zone="${zone}"] textarea`)?.focus();
}

/** Whether the composer of a session has text (permission hint row: "composer is empty"). */
export function composerHasText(composerKey: string): boolean {
  return getUiValue<string>(draftKey(composerKey), '').trim().length > 0;
}
