import { ChevronRight, History } from 'lucide-react';
import { memo } from 'react';
import { useMessage } from '@/lib/api';
import { formatTokens } from '@/lib/format';
import type { MessageId, SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { Markdown } from './Markdown';

/** "Failed: provider 429" / "Stopped" / "Cut off" for a discarded attempt. Pure. */
export function discardedLabel(finish: string | null, error: string | null): string {
  if (finish === 'error') return error ? `Failed: ${error.trim().replace(/\.$/, '')}` : 'Failed';
  if (finish === 'aborted') return 'Stopped';
  return 'Cut off';
}

/**
 * A failed or stopped answer that `retry_turn` replaced (`Message.discarded`, PROTOCOL_ADDITIONS
 * §13): it stays in the history, so it reads as one quiet line, "Earlier attempt · Failed:
 * provider 429 · retried", like a finished thinking block; the chevron shows the partial text it
 * wrote (muted). Spend is not refunded, so its usage still counts in the turn footer.
 */
export const DiscardedAttempt = memo(function DiscardedAttempt({ sessionId, messageId }: { sessionId: SessionId; messageId: MessageId }) {
  const m = useMessage(sessionId, messageId);
  const [open, setOpen] = useUiValue(`tx:discarded:${messageId}`, false);
  if (!m) return null;
  const text = m.parts
    .filter((p) => p.type === 'text')
    .map((p) => (p as { text: string }).text)
    .join('\n\n')
    .trim();
  const label = discardedLabel(m.finish, m.error);
  const out = m.usage?.output_tokens ?? 0;
  return (
    <div className="tx-think tx-discarded">
      <button type="button" aria-expanded={text ? open : undefined} disabled={!text} onClick={() => setOpen(!open)} className="tx-think-toggle" title={m.error ?? undefined}>
        <History size={14} strokeWidth={1.75} aria-hidden />
        <span>Earlier attempt</span>
        <span aria-hidden className="text-faint">
          ·
        </span>
        <span className="tx-discarded-why">{label}</span>
        <span aria-hidden className="text-faint">
          ·
        </span>
        <span>retried</span>
        {out > 0 ? (
          <>
            <span aria-hidden className="text-faint">
              ·
            </span>
            <span className="tnum">{formatTokens(out)} out</span>
          </>
        ) : null}
        {text ? <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', open && 'is-open')} /> : null}
      </button>
      {open && text ? (
        <div className="tx-think-full animate-fade-in">
          <Markdown text={text} tone="muted" cacheKey={m} />
        </div>
      ) : null}
    </div>
  );
});
