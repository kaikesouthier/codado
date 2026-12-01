import type { ModelInfo, ModelRef } from '@/lib/protocol/types';
import { cx } from '../common';
import { matchesFilter, type ModelFilter } from './catalog';

const CHIPS: Array<{ value: ModelFilter; label: string; count?: boolean }> = [
  { value: 'all', label: 'All', count: true },
  { value: 'vision', label: 'Vision', count: true },
  { value: 'reasoning', label: 'Reasoning', count: true },
  { value: 'long', label: '1M context' },
  { value: 'cheap', label: 'Under $0.50/M' },
];

function Chip({ on, onClick, children }: { on: boolean; onClick(): void; children: React.ReactNode }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={onClick}
      className={cx(
        'inline-flex h-6.5 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs whitespace-nowrap transition-colors duration-(--dur-fast)',
        on ? 'border-accent-border bg-accent-soft font-semibold text-accent-text' : 'border-border font-medium text-fg-2 hover:bg-hover',
      )}
    >
      {children}
    </button>
  );
}

/** Filter chips (DESIGN.md §6.15): All N · Vision N · Reasoning N · 1M context · Under $0.50/M · Pinned (right). */
export function ModelFilterChips({ models, value, onChange, pinned }: { models: readonly ModelInfo[]; value: ModelFilter; onChange(f: ModelFilter): void; pinned: ReadonlySet<ModelRef> }) {
  return (
    <div role="group" aria-label="Filters" className="flex items-center gap-1.5 overflow-x-auto px-4 pt-2.5">
      {CHIPS.map((c) => {
        const n = c.count ? models.filter((m) => matchesFilter(m, c.value, pinned)).length : null;
        return (
          <Chip key={c.value} on={value === c.value} onClick={() => onChange(value === c.value && c.value !== 'all' ? 'all' : c.value)}>
            {c.label}
            {n !== null ? <span className={cx('tnum', value === c.value ? 'text-accent-text' : 'text-fg-3')}>{n}</span> : null}
          </Chip>
        );
      })}
      <span className="flex-1" />
      <Chip on={value === 'pinned'} onClick={() => onChange(value === 'pinned' ? 'all' : 'pinned')}>
        Pinned
        {pinned.size ? <span className={cx('tnum', value === 'pinned' ? 'text-accent-text' : 'text-fg-3')}>{pinned.size}</span> : null}
      </Chip>
    </div>
  );
}
