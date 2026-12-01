import { ChevronRight, Sparkles } from 'lucide-react';
import { memo, type ReactNode } from 'react';
import { useNow } from '@/lib/api';
import { formatElapsed, formatTokens } from '@/lib/format';
import type { ReasoningPart } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { useStickOnCommit } from './context';
import { Markdown } from './Markdown';

export interface ThinkingBlockProps {
  part: ReasoningPart;
  /** Streaming now: shimmer head, 4-line muted tail with caret. */
  live: boolean;
  /** `Usage.reasoning_tokens` once the message finished (replaces the chars/4 estimate). */
  usageReasoningTokens: number | null;
  /** UI-state key for expanded/collapsed (`think:<messageId>:<index>`). */
  stateKey?: string;
  /** When the reasoning started (live elapsed seconds). */
  startedAt?: number | null;
}

export function thinkingKey(messageId: string, index: number): string {
  return `think:${messageId}:${index}`;
}

/** Only the tail is rendered while live (the clamp shows 4 lines); keeps per-frame work tiny. */
const LIVE_TAIL_CHARS = 900;

/** `code` spans in the live tail (cheap split, no markdown parse per frame). */
function withCode(text: string): ReactNode[] {
  const parts = text.split('`');
  return parts.map((p, i) => (i % 2 === 1 && i < parts.length - 1 ? <code key={i}>{p}</code> : p));
}

/**
 * Thinking (DESIGN.md §6.9). Live: 2 px rule (border → accent-border), sparkle + shimmering
 * "Thinking" + elapsed + tokens, a 4-line muted tail that follows the end with a faded top and an
 * accent caret. Done: one quiet line "Thought for 8s · 2.5k tokens ›". Expanded: the full
 * reasoning in text-2 under the rule, max 360 px then scrolls. Ctrl T toggles the latest block.
 */
export const ThinkingBlock = memo(function ThinkingBlock({ part, live, usageReasoningTokens, stateKey, startedAt }: ThinkingBlockProps) {
  const [open, setOpen] = useUiValue(stateKey ?? `think:${part.text.slice(0, 48)}`, false);
  useStickOnCommit(live);
  const tokens = !live && usageReasoningTokens ? usageReasoningTokens : Math.round(part.text.length / 4);
  if (live) return <LiveThinking text={part.text} tokens={tokens} startedAt={startedAt ?? null} />;
  const secs = part.duration_ms ? Math.max(1, Math.round(part.duration_ms / 1000)) : null;
  return (
    <div className="tx-think">
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="tx-think-toggle">
        <Sparkles size={14} strokeWidth={1.75} aria-hidden />
        <span>{secs ? `Thought for ${formatElapsed(secs * 1000)}` : 'Thought'}</span>
        <span aria-hidden className="text-faint">
          ·
        </span>
        <span className="tnum">{formatTokens(tokens)} tokens</span>
        <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', open && 'is-open')} />
      </button>
      {open ? (
        <div className="tx-think-full animate-fade-in">
          <Markdown text={part.text} tone="muted" cacheKey={part} />
        </div>
      ) : null}
    </div>
  );
});

function LiveThinking({ text, tokens, startedAt }: { text: string; tokens: number; startedAt: number | null }) {
  const now = useNow(1000);
  const tail = text.length > LIVE_TAIL_CHARS ? text.slice(text.indexOf(' ', text.length - LIVE_TAIL_CHARS) + 1) : text;
  return (
    <div className="tx-think-live" aria-live="off">
      <div className="tx-think-head">
        <Sparkles size={14} strokeWidth={1.75} aria-hidden className="text-accent-text" />
        <span className="tx-shimmer">Thinking</span>
        {startedAt ? <span className="tnum">{formatElapsed(Math.max(0, now - startedAt))}</span> : null}
        {startedAt ? (
          <span aria-hidden className="text-faint">
            ·
          </span>
        ) : null}
        <span className="tnum">{formatTokens(tokens)} tokens</span>
      </div>
      {tail ? (
        <div className="tx-think-body">
          <p>
            {withCode(tail)}
            <span className="tx-caret" aria-hidden />
          </p>
        </div>
      ) : null}
    </div>
  );
}
