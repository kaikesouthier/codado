import { ChevronDown } from 'lucide-react';
import { useModels } from '@/lib/api';
import { modelLabel, splitModelRef } from '@/lib/format';
import type { Effort, ModelRef, Session } from '@/lib/protocol/types';
import { ProviderTile } from '../common';
import { openModelPicker } from '../app/route';

export const EFFORT_LABEL: Record<Effort, string> = { off: 'Off', low: 'Low', high: 'High', max: 'Max' };

/** "DeepSeek V4.1 Flash" → { prefix: "DeepSeek ", rest: "V4.1 Flash" } (prefix = compression step 4). */
export function useModelName(ref: ModelRef): { prefix: string; rest: string; full: string } {
  const models = useModels();
  const full = modelLabel(models, ref);
  const short = modelLabel(models, ref, { short: true });
  const prefix = short !== full && full.endsWith(short) ? full.slice(0, full.length - short.length) : '';
  return { prefix, rest: prefix ? short : full, full };
}

/** Model pill: provider tile · model name · effort tag · chevron → model picker (downward). */
export function ModelPill({ session }: { session: Session }) {
  const name = useModelName(session.model);
  const models = useModels();
  const hasEffort = (models.find((m) => `${m.provider}/${m.id}` === session.model)?.effort_levels.length ?? 1) > 0;
  return (
    <button
      type="button"
      aria-label={`Model: ${name.full}, effort ${EFFORT_LABEL[session.effort]} (Ctrl M)`}
      onClick={() => openModelPicker('header', 'session')}
      className="inline-flex h-7.5 min-w-0 shrink-0 items-center gap-1.75 rounded-md border border-border-subtle px-2.5 text-sm font-medium whitespace-nowrap text-fg-2 transition-colors duration-(--dur-fast) hover:border-border hover:bg-hover hover:text-fg"
    >
      <ProviderTile provider={splitModelRef(session.model).provider} size={18} />
      {/* Step 6 (the minimum window): provider tile + effort only; the label keeps the name. */}
      <span data-hide="6" data-hid="model-name" data-gap="7" className="text-fg">
        {name.prefix ? (
          <span data-hide="4" data-hid="provider">
            {name.prefix}
          </span>
        ) : null}
        {name.rest}
      </span>
      {hasEffort ? <span className="rounded-xs bg-accent-soft px-1.5 py-0.5 text-2xs leading-3.5 font-semibold text-accent-text">{EFFORT_LABEL[session.effort]}</span> : null}
      <span data-hide="5" data-hid="model-chev" data-gap="5" className="-ml-0.5 flex text-faint">
        <ChevronDown size={12} strokeWidth={2} aria-hidden />
      </span>
    </button>
  );
}
