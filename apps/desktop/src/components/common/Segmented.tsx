import { useRef, type KeyboardEvent, type ReactNode } from 'react';
import { cx } from './cx';

export interface SegmentItem<T extends string> {
  value: T;
  label: ReactNode;
  /** Count badge ("All 10"). */
  count?: number;
  disabled?: boolean;
  /** Accessible name when the label is not text. */
  ariaLabel?: string;
}

export interface SegmentedProps<T extends string> {
  items: ReadonlyArray<SegmentItem<T>>;
  value: T;
  onChange(value: T): void;
  /** Accessible group label. */
  label: string;
  /** `tabs` uses role=tablist/aria-selected; default uses aria-pressed buttons. */
  role?: 'group' | 'tabs';
  className?: string;
  /** Stretch items to fill the track (sidebar filter, inspector tabs). */
  fill?: boolean;
}

/** Segmented control: sunken-2 track, raised pressed item (DESIGN.md §5). ←/→ move between items. */
export function Segmented<T extends string>({ items, value, onChange, label, role = 'group', className, fill }: SegmentedProps<T>) {
  const tabs = role === 'tabs';
  const ref = useRef<HTMLDivElement>(null);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    const enabled = items.filter((i) => !i.disabled);
    const idx = enabled.findIndex((i) => i.value === value);
    const next = enabled[(idx + (e.key === 'ArrowRight' ? 1 : -1) + enabled.length) % enabled.length];
    if (!next) return;
    e.preventDefault();
    onChange(next.value);
    const btns = ref.current?.querySelectorAll<HTMLButtonElement>('button[data-value]') ?? [];
    for (const b of btns) if (b.dataset.value === next.value) b.focus();
  };
  return (
    <div
      ref={ref}
      role={tabs ? 'tablist' : 'group'}
      aria-label={label}
      onKeyDown={onKeyDown}
      className={cx('inline-flex items-center gap-0.5 rounded-md bg-sunken-2 p-0.5', fill && 'flex', className)}
    >
      {items.map((it) => {
        const on = it.value === value;
        return (
          <button
            key={it.value}
            type="button"
            data-value={it.value}
            role={tabs ? 'tab' : undefined}
            aria-pressed={tabs ? undefined : on}
            aria-selected={tabs ? on : undefined}
            aria-label={it.ariaLabel}
            tabIndex={on ? 0 : -1}
            disabled={it.disabled}
            onClick={() => onChange(it.value)}
            className={cx(
              'tnum inline-flex h-6 min-w-6 items-center justify-center gap-0.75 rounded-sm px-2 text-xs whitespace-nowrap transition-colors duration-(--dur-fast)',
              on ? 'bg-raised font-semibold text-fg shadow-1' : 'font-medium text-fg-3 hover:text-fg',
              fill && 'flex-1',
              'disabled:opacity-45',
            )}
          >
            {it.label}
            {it.count !== undefined ? <span className={cx('font-medium', on ? 'text-fg-2' : 'text-fg-3')}>{it.count}</span> : null}
          </button>
        );
      })}
    </div>
  );
}
