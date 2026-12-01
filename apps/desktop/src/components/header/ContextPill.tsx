import { useAppSettings, useCostWithAgents, useModel } from '@/lib/api';
import { formatContextWindow, formatCost, formatTokens, hasEstimatedCost } from '@/lib/format';
import type { Session } from '@/lib/protocol/types';
import { setUiValue } from '@/lib/uiState';
import { ContextRing, Tooltip } from '../common';
import { toggleInspector } from '../app/layout';
import { INSPECTOR_TAB_KEY } from '../app/route';
import { ContextTooltip } from './ContextTooltip';

/**
 * Context pill: ring (amber ≥ 75 %, red ≥ 90 %) · "412k / 1.05M" · divider · "$0.17" ("≈$0.17"
 * when part of it is the daemon's estimate for requests the provider never reported); hover shows
 * the context tooltip, click opens the inspector's Overview (DESIGN.md §6.5). "/ 1.05M" is header
 * compression step 2; step 5 reads "39%", step 6 is the ring alone. A session with agents shows its
 * cost including theirs: "$0.42 incl. agents" ("incl. agents" goes at step 2, the label keeps it).
 */
export function ContextPill({ session, compact }: { session: Session; compact?: boolean }) {
  const model = useModel(session.model);
  const settings = useAppSettings();
  const used = session.usage.last_context_tokens;
  const win = model?.context_window ?? 0;
  const ratio = win ? used / win : 0;
  const pct = Math.round(ratio * 100);
  const withAgents = useCostWithAgents(session.id);
  const hasAgents = withAgents.count > 0;
  const cost = hasAgents
    ? formatCost(withAgents.total, { estimated: hasEstimatedCost(withAgents.estimated) })
    : formatCost(session.usage.cost_usd, { estimated: hasEstimatedCost(session.usage.estimated_cost_usd) });
  return (
    <Tooltip content={<ContextTooltip session={session} />} card delay={300} side="bottom" align="end">
      <button
        type="button"
        aria-label={`Context ${used.toLocaleString('en-US')} of ${win.toLocaleString('en-US')} tokens, ${pct} percent. Session cost ${cost}${hasAgents ? ' including agents' : ''}`}
        onClick={() => {
          setUiValue(INSPECTOR_TAB_KEY, 'overview');
          toggleInspector(settings.inspectorOpen, true);
        }}
        className="tnum inline-flex h-7.5 shrink-0 items-center gap-1.75 rounded-md border border-border-subtle px-2.5 text-sm font-medium whitespace-nowrap text-fg-2 transition-colors duration-(--dur-fast) hover:border-border hover:bg-hover hover:text-fg"
      >
        <ContextRing ratio={ratio} size={18} />
        {compact ? (
          <span>{pct}%</span>
        ) : (
          <>
            {/* Compression step 5 (narrow windows): the pill reads "39%" (reference narrow header). */}
            <span data-hide="5" data-hid="ctxtok">
              {formatTokens(used)}
              {win ? (
                <span data-hide="2" data-hid="ctxwin" className="font-normal text-fg-3">
                  {' '}
                  / {formatContextWindow(win)}
                </span>
              ) : null}
            </span>
            <span data-show-at="5" data-hide="6" data-hid="ctxpct" data-gap="7">
              {win ? `${pct}%` : formatTokens(used)}
            </span>
          </>
        )}
        {/* Step 6 (the minimum window): the ring alone; the tooltip and label keep the numbers. */}
        <span aria-hidden data-hide={compact ? undefined : '6'} data-hid={compact ? undefined : 'ctxdiv'} data-gap="7" className="h-3.5 w-px bg-border" />
        <span data-hide={compact ? undefined : '6'} data-hid={compact ? undefined : 'ctxcost'} data-gap="7">
          {cost}
          {hasAgents && !compact ? (
            <span data-hide="2" data-hid="ctxagents" className="font-normal text-fg-3">
              {' '}
              incl. agents
            </span>
          ) : null}
        </span>
      </button>
    </Tooltip>
  );
}
