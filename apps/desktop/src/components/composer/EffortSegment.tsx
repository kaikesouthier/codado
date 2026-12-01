import type { Effort, ModelInfo } from '@/lib/protocol/types';
import { Segmented } from '../common';

export const EFFORT_LABEL: Record<Effort, string> = { off: 'Off', low: 'Low', high: 'High', max: 'Max' };

/** Next effort level of a model (Ctrl E, /effort). */
export function nextEffort(model: ModelInfo | undefined, current: Effort): Effort | null {
  const levels = model?.effort_levels ?? [];
  if (!levels.length) return null;
  const i = levels.indexOf(current);
  return levels[(i + 1) % levels.length]!;
}

/**
 * Inline effort segment (DESIGN.md §6.14): only the levels in `ModelInfo.effort_levels`; hidden
 * when empty; Ctrl E cycles. A current effort the model does not offer shows as unpressed.
 */
export function EffortSegment({ model, value, onChange, className }: { model: ModelInfo | undefined; value: Effort; onChange(e: Effort): void; className?: string }) {
  const levels = model?.effort_levels ?? [];
  if (!levels.length) return null;
  return (
    <Segmented<Effort>
      label="Reasoning effort (Ctrl E)"
      value={value}
      onChange={onChange}
      className={className}
      items={levels.map((l) => ({ value: l, label: EFFORT_LABEL[l] }))}
    />
  );
}
