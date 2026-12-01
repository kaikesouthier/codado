import type { ReactNode } from 'react';
import { cx } from './cx';

/** Radio card (`role=radio`, `aria-checked`): accent-soft when checked. Wrap a set in role=radiogroup. */
export function RadioCard({ checked, onSelect, title, description, badge }: { checked: boolean; onSelect(): void; title: ReactNode; description?: ReactNode; badge?: ReactNode }) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={checked}
      onClick={onSelect}
      className={cx(
        'grid w-full grid-cols-[18px_minmax(0,1fr)] gap-2 rounded-lg border px-3 py-2.5 text-left transition-colors duration-(--dur-fast)',
        checked ? 'border-accent-border bg-accent-soft' : 'border-border-subtle hover:bg-hover',
      )}
    >
      <span aria-hidden className={cx('mt-px flex size-4 items-center justify-center rounded-full border-[1.5px]', checked ? 'border-accent-text' : 'border-border-strong')}>
        {checked ? <span className="size-2 rounded-full bg-accent-text" /> : null}
      </span>
      <span className="min-w-0">
        <span className="flex items-center gap-2 text-sm font-semibold text-fg">
          {title}
          {badge}
        </span>
        {description ? <span className="mt-px block text-xs text-fg-3">{description}</span> : null}
      </span>
    </button>
  );
}
