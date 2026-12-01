import { Check, ChevronDown, GitCompareArrows, Loader2, RotateCcw, Send, Sparkles, Square, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  abort,
  closePromptHelper,
  holdPromptHelper,
  retryTurn,
  sendMessage,
  startPromptHelper,
  useMessage,
  useMessageIds,
  useModels,
  useSession,
} from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import { formatCost, modelLabel } from '@/lib/format';
import { adaptMessage, answersMessage, parseHelperText, SKIP_QUESTIONS_MESSAGE, type HelperOutput, type HelperQuestion } from '@/lib/promptHelper';
import type { Message, MessageId, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { toolTarget, toolVerb } from '@/lib/tools';
import { Button, cx, Menu } from '../common';
import { pushToast } from '../app/toastStore';

/** The panel of one composer. `error`: the helper could not start. */
export interface HelperPanelState {
  helperId: SessionId | null;
  model: string | null;
  /** The draft it started from (Compare; Undo after "Use prompt"). */
  original: string;
  error: string | null;
}

const panelKey = (composerKey: string) => `prompt-helper:${composerKey}`;
/** The model the user picked for helpers; null lets the daemon choose. Kept across restarts. */
const MODEL_STORE_KEY = 'codado.promptHelperModel';

function pickedModel(): string | null {
  try {
    return localStorage.getItem(MODEL_STORE_KEY);
  } catch {
    return null;
  }
}

function pickModel(model: string | null): void {
  try {
    if (model) localStorage.setItem(MODEL_STORE_KEY, model);
    else localStorage.removeItem(MODEL_STORE_KEY);
  } catch {
    /* a convenience: without storage it is picked again next time */
  }
}

export function usePromptHelperPanel(composerKey: string): HelperPanelState | null {
  return useUiValue<HelperPanelState | null>(panelKey(composerKey), null)[0];
}

export interface StartOptimizeRequest {
  composerKey: string;
  sessionId: SessionId | null;
  cwd: string | null;
  draft: string;
  attachments: readonly string[];
  model?: string | null;
}

/** Opens the panel and starts a helper on the draft. The draft itself is not touched. */
export function startOptimize(req: StartOptimizeRequest): void {
  const key = panelKey(req.composerKey);
  const previous = getUiValue<HelperPanelState | null>(key, null);
  if (previous?.helperId) void closePromptHelper(previous.helperId).catch(() => {});
  const model = req.model === undefined ? pickedModel() : req.model;
  setUiValue<HelperPanelState | null>(key, { helperId: null, model, original: req.draft, error: null });
  void startPromptHelper({ sessionId: req.sessionId, cwd: req.cwd, draft: req.draft, attachments: req.attachments, model }).then(
    (r) => {
      if (!getUiValue<HelperPanelState | null>(key, null)) {
        // Closed while it started.
        if (r) void closePromptHelper(r.helper_id).catch(() => {});
        return;
      }
      if (!r) {
        setUiValue<HelperPanelState | null>(key, { helperId: null, model, original: req.draft, error: 'The running daemon does not support this yet. Restart it to update.' });
        return;
      }
      setUiValue<HelperPanelState | null>(key, { helperId: r.helper_id, model: r.model, original: req.draft, error: null });
    },
    (e: unknown) => setUiValue<HelperPanelState | null>(key, { helperId: null, model, original: req.draft, error: e instanceof Error ? e.message : String(e) }),
  );
}

function closePanel(composerKey: string): void {
  const key = panelKey(composerKey);
  const state = getUiValue<HelperPanelState | null>(key, null);
  setUiValue<HelperPanelState | null>(key, null);
  if (state?.helperId) void closePromptHelper(state.helperId).catch((e) => console.warn('[codado] close helper failed', e));
}

/** The helper's newest answer: the last assistant message that has not been replaced by a retry. */
function useLastAnswer(helperId: SessionId, ids: readonly MessageId[]): Message | undefined {
  const lastId = ids[ids.length - 1];
  const last = useMessage(helperId, lastId ?? '');
  return last?.role === 'assistant' && !last.discarded ? last : undefined;
}

function answerText(m: Message | undefined): string {
  if (!m) return '';
  let out = '';
  for (const p of m.parts) if (p.type === 'text') out += p.text;
  return out;
}

/** What the helper is doing while no text streams. */
function doing(m: Message | undefined, cwd: string | undefined): string {
  const call = m ? [...m.parts].reverse().find((p) => p.type === 'tool_call') : undefined;
  if (call?.type === 'tool_call') return `${toolVerb(call.name, call.state)} ${toolTarget(call, cwd)}`.trim();
  return 'Reading your chat…';
}

export interface PromptHelperPanelProps {
  composerKey: string;
  sessionId: SessionId | null;
  cwd: string | null;
  state: HelperPanelState;
  /** Replaces the composer's draft. */
  onUse(text: string): void;
  /** Sends `text` as the message. */
  onSend(text: string): void;
  attachments: readonly string[];
}

/**
 * The Optimize panel above the composer (docs/PROMPT_HELPER_PLAN.md): a quick side AI that knows the
 * chat turns a rough draft into a good prompt. It asks when it must; the user can use, send, edit or
 * adapt what it proposes. The composer's draft changes only on "Use prompt". Lane "composer".
 */
export function PromptHelperPanel({ composerKey, sessionId, cwd, state, onUse, onSend, attachments }: PromptHelperPanelProps) {
  const close = () => closePanel(composerKey);
  const models = useModels();
  const provider = state.model?.split('/')[0];
  const modelItems = useMemo(() => {
    const own = models.filter((m) => m.supports_tools && (!provider || m.provider === provider));
    const restart = (model: string | null) => {
      pickModel(model);
      startOptimize({ composerKey, sessionId, cwd, draft: state.original, attachments, model });
    };
    return [
      { label: 'Choose automatically', checked: !pickedModel(), onSelect: () => restart(null) },
      'separator' as const,
      ...own.map((m) => ({ label: m.display_name || m.id, checked: pickedModel() === `${m.provider}/${m.id}`, onSelect: () => restart(`${m.provider}/${m.id}`) })),
    ];
  }, [models, provider, composerKey, sessionId, cwd, state.original, attachments]);
  const onKeyDownCapture = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key === 'Escape' && !e.defaultPrevented) {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  return (
    <section
      aria-label="Optimize prompt"
      data-prompt-helper
      onKeyDown={onKeyDownCapture}
      className="mb-2 flex max-h-[min(45vh,calc(100vh-420px))] flex-col rounded-2xl border border-border bg-raised shadow-composer"
    >
      <header className="flex h-9 shrink-0 items-center gap-1.5 border-b border-border-subtle px-3 text-xs text-fg-3">
        <Sparkles size={14} strokeWidth={1.75} className="text-accent" aria-hidden />
        <span className="font-semibold text-fg-2">Optimize prompt</span>
        <Menu
          label="Model for optimizing"
          items={modelItems}
          trigger={
            <button type="button" className="inline-flex min-w-0 items-center gap-1 rounded-md px-1.5 py-0.5 hover:bg-hover hover:text-fg" aria-label="Model for optimizing">
              <span className="truncate">{state.model ? modelLabel(models, state.model) : 'Quick model'}</span>
              <ChevronDown size={12} strokeWidth={2} aria-hidden />
            </button>
          }
        />
        <span className="flex-1" />
        {state.helperId ? <HelperCost helperId={state.helperId} /> : null}
        <button type="button" aria-label="Close" title="Close (Esc): your message stays as it is" onClick={close} className="tx-icon-btn">
          <X size={14} strokeWidth={1.75} aria-hidden />
        </button>
      </header>
      {state.error ? (
        <div className="p-3 text-sm text-fg-2">
          <p className="text-danger">{state.error}</p>
        </div>
      ) : state.helperId ? (
        <HelperBody key={state.helperId} helperId={state.helperId} original={state.original} cwd={cwd ?? undefined} composerKey={composerKey} onUse={onUse} onSend={onSend} />
      ) : (
        <Waiting label="Starting…" />
      )}
    </section>
  );
}

function HelperCost({ helperId }: { helperId: SessionId }) {
  const cost = useSession(helperId)?.usage.cost_usd ?? 0;
  return cost > 0 ? <span className="tnum mr-1">{formatCost(cost)}</span> : null;
}

function Waiting({ label, onStop }: { label: string; onStop?(): void }) {
  return (
    <div className="flex items-center gap-2 px-3 py-3 text-sm text-fg-3" role="status">
      <Loader2 size={14} strokeWidth={1.75} className="shrink-0 animate-spin" aria-hidden />
      <span className="min-w-0 truncate">{label}</span>
      <span className="flex-1" />
      {onStop ? (
        <button type="button" className="tx-link-btn" onClick={onStop}>
          <Square size={12} strokeWidth={1.75} aria-hidden />
          Stop
        </button>
      ) : null}
    </div>
  );
}

function HelperBody({ helperId, original, cwd, composerKey, onUse, onSend }: { helperId: SessionId; original: string; cwd?: string; composerKey: string; onUse(text: string): void; onSend(text: string): void }) {
  const session = useSession(helperId);
  const ids = useMessageIds(helperId);
  const answer = useLastAnswer(helperId, ids);
  useEffect(() => holdPromptHelper(helperId), [helperId]);
  // Right after a message the session may not say "running" yet; it has no answer to show either way.
  const running = isRunningStatus(session?.status) || !answer;
  const text = answerText(answer);
  const out = useMemo(() => parseHelperText(text), [text]);
  const send = (message: string) => void sendMessage(helperId, message).catch((e) => pushToast({ kind: 'error', title: "Couldn't reach the helper", body: e instanceof Error ? e.message : String(e), ttl: 6000 }));
  const stop = () => void abort(helperId).catch(() => {});

  if (!session) {
    return <p className="p-3 text-sm text-fg-2">This helper is gone (the daemon restarted). Close this and optimize again.</p>;
  }
  if (answer?.error || session.status === 'error') {
    return (
      <div className="flex items-start gap-2 p-3 text-sm">
        <p className="min-w-0 flex-1 text-danger">{answer?.error || 'The helper stopped with an error.'}</p>
        {answer ? (
          <Button size="sm" icon={<RotateCcw size={14} strokeWidth={1.75} />} onClick={() => void retryTurn(helperId, answer.id).catch(() => {})}>
            Try again
          </Button>
        ) : null}
      </div>
    );
  }
  if (out.prompt !== null) {
    return <Proposal key={answer?.id} out={out} streaming={running && !out.promptDone} running={running} original={original} onStop={stop} onAdapt={send} composerKey={composerKey} onUse={onUse} onSend={onSend} />;
  }
  if (out.questions.length) {
    return <Questions key={answer?.id} out={out} running={running} onSend={send} onStop={stop} />;
  }
  if (running) {
    return (
      <>
        {out.remark ? <p className="px-3 pt-2.5 text-sm whitespace-pre-wrap text-fg-2">{out.remark}</p> : null}
        <Waiting label={doing(answer, cwd)} onStop={stop} />
      </>
    );
  }
  // The model ignored the format: its answer is still something to use or reply to.
  return <Proposal key={answer?.id} out={{ ...out, prompt: out.remark, remark: '', promptDone: true }} streaming={false} running={false} original={original} onStop={stop} onAdapt={send} composerKey={composerKey} onUse={onUse} onSend={onSend} />;
}

function Questions({ out, running, onSend, onStop }: { out: HelperOutput; running: boolean; onSend(message: string): void; onStop(): void }) {
  const [answers, setAnswers] = useState<string[]>([]);
  const set = (i: number, v: string) => setAnswers((a) => Object.assign([...a], { [i]: v }));
  const anyAnswer = answers.some((a) => a?.trim());
  return (
    <>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-2.5">
        {out.remark ? <p className="text-sm whitespace-pre-wrap text-fg-2">{out.remark}</p> : null}
        {out.questions.map((q, i) => (
          <QuestionField key={i} question={q} value={answers[i] ?? ''} onChange={(v) => set(i, v)} />
        ))}
      </div>
      <footer className="flex shrink-0 flex-wrap items-center justify-end gap-1.5 border-t border-border-subtle px-3 py-2">
        {running ? (
          <button type="button" className="tx-link-btn mr-auto" onClick={onStop}>
            <Square size={12} strokeWidth={1.75} aria-hidden />
            Stop
          </button>
        ) : null}
        <Button size="sm" variant="ghost" disabled={running} onClick={() => onSend(SKIP_QUESTIONS_MESSAGE)}>
          Skip, use your best judgment
        </Button>
        <Button size="sm" variant="primary" disabled={running || !anyAnswer} onClick={() => onSend(answersMessage(out.questions, answers))}>
          Send answers
        </Button>
      </footer>
    </>
  );
}

function QuestionField({ question, value, onChange }: { question: HelperQuestion; value: string; onChange(v: string): void }) {
  const custom = !!value && !question.options.includes(value);
  return (
    <fieldset className="min-w-0">
      <legend className="mb-1 text-sm font-medium text-fg">{question.question}</legend>
      <div className="flex flex-wrap gap-1">
        {question.options.map((o) => (
          <button
            key={o}
            type="button"
            aria-pressed={value === o}
            onClick={() => onChange(value === o ? '' : o)}
            className={cx(
              'inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-xs transition-colors',
              value === o ? 'border-accent bg-accent-soft text-fg' : 'border-border text-fg-2 hover:bg-hover hover:text-fg',
            )}
          >
            {value === o ? <Check size={12} strokeWidth={2} aria-hidden /> : null}
            {o}
          </button>
        ))}
        <input
          aria-label={`Your own answer: ${question.question}`}
          placeholder="Or type your own…"
          value={custom ? value : ''}
          onChange={(e) => onChange(e.target.value)}
          className="h-6 min-w-32 flex-1 rounded-full border border-border-subtle bg-transparent px-2.5 text-xs text-fg outline-none placeholder:text-fg-3 focus:border-border"
        />
      </div>
    </fieldset>
  );
}

const QUICK_CHANGES = [
  { label: 'Shorter', message: 'Make it shorter.' },
  { label: 'More detail', message: 'Add more detail where it would help the agent.' },
] as const;

function Proposal({
  out,
  streaming,
  running,
  original,
  onStop,
  onAdapt,
  composerKey,
  onUse,
  onSend,
}: {
  out: HelperOutput;
  streaming: boolean;
  running: boolean;
  original: string;
  onStop(): void;
  onAdapt(message: string): void;
  composerKey: string;
  onUse(text: string): void;
  onSend(text: string): void;
}) {
  const proposed = out.prompt ?? '';
  const [edited, setEdited] = useState<string | null>(null);
  const [compare, setCompare] = useState(false);
  const [change, setChange] = useState('');
  const box = useRef<HTMLTextAreaElement>(null);
  const textValue = edited ?? proposed;
  // Follows the stream, then keeps the height of the whole prompt.
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight + 2, 320)}px`;
    if (streaming) el.scrollTop = el.scrollHeight;
  }, [textValue, streaming]);
  const adapt = (message: string) => {
    const instruction = message.trim();
    if (!instruction && edited === null) return;
    onAdapt(adaptMessage(instruction, edited));
    setChange('');
  };
  const finish = (act: (text: string) => void) => {
    const text = textValue.trim();
    if (!text) return;
    closePanel(composerKey);
    act(text);
  };
  const onChangeKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      adapt(change);
    }
  };
  return (
    <>
      <div className="min-h-0 flex-1 overflow-y-auto px-3 py-2.5">
        {out.remark ? <p className="mb-1.5 text-sm whitespace-pre-wrap text-fg-2">{out.remark}</p> : null}
        <textarea
          ref={box}
          aria-label="The proposed prompt"
          value={textValue}
          readOnly={streaming}
          spellCheck
          onChange={(e) => setEdited(e.target.value === proposed ? null : e.target.value)}
          className="block w-full resize-none rounded-lg border border-border-subtle bg-transparent px-2.5 py-2 text-sm leading-[1.55] text-fg outline-none focus:border-border"
        />
        {out.notes.length ? (
          <ul className="mt-1.5 list-disc space-y-0.5 pl-4 text-xs text-fg-3" aria-label="What it assumed">
            {out.notes.map((n, i) => (
              <li key={i}>{n}</li>
            ))}
          </ul>
        ) : null}
        {compare ? (
          <div className="mt-2 rounded-lg bg-hover px-2.5 py-2 text-xs whitespace-pre-wrap text-fg-2" aria-label="Your original message">
            {original}
          </div>
        ) : null}
      </div>
      <footer className="shrink-0 space-y-1.5 border-t border-border-subtle px-3 py-2">
        <div className="flex min-w-0 items-center gap-1">
          <input
            aria-label="What to change"
            placeholder={edited === null ? 'Tell it what to change…' : 'Polish my edits, or say what to change…'}
            value={change}
            disabled={running}
            onChange={(e) => setChange(e.target.value)}
            onKeyDown={onChangeKey}
            className="h-7 min-w-24 flex-1 rounded-md border border-border-subtle bg-transparent px-2 text-xs text-fg outline-none placeholder:text-fg-3 focus:border-border disabled:opacity-50"
          />
          {QUICK_CHANGES.map((q) => (
            <button key={q.label} type="button" disabled={running} className="tx-link-btn disabled:opacity-50" onClick={() => adapt(q.message)}>
              {q.label}
            </button>
          ))}
        </div>
        <div className="flex flex-wrap items-center justify-end gap-1.5">
          <button type="button" aria-pressed={compare} className={cx('tx-link-btn mr-auto', compare && 'text-fg')} onClick={() => setCompare(!compare)}>
            <GitCompareArrows size={12} strokeWidth={1.75} aria-hidden />
            Compare
          </button>
          {running ? (
            <button type="button" className="tx-link-btn" onClick={onStop}>
              <Square size={12} strokeWidth={1.75} aria-hidden />
              Stop
            </button>
          ) : null}
          <Button size="sm" disabled={streaming || !textValue.trim()} icon={<Send size={14} strokeWidth={1.75} />} onClick={() => finish(onSend)}>
            Send now
          </Button>
          <Button size="sm" variant="primary" disabled={streaming || !textValue.trim()} icon={<Check size={14} strokeWidth={1.75} />} onClick={() => finish(onUse)}>
            Use prompt
          </Button>
        </div>
      </footer>
    </>
  );
}
