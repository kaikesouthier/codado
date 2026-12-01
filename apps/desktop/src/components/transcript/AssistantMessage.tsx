import { memo, useState } from 'react';
import { getMessage, usePart, useStoreValue } from '@/lib/api';
import type { AttachmentMeta, MessageId, SessionId } from '@/lib/protocol/types';
import { Lightbox } from '../common';
import { AttachmentThumb, fitBox } from './AttachmentThumb';
import { useStickOnCommit } from './context';
import { Markdown } from './Markdown';
import { ThinkingBlock, thinkingKey } from './ThinkingBlock';

/**
 * Assistant turn content, one virtual row per part (DESIGN.md §6.6, §6.8): prose (serif markdown,
 * the live tail re-parsed per frame), thinking blocks and images produced by the model. Tool calls
 * live in ./tools. Each row subscribes to its own part, so a token re-renders only that row.
 * Lane "transcript".
 */

interface PartRowProps {
  sessionId: SessionId;
  messageId: MessageId;
  index: number;
}

/**
 * When each reasoning part started streaming on this client (`part_started`, recorded by the
 * Transcript): the live "Thinking Ns" counts from there, like the daemon's `duration_ms`, not from
 * the request (a slow provider's time to first token is not thinking). Parts loaded from a snapshot
 * mid-stream have no entry and fall back to the message / previous tool timing.
 */
const reasoningStarts = new Map<string, number>();

export function recordReasoningStart(mid: MessageId, index: number, at: number = Date.now()): void {
  const k = `${mid}:${index}`;
  if (reasoningStarts.has(k)) return;
  reasoningStarts.set(k, at);
  if (reasoningStarts.size > 256) reasoningStarts.delete(reasoningStarts.keys().next().value as string);
}

/** A message was re-announced (retry) or finished: its live timings no longer apply. */
export function forgetReasoningStarts(mid: MessageId): void {
  for (const k of reasoningStarts.keys()) if (k.startsWith(`${mid}:`)) reasoningStarts.delete(k);
}

export function reasoningStartOf(mid: MessageId, index: number): number | null {
  return reasoningStarts.get(`${mid}:${index}`) ?? null;
}

export const ProseRow = memo(function ProseRow({ sessionId, messageId, index, live }: PartRowProps & { live: boolean }) {
  const part = usePart(sessionId, messageId, index);
  useStickOnCommit(live);
  if (!part || part.type !== 'text') return null;
  return <Markdown text={part.text} streaming={live} cacheKey={part} />;
});

export const ThinkingRow = memo(function ThinkingRow({ sessionId, messageId, index, live }: PartRowProps & { live: boolean }) {
  const part = usePart(sessionId, messageId, index);
  // `Usage.reasoning_tokens` only when this is the message's single reasoning part (§6.9).
  const usageTokens = useStoreValue(
    [`m:${messageId}`],
    () => {
      const m = getMessage(sessionId, messageId);
      if (!m?.usage || m.finish === null) return null;
      return m.parts.filter((p) => p.type === 'reasoning').length === 1 ? m.usage.reasoning_tokens || null : null;
    },
    [sessionId, messageId],
  );
  const startedAt = useStoreValue(
    [`m:${messageId}`],
    () => {
      if (!live) return null;
      const m = getMessage(sessionId, messageId);
      if (!m) return null;
      let t = m.created_at;
      for (let i = 0; i < index; i++) {
        const p = m.parts[i];
        if (p?.type === 'tool_call' && p.ended_at) t = Math.max(t, p.ended_at);
      }
      return t;
    },
    [sessionId, messageId, index, live],
  );
  if (!part || part.type !== 'reasoning') return null;
  const streamedFrom = live ? reasoningStartOf(messageId, index) : null;
  return <ThinkingBlock part={part} live={live} usageReasoningTokens={usageTokens} stateKey={thinkingKey(messageId, index)} startedAt={streamedFrom ?? startedAt} />;
});

/** An image the model produced (attachment part): thumbnail up to 320 px wide → lightbox. */
export const ImageRow = memo(function ImageRow({ sessionId, messageId, index }: PartRowProps) {
  const part = usePart(sessionId, messageId, index);
  const [open, setOpen] = useState(false);
  if (!part || part.type !== 'attachment') return null;
  const a: AttachmentMeta = part.attachment;
  const box = fitBox(a, 320, 240);
  return (
    <>
      <AttachmentThumb attachment={a} width={box.width} height={box.height} onOpen={() => setOpen(true)} caption />
      {open ? <Lightbox images={[a]} index={0} onIndexChange={() => {}} onClose={() => setOpen(false)} /> : null}
    </>
  );
});
