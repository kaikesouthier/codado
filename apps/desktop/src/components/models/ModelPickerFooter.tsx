import { formatCost, formatTokens, providerTile } from '@/lib/format';
import type { Effort, ModelInfo } from '@/lib/protocol/types';
import { Kbd } from '../common';
import { EffortSegment } from '../composer/EffortSegment';

/**
 * Footer detail (sunken) + keys row (DESIGN.md §6.15): highlighted model · provider · max output ·
 * "thinking always on" when Off is not offered · effort segment for that model · "Cold cache on
 * switch · next turn ≈ $0.062"; then ↑↓ navigate · ⏎ use · Shift ⏎ set as default · Ctrl E effort
 * (Tab moves focus normally inside the dialog).
 */
export function ModelPickerFooter({ model, effort, onEffort, coldCost, isCurrent, enterLabel, showDefault, priceNote }: { model: ModelInfo | undefined; effort: Effort; onEffort(e: Effort): void; coldCost: number | null; isCurrent: boolean; enterLabel: string; showDefault: boolean; priceNote: string }) {
  const alwaysThinks = !!model && model.supports_reasoning && model.effort_levels.length > 0 && !model.effort_levels.includes('off');
  return (
    <div className="shrink-0 border-t border-border-subtle">
      <div className="flex min-h-11 items-center gap-3 bg-sunken px-4 py-1.5 text-xs text-fg-3">
        {model ? (
          <>
            <span className="min-w-0 truncate">
              <b className="font-semibold text-fg">{model.display_name}</b> · {providerTile(model.provider).label} · max output {formatTokens(model.max_output_tokens)}
              {alwaysThinks ? ' · thinking always on' : ''}
            </span>
            <EffortSegment model={model} value={effort} onChange={onEffort} className="shrink-0" />
            <span className="tnum ml-auto shrink-0 text-fg-2">
              {isCurrent ? 'Current model · cache stays warm' : coldCost !== null ? `Cold cache on switch · next turn ≈ ${formatCost(coldCost)}` : ''}
            </span>
          </>
        ) : (
          <span>No model matches.</span>
        )}
      </div>
      <div className="flex h-8 items-center gap-3.5 border-t border-border-subtle px-4 text-2xs whitespace-nowrap text-fg-3">
        <span className="flex items-center gap-1.25">
          <Kbd keys="Up" size="sm" />
          <Kbd keys="Down" size="sm" /> navigate
        </span>
        <span className="flex items-center gap-1.25">
          <Kbd keys="Enter" size="sm" /> {enterLabel}
        </span>
        {showDefault ? (
          <span className="flex items-center gap-1.25">
            <Kbd keys="Shift+Enter" size="sm" /> set as default
          </span>
        ) : null}
        {model?.effort_levels.length ? (
          <span className="flex items-center gap-1.25">
            <Kbd keys="Ctrl+E" size="sm" /> effort
          </span>
        ) : null}
        <span className="ml-auto min-w-0 truncate" title={priceNote}>
          {priceNote}
        </span>
      </div>
    </div>
  );
}
