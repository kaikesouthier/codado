import { getMessages, useCostWithAgents, useMessageIds, useModel } from '@/lib/api';
import { formatCost, formatPercent, formatTokensExact, hasEstimatedCost } from '@/lib/format';
import type { Session, SessionId } from '@/lib/protocol/types';

/** Cache hit ratio of the most recent request (last assistant message with usage), else the session ratio. */
export function useLastCacheHit(sid: SessionId, session: Session): number {
  const ids = useMessageIds(sid);
  if (ids.length) {
    const msgs = getMessages(sid);
    for (let i = msgs.length - 1; i >= 0; i--) {
      const u = msgs[i]!.usage;
      if (msgs[i]!.role === 'assistant' && u && u.input_tokens > 0) return Math.min(1, u.cache_read_tokens / u.input_tokens);
    }
  }
  const u = session.usage;
  const total = u.cache_read_tokens + u.cache_miss_tokens;
  return total ? u.cache_read_tokens / total : 0;
}

/**
 * Why a cost reads "≈": the part the daemon estimated for requests the provider never reported
 * (stopped, cut off by a restart, or failed mid-stream). Nothing when there is none.
 */
export function EstimateNote({ usd, className }: { usd: number | null | undefined; className?: string }) {
  if (!hasEstimatedCost(usd)) return null;
  return (
    <p className={className ?? 'm-0 mt-2 text-xs text-fg-3'}>
      ≈ includes {formatCost(usd)} estimated for requests the provider never reported (stopped or cut off).
    </p>
  );
}

/**
 * Context tooltip (hover 300 ms or focus): tokens 412,318 / 1,048,576, cache hit last request,
 * session output tokens, requests, session cost (DESIGN.md §6.5); with agents also their cost and
 * the total.
 */
export function ContextTooltip({ session }: { session: Session }) {
  const model = useModel(session.model);
  const hit = useLastCacheHit(session.id, session);
  const withAgents = useCostWithAgents(session.id);
  const u = session.usage;
  const win = model?.context_window ?? 0;
  return (
    <div className="w-62">
      <div className="mb-2 flex justify-between gap-4 text-sm font-semibold text-fg">
        <span>Context</span>
        <span className="tnum">{win ? formatPercent(u.last_context_tokens / win) : '—'}</span>
      </div>
      <dl className="m-0 grid grid-cols-[1fr_auto] gap-x-4 gap-y-1.25">
        <dt>Tokens</dt>
        <dd className="tnum m-0 text-right text-fg">
          {formatTokensExact(u.last_context_tokens)}
          {win ? ` / ${formatTokensExact(win)}` : ''}
        </dd>
        <dt>Cache hit, last request</dt>
        <dd className="tnum m-0 text-right text-fg">{formatPercent(hit)}</dd>
        <dt>Output tokens</dt>
        <dd className="tnum m-0 text-right text-fg">{formatTokensExact(u.output_tokens)}</dd>
        <dt>Requests</dt>
        <dd className="tnum m-0 text-right text-fg">{formatTokensExact(u.requests)}</dd>
        <dt>Session cost</dt>
        <dd className="tnum m-0 text-right text-fg">{formatCost(u.cost_usd, { estimated: hasEstimatedCost(u.estimated_cost_usd) })}</dd>
        {withAgents.count ? (
          <>
            <dt>
              {withAgents.count === 1 ? 'Agent' : `${withAgents.count} agents`}
            </dt>
            <dd className="tnum m-0 text-right text-fg">{formatCost(withAgents.agents)}</dd>
            <dt className="font-semibold text-fg-2">Total incl. agents</dt>
            <dd className="tnum m-0 text-right font-semibold text-fg">{formatCost(withAgents.total, { estimated: hasEstimatedCost(withAgents.estimated) })}</dd>
          </>
        ) : null}
      </dl>
      <EstimateNote usd={withAgents.count ? withAgents.estimated : u.estimated_cost_usd} />
    </div>
  );
}
