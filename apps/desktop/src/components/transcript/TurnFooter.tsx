import { EyeOff, GitFork, MessageSquareOff, MoreHorizontal, RotateCcw } from 'lucide-react';
import { memo, useState } from 'react';
import { getMessage, retryTurn as apiRetryTurn, useFeature, useModels, useSession, useStoreValue, useTurnDuration } from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import { findModel, formatCost, formatDuration, formatPercent, formatTokens, modelLabel } from '@/lib/format';
import type { Message, MessageId, ModelInfo, ModelRef, SessionId } from '@/lib/protocol/types';
import { Menu } from '../common';
import { CopyButton } from './CopyButton';
import { ForkChips } from './ForkBanner';
import { forkToComposer, removeAnswer, removeTurn, useSummaryGuard } from './messageActions';
import { messageText } from './UserMessage';

/** Finish times observed live (exact turn duration for turns that finished on screen). */
const finishedAt = new Map<MessageId, number>();

export function recordFinish(mid: MessageId, at: number = Date.now()): void {
  finishedAt.set(mid, at);
  if (finishedAt.size > 2000) finishedAt.delete(finishedAt.keys().next().value as MessageId);
}

export interface TurnTotals {
  requests: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheMiss: number;
  /** Provider-billed cost when reported, else priced from the catalog; null when unknown. */
  cost: number | null;
  /** Some step's usage was estimated by the daemon (the provider never reported it): the cost reads "≈". */
  estimated: boolean;
  model: ModelRef | null;
  durationMs: number | null;
}

function priced(m: Message, models: readonly ModelInfo[]): number | null {
  const u = m.usage;
  if (!u) return null;
  if (u.cost_usd != null) return u.cost_usd;
  const p = findModel(models, m.model)?.pricing;
  if (!p) return null;
  const miss = u.cache_read_tokens + u.cache_miss_tokens > 0 ? u.cache_miss_tokens : u.input_tokens;
  return (miss * p.input_per_mtok + u.cache_read_tokens * p.cache_hit_per_mtok + u.output_tokens * p.output_per_mtok) / 1e6;
}

/**
 * End of a finished turn: the daemon's `finished_at` (exact), else observed live, else the latest
 * timestamp the messages carry (older daemons).
 */
function turnEnd(msgs: readonly Message[]): number | null {
  const kept = msgs.filter((m) => !m.discarded);
  const last = (kept.length ? kept : msgs)[(kept.length ? kept : msgs).length - 1];
  if (!last) return null;
  if (typeof last.finished_at === 'number') return last.finished_at;
  const seen = finishedAt.get(last.id);
  if (seen) return seen;
  let end = -Infinity;
  for (const m of msgs) {
    let t = m.created_at;
    for (const p of m.parts) {
      if (p.type === 'reasoning' && p.duration_ms) t += p.duration_ms;
      else if (p.type === 'tool_call' && p.ended_at != null) t = Math.max(t, p.ended_at);
    }
    end = Math.max(end, t);
  }
  return Number.isFinite(end) ? end : null;
}

/** Aggregate a turn's step messages (DESIGN.md §6.13). Pure. */
export function turnTotals(msgs: readonly Message[], user: Message | undefined, models: readonly ModelInfo[]): TurnTotals {
  let requests = 0;
  let input = 0;
  let output = 0;
  let cacheRead = 0;
  let cacheMiss = 0;
  let cost: number | null = null;
  let estimated = false;
  let model: ModelRef | null = null;
  for (const m of msgs) {
    if (m.model) model = m.model;
    const u = m.usage;
    if (!u) continue;
    requests++;
    if (u.estimated) estimated = true;
    input += u.input_tokens;
    output += u.output_tokens;
    cacheRead += u.cache_read_tokens;
    cacheMiss += u.cache_miss_tokens;
    const c = priced(m, models);
    if (c != null) cost = (cost ?? 0) + c;
  }
  const start = user?.created_at ?? msgs[0]?.created_at ?? null;
  const end = turnEnd(msgs);
  const durationMs = start != null && end != null && end > start ? end - start : null;
  return { requests, input, output, cacheRead, cacheMiss, cost, estimated, model, durationMs };
}

/** "3 requests · DeepSeek V4.1 Flash · 394k in · 97% cached · 2.9k out · $0.005 · 41s" ("≈$0.005" when a step was estimated). */
export function footerParts(t: TurnTotals, models: readonly ModelInfo[]): string[] {
  const out: string[] = [];
  if (t.requests > 1) out.push(`${t.requests} requests`);
  if (t.model) out.push(modelLabel(models, t.model));
  if (t.requests > 0) {
    out.push(`${formatTokens(t.input)} in`);
    const total = t.cacheRead + t.cacheMiss;
    if (total > 0 && t.cacheRead > 0) out.push(`${formatPercent(t.cacheRead / total)} cached`);
    out.push(`${formatTokens(t.output)} out`);
  }
  if (t.cost != null) out.push(formatCost(t.cost, { estimated: t.estimated }));
  if (t.durationMs != null) out.push(formatDuration(t.durationMs));
  return out;
}

export interface TurnFooterProps {
  sessionId: SessionId;
  /** The turn's assistant (step) messages. */
  mids: readonly MessageId[];
  /** The user message that started the turn (Retry resends it). */
  userMid: MessageId | null;
  last: boolean;
}

/** Text of a turn's answer (all text parts of its step messages). */
export function turnText(sessionId: SessionId, mids: readonly MessageId[]): string {
  return mids
    .map((id) => {
      const m = getMessage(sessionId, id);
      return m ? messageText(m) : '';
    })
    .filter(Boolean)
    .join('\n\n')
    .trim();
}

/**
 * Retry a turn: `retry_turn` when the last turn failed or was stopped (no duplicate user message;
 * the failed attempt stays as a "discarded" line), else the turn's prompt is sent again.
 */
export async function retryTurn(sessionId: SessionId, userMid: MessageId): Promise<void> {
  await apiRetryTurn(sessionId, userMid);
}

/**
 * Per-turn footer, always visible and muted (DESIGN.md §6.13): copy · retry icon buttons, then
 * "3 requests · DeepSeek V4.1 Flash · 394k in · 97% cached · 2.9k out · $0.005 · 41s" aggregated
 * over the turn's step messages (tabular). Lane "transcript".
 */
export const TurnFooter = memo(function TurnFooter({ sessionId, mids, userMid }: TurnFooterProps) {
  const models = useModels();
  const [busy, setBusy] = useState(false);
  const canFork = useFeature('fork_session') !== false;
  const canRemove = useFeature('discard_messages') !== false;
  const running = isRunningStatus(useSession(sessionId)?.status);
  const { guard, dialog } = useSummaryGuard(sessionId);
  const seqOf = (id: MessageId | undefined) => (id ? getMessage(sessionId, id)?.seq : undefined) ?? 0;
  const lastMid = mids[mids.length - 1];
  const keys = (userMid ? [userMid, ...mids] : mids).map((id) => `m:${id}` as const);
  const totals = useStoreValue(
    keys,
    () => {
      const msgs = mids.map((id) => getMessage(sessionId, id)).filter((m): m is Message => !!m);
      return turnTotals(msgs, userMid ? getMessage(sessionId, userMid) : undefined, models);
    },
    [sessionId, mids, userMid, models],
  );
  // Exact duration from the daemon's `finished_at` (PROTOCOL_ADDITIONS §11) when it has one.
  const exact = useTurnDuration(sessionId, userMid, mids);
  const parts = footerParts(exact != null && exact !== totals.durationMs ? { ...totals, durationMs: exact } : totals, models);
  return (
    <div className="tx-foot">
      <CopyButton text={() => turnText(sessionId, mids)} iconOnly label="Copy response" />
      {userMid ? (
        <button
          type="button"
          className="tx-icon-btn"
          aria-label="Retry this turn"
          title="Retry this turn"
          disabled={busy}
          onClick={() => {
            setBusy(true);
            void retryTurn(sessionId, userMid).finally(() => setBusy(false));
          }}
        >
          <RotateCcw size={14} strokeWidth={1.75} aria-hidden />
        </button>
      ) : null}
      {canFork && lastMid ? (
        <button type="button" className="tx-icon-btn" aria-label="Fork from this answer" title="Fork: a new session with the context up to this answer" onClick={() => void forkToComposer(sessionId, lastMid, 'after')}>
          <GitFork size={14} strokeWidth={1.75} aria-hidden />
        </button>
      ) : null}
      {canRemove && lastMid ? (
        <Menu
          label="More answer actions"
          align="start"
          trigger={
            <button type="button" className="tx-icon-btn" aria-label="More answer actions" title="More">
              <MoreHorizontal size={14} strokeWidth={1.75} aria-hidden />
            </button>
          }
          items={[
            {
              label: running ? 'Stop and remove this answer' : 'Remove this answer',
              icon: <MessageSquareOff size={14} />,
              description: "The model's answer leaves the context; your message stays. You can restore it.",
              onSelect: () => guard(seqOf(mids[0]), (allowSummaryReset) => void removeAnswer(sessionId, lastMid, allowSummaryReset)),
            },
            {
              label: running ? 'Stop and remove the whole turn' : 'Remove the whole turn',
              icon: <EyeOff size={14} />,
              description: 'Your message and this answer leave the context; later turns stay. You can restore it.',
              onSelect: () => guard(seqOf(userMid ?? mids[0]), (allowSummaryReset) => void removeTurn(sessionId, userMid ?? lastMid, allowSummaryReset)),
            },
          ]}
        />
      ) : null}
      <ForkChips mids={mids} />
      <span className="tx-foot-stats tnum">
        {parts.map((p, i) => (
          <span key={i}>
            {i > 0 ? (
              <span aria-hidden className="tx-sep">
                ·
              </span>
            ) : null}
            {p}
          </span>
        ))}
      </span>
      {dialog}
    </div>
  );
});
