import { ChevronDown } from 'lucide-react';
import type { Effort, ModelInfo } from '@/lib/protocol/types';
import { Menu, Segmented } from '../common';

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
 * `compact` (a narrow composer) folds it into one button with a menu, so the model's name keeps its room.
 */
export function EffortSegment({ model, value, onChange, className, compact }: { model: ModelInfo | undefined; value: Effort; onChange(e: Effort): void; className?: string; compact?: boolean }) {
  const levels = model?.effort_levels ?? [];
  if (!levels.length) return null;
  if (compact) {
    return (
      <Menu
        label="Reasoning effort"
        align="end"
        side="top"
        trigger={
          <button
            type="button"
            aria-label={`Reasoning effort: ${EFFORT_LABEL[value]} (Ctrl E)`}
            className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2 text-sm whitespace-nowrap text-fg-3 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg aria-expanded:bg-hover"
          >
            {EFFORT_LABEL[value]}
            <ChevronDown size={12} strokeWidth={2} className="text-faint" aria-hidden />
          </button>
        }
        items={[{ heading: 'Reasoning effort' }, ...levels.map((l) => ({ label: EFFORT_LABEL[l], checked: l === value, onSelect: () => onChange(l) }))]}
      />
    );
  }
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
