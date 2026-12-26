import { CircleAlert, CirclePause, CircleStop, Info, RotateCcw, ShieldX, type LucideIcon } from 'lucide-react';
import { memo, useState, type ReactNode } from 'react';
import { getMessage, retryTurn, sendMessage, useCanRetryTurn, useMessage, useNotices, type Notice } from '@/lib/api';
import { formatClock, formatTokens } from '@/lib/format';
import type { Message, MessageId, SessionId } from '@/lib/protocol/types';
import { openSettings } from '../app/route';
import { Button, cx } from '../common';
import { CopyButton } from './CopyButton';
import type { EndReason } from './rows';

export interface EndFooterProps {
  sessionId: SessionId;
  /**
   * The turn's last assistant message (finish reason, error, usage), or its user message when the
   * turn ended before any answer (the error then comes from the turn's notice).
   */
  messageId: MessageId;
  reason: EndReason;
  /** Tool calls of the turn that ended `aborted`. */
  abortedTools: number;
  /** Last turn of the session: offers Retry / Continue / Resume. */
  last: boolean;
  /** The user message that started the turn (Retry resends it). */
  userMid: MessageId | null;
}

type Action = 'retry' | 'continue' | 'resume' | null;

interface EndView {
  tone: 'danger' | 'neutral';
  icon: LucideIcon;
  lead: ReactNode;
  detail: ReactNode;
  action: Action;
  copy: string | null;
}

/** Last moment the message shows activity (interrupted turns: "at 03:12"). */
function lastActivity(m: Message): number {
  let t = m.created_at;
  for (const p of m.parts) if (p.type === 'tool_call') t = Math.max(t, p.ended_at ?? p.started_at ?? 0);
  return t;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/**
 * Copy per finish reason (DESIGN.md §6.12). Pure. `m` is the user message when the turn ended
 * before any answer; `turnError` is then the error the daemon reported for the turn (a notice).
 */
export function endView(reason: EndReason, m: Message | undefined, abortedTools: number, turnError?: string | null): EndView {
  const beforeAnswer = m?.role === 'user';
  switch (reason) {
    case 'error': {
      const raw = beforeAnswer ? (turnError ?? null) : (m?.error ?? null);
      const err = (raw ?? (beforeAnswer ? 'the request could not be sent' : 'the provider returned an error')).trim().replace(/\.$/, '');
      if (beforeAnswer) return { tone: 'danger', icon: CircleAlert, lead: `Stopped before an answer: ${err}.`, detail: 'Nothing was lost; retry once that is fixed.', action: 'retry', copy: raw ?? err };
      return { tone: 'danger', icon: CircleAlert, lead: `Stopped: ${err}.`, detail: 'Nothing was lost; retry when the provider is back.', action: 'retry', copy: m?.error ?? err };
    }
    case 'interrupted': {
      const when = m ? formatClock(lastActivity(m)) : null;
      return {
        tone: 'neutral',
        icon: CirclePause,
        lead: when ? `Interrupted at ${when}` : 'Interrupted',
        detail: beforeAnswer
          ? 'when the daemon stopped, before the answer started.'
          : `when the daemon stopped.${abortedTools ? ` ${plural(abortedTools, 'tool')} marked aborted;` : ''} Partial text kept.`,
        action: 'resume',
        copy: null,
      };
    }
    case 'aborted':
      return { tone: 'neutral', icon: CircleStop, lead: 'Stopped by you', detail: abortedTools ? `· ${plural(abortedTools, 'tool')} aborted` : null, action: 'continue', copy: null };
    case 'length':
      return {
        tone: 'neutral',
        icon: Info,
        lead: 'Hit the output limit',
        detail: `${m?.usage ? `(${formatTokens(m.usage.output_tokens)} tokens). ` : ''}The answer may be cut off.`,
        action: 'continue',
        copy: null,
      };
    case 'content_filter':
      return { tone: 'neutral', icon: ShieldX, lead: "Blocked by the provider's content filter.", detail: null, action: null, copy: null };
    default:
      return { tone: 'neutral', icon: Info, lead: 'The turn ended unexpectedly.', detail: m?.error ?? null, action: 'retry', copy: m?.error ?? null };
  }
}

/** The provider an error says has no key, or null (`missing_key_error` in codado-provider). */
export function missingKeyProvider(error: string | null): string | null {
  return /\bprovider ([a-z0-9-]+): no API key\b/.exec(error ?? '')?.[1] ?? null;
}

const LABEL: Record<Exclude<Action, null>, string> = { retry: 'Retry', continue: 'Continue', resume: 'Resume' };

/** The newest error notice raised since the turn started (clock slack: the daemon stamps the message). */
export function turnErrorNotice(notices: readonly Notice[], since: number): string | null {
  for (let i = notices.length - 1; i >= 0; i--) {
    const n = notices[i]!;
    if (n.at < since - 2_000) break;
    if (n.level === 'error') return n.message;
  }
  return null;
}

/**
 * End-of-turn footer (DESIGN.md §6.12, radius 10, 36 px min): error (danger-soft + border,
 * "Stopped: provider 429, retries exhausted." + Retry + Copy error), interrupted by a daemon restart
 * (sunken, + Resume), stopped by the user (+ Continue), output limit (+ Continue), content filter
 * (no retry). Actions only on the session's last turn. Lane "transcript".
 */
export const EndFooter = memo(function EndFooter({ sessionId, messageId, reason, abortedTools, last, userMid }: EndFooterProps) {
  const m = useMessage(sessionId, messageId);
  const notices = useNotices(sessionId);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const view = endView(reason, m, abortedTools, m?.role === 'user' ? turnErrorNotice(notices, m.created_at) : null);
  const Icon = view.icon;
  const action = last ? view.action : null;
  const keyless = last && reason === 'error' ? missingKeyProvider(view.copy) : null;
  // `retry_turn` (PROTOCOL_ADDITIONS §13) re-runs a failed or stopped turn without a duplicate
  // message, and a turn stopped while its tools ran simply goes on: Retry, Continue and Resume all
  // use it when it applies; otherwise Continue/Resume send a short message.
  const viaRetry = useCanRetryTurn(sessionId) && last;
  const canRetry = action !== 'retry' || !!userMid || viaRetry;
  const run = async () => {
    if (!action) return;
    setBusy(true);
    setFailed(null);
    try {
      if (viaRetry) await retryTurn(sessionId, userMid);
      else if (action === 'retry' && userMid && getMessage(sessionId, userMid)) await retryTurn(sessionId, userMid);
      else await sendMessage(sessionId, action === 'resume' ? 'Continue from where you stopped.' : 'Continue.');
    } catch (e) {
      setFailed(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={cx('tx-end', view.tone === 'danger' ? 'is-danger' : 'is-neutral')} role={view.tone === 'danger' ? 'alert' : undefined}>
      <Icon size={14} strokeWidth={1.75} aria-hidden className="tx-end-icon" />
      <div className="tx-end-msg">
        <b>{view.lead}</b> {view.detail}
        {failed ? <span className="tx-end-fail"> Couldn't send: {failed}</span> : null}
      </div>
      {keyless ? (
        <Button size="sm" variant="primary" onClick={() => openSettings('providers', `provider-${keyless}`)}>
          Add a key
        </Button>
      ) : null}
      {action && canRetry ? (
        <Button size="sm" variant="secondary" disabled={busy} onClick={() => void run()} icon={action === 'retry' ? <RotateCcw size={13} strokeWidth={1.75} aria-hidden /> : undefined}>
          {LABEL[action]}
        </Button>
      ) : null}
      {view.copy ? <CopyButton text={view.copy} iconOnly label="Copy error" /> : null}
    </div>
  );
});
