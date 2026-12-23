import { formatCost, formatPrice, formatTokens, providerTile } from '@/lib/format';
import type { Effort, ModelInfo } from '@/lib/protocol/types';
import { Kbd } from '../common';
import { EffortSegment } from '../composer/EffortSegment';

function Hint({ keys, label }: { keys: string[]; label: string }) {
  return (
    <span className="flex items-center gap-1.25">
      {keys.map((k) => (
        <Kbd key={k} keys={k} size="sm" />
      ))}{' '}
      {label}
    </span>
  );
}

/**
 * Footer (DESIGN.md §6.15): the highlighted model with its details, what switching costs, and its
 * effort; then the keys. "Thinking always on" shows when the model has no Off.
 */
export function ModelPickerFooter({ model, effort, onEffort, coldCost, isCurrent, enterLabel, showDefault, showKeys }: { model: ModelInfo | undefined; effort: Effort; onEffort(e: Effort): void; coldCost: number | null; isCurrent: boolean; enterLabel: string; showDefault: boolean; showKeys: boolean }) {
  const alwaysThinks = !!model && model.supports_reasoning && model.effort_levels.length > 0 && !model.effort_levels.includes('off');
  const details = model
    ? [
        providerTile(model.provider).label,
        `max output ${formatTokens(model.max_output_tokens)}`,
        model.pricing ? `cached ${formatPrice(model.pricing.cache_hit_per_mtok)}` : null,
        alwaysThinks ? 'thinking always on' : null,
        isCurrent ? 'in use now' : coldCost !== null ? `next turn ≈ ${formatCost(coldCost)} (cold cache)` : null,
      ].filter(Boolean)
    : [];
  return (
    <div className="shrink-0 border-t border-border-subtle">
      <div className="flex min-h-15 items-center gap-4 px-5 py-2.5">
        {model ? (
          <>
            <div className="min-w-0 flex-1">
              <div className="truncate text-sm font-semibold text-fg">{model.display_name}</div>
              <div className="tnum mt-0.5 truncate text-xs text-fg-3" title={details.join(' · ')}>
                {details.join(' · ')}
              </div>
            </div>
            {model.effort_levels.length ? (
              <div className="flex shrink-0 items-center gap-2.5 text-xs text-fg-3">
                Effort
                <EffortSegment model={model} value={effort} onChange={onEffort} />
              </div>
            ) : null}
          </>
        ) : (
          <span className="text-xs text-fg-3">No model selected.</span>
        )}
      </div>
      {showKeys ? (
        <div className="flex h-9 items-center gap-4 overflow-hidden border-t border-border-subtle px-5 text-2xs whitespace-nowrap text-fg-3">
          <Hint keys={['Up', 'Down']} label="model" />
          <Hint keys={['Left', 'Right']} label="provider" />
          <Hint keys={['Enter']} label={enterLabel} />
          {showDefault ? <Hint keys={['Shift+Enter']} label="set as default" /> : null}
          {model?.effort_levels.length ? <Hint keys={['Ctrl+E']} label="effort" /> : null}
        </div>
      ) : null}
    </div>
  );
}
