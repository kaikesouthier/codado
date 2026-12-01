import { Gauge } from 'lucide-react';
import { COMPACT_TIMEOUT_MS, useCompacting, useCompaction, useContextBreakdown, useFeature, useModel, useModels, useNow, useSession } from '@/lib/api';
import { formatCost, formatElapsed, formatPercent, formatTokens, formatTokensExact, hasEstimatedCost, modelLabel } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { startCompaction } from '../app/compaction';
import { Button, Spinner } from '../common';
import { EstimateNote, useLastCacheHit } from '../header/ContextTooltip';
import { InspectorSection } from './Inspector';

/** Bar segments as % of the window; tiny non-zero parts stay visible (≥ 1 %). */
export function contextSegments(win: number, parts: ReadonlyArray<{ key: string; tokens: number }>): Array<{ key: string; pct: number }> {
  if (win <= 0) return [];
  return parts.filter((p) => p.tokens > 0).map((p) => ({ key: p.key, pct: Math.max(1, Math.min(100, (p.tokens / win) * 100)) }));
}

const SEG_CLASS: Record<string, string> = { system: 'bg-ctx-system', conversation: 'bg-ctx-conversation', reasoning: 'bg-ctx-reasoning' };

/**
 * Context (DESIGN.md §6.16): "412,318 / 1,048,576 · 39%" (22 px semibold tabular), segmented bar
 * (system + tools / conversation / kept reasoning / free), legend with values, then cache hit (last
 * request) and requests · cost. Without a breakdown from the daemon it shows the total only.
 */
export function ContextSection({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const model = useModel(session?.model);
  const models = useModels();
  const breakdown = useContextBreakdown(sessionId);
  if (!session) return null;
  return <ContextBody sessionId={sessionId} session={session} win={model?.context_window ?? 0} modelName={modelLabel(models, session.model)} breakdown={breakdown} />;
}

function ContextBody({ sessionId, session, win, modelName, breakdown }: { sessionId: SessionId; session: NonNullable<ReturnType<typeof useSession>>; win: number; modelName: string; breakdown: ReturnType<typeof useContextBreakdown> }) {
  const hit = useLastCacheHit(sessionId, session);
  const compaction = useCompaction(sessionId);
  const compactSupported = useFeature('compact_session');
  // Per session in the store: the composer's /compact and the palette show here too.
  const compactingState = useCompacting(sessionId);
  const compacting = compactingState !== null;
  const now = useNow(compacting ? 1000 : 60_000);
  const u = session.usage;
  const used = u.last_context_tokens;
  const canCompact = compactSupported !== false && session.message_count > 0 && session.status !== 'running' && session.status !== 'awaiting_permission';
  const onCompact = () => {
    if (!compacting) startCompaction(sessionId);
  };
  const compactElapsed = compactingState ? Math.max(0, now - compactingState.startedAt) : 0;
  const segs = contextSegments(
    win,
    breakdown
      ? [
          { key: 'system', tokens: breakdown.system + breakdown.tools },
          { key: 'conversation', tokens: breakdown.conversation },
          { key: 'reasoning', tokens: breakdown.reasoning },
        ]
      : [{ key: 'conversation', tokens: used }],
  );
  return (
    <InspectorSection icon={<Gauge size={14} strokeWidth={1.75} />} title="Context" count={<span className="font-medium text-fg-3">{modelName}</span>}>
      <div className="tnum mb-2.5 flex items-baseline gap-1.5">
        <b className="font-display text-xl leading-none font-semibold text-fg">{formatTokensExact(used)}</b>
        <span className="text-xs text-fg-3">
          {win ? `/ ${formatTokensExact(win)} · ${formatPercent(used / win)}` : 'tokens'}
        </span>
      </div>
      <div
        role="img"
        aria-label={breakdown ? `System and tools ${formatTokens(breakdown.system + breakdown.tools)}, conversation ${formatTokens(breakdown.conversation)}, kept reasoning ${formatTokens(breakdown.reasoning)}` : `Context ${formatTokens(used)} tokens`}
        className="flex h-2 gap-0.5 overflow-hidden rounded-xs bg-ctx-free"
      >
        {segs.map((s) => (
          <span key={s.key} className={SEG_CLASS[s.key]} style={{ width: `${s.pct}%` }} />
        ))}
      </div>
      <dl className="tnum m-0 mt-3 grid grid-cols-[1fr_auto] gap-y-1.5 text-xs text-fg-3">
        {breakdown ? (
          <>
            <Legend swatch="bg-ctx-system" label="System + tools" value={formatTokens(breakdown.system + breakdown.tools, { precise: true })} />
            <Legend swatch="bg-ctx-conversation" label="Conversation" value={formatTokens(breakdown.conversation, { precise: true })} />
            <Legend swatch="bg-ctx-reasoning" label="Kept reasoning" value={formatTokens(breakdown.reasoning, { precise: true })} />
            <span aria-hidden className="col-span-2 my-1 h-px bg-border-subtle" />
          </>
        ) : null}
        {compaction && compaction.count > 0 ? (
          <>
            <dt>Compactions</dt>
            <dd className="m-0 text-right text-fg-2">
              {compaction.count}× · {formatTokens(compaction.tokens_before)} → {formatTokens(compaction.tokens_after)}
            </dd>
          </>
        ) : null}
        <dt>Cache hit, last request</dt>
        <dd className="m-0 text-right text-fg-2">{u.requests ? formatPercent(hit) : '—'}</dd>
        <dt>Output tokens</dt>
        <dd className="m-0 text-right text-fg-2">{formatTokens(u.output_tokens)}</dd>
        <dt>Requests · cost</dt>
        <dd className="m-0 text-right text-fg-2">
          {u.requests} · {formatCost(u.cost_usd, { estimated: hasEstimatedCost(u.estimated_cost_usd) })}
        </dd>
      </dl>
      <EstimateNote usd={u.estimated_cost_usd} />
      {canCompact || compacting ? (
        <div className="mt-2.5">
          <Button
            size="sm"
            disabled={compacting}
            aria-busy={compacting || undefined}
            icon={compacting ? <Spinner size={12} decorative className="text-st-running" progress={Math.min(1, compactElapsed / COMPACT_TIMEOUT_MS)} /> : undefined}
            onClick={onCompact}
          >
            {compacting ? `Compacting… ${formatElapsed(compactElapsed)}` : session.status === 'error' ? 'Compact to recover' : 'Compact context'}
          </Button>
        </div>
      ) : null}
    </InspectorSection>
  );
}

function Legend({ swatch, label, value }: { swatch: string; label: string; value: string }) {
  return (
    <>
      <dt className="flex items-center gap-2">
        <span aria-hidden className={`size-2 rounded-[2px] ${swatch}`} />
        {label}
      </dt>
      <dd className="m-0 text-right text-fg-2">{value}</dd>
    </>
  );
}
