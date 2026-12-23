import { cx } from '../common';
import type { ModelFilter } from './catalog';

const FILTERS: Array<{ value: ModelFilter; label: string; title: string }> = [
  { value: 'vision', label: 'Vision', title: 'Can see images' },
  { value: 'reasoning', label: 'Reasoning', title: 'Thinks before it answers' },
  { value: 'long', label: '1M context', title: 'Context window of about 1M tokens or more' },
  { value: 'cheap', label: 'Under $0.50', title: 'Input under $0.50 per 1M tokens' },
];

/** One filter at a time over the models on screen; clicking the active one clears it (DESIGN.md §6.15). */
export function ModelFilters({ value, onChange }: { value: ModelFilter; onChange(f: ModelFilter): void }) {
  return (
    <div role="group" aria-label="Filters" className="ml-auto flex flex-wrap items-center gap-1">
      {FILTERS.map((f) => {
        const on = value === f.value;
        return (
          <button
            key={f.value}
            type="button"
            title={f.title}
            aria-pressed={on}
            onClick={() => onChange(on ? 'all' : f.value)}
            className={cx(
              'inline-flex h-6.5 shrink-0 items-center rounded-full px-2.5 text-xs whitespace-nowrap transition-colors duration-(--dur-fast)',
              on ? 'bg-accent-soft font-semibold text-accent-text' : 'font-medium text-fg-3 hover:bg-hover hover:text-fg',
            )}
          >
            {f.label}
          </button>
        );
      })}
    </div>
  );
}
