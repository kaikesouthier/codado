import { cx } from './cx';

/** 40 × 24 switch (`role=switch`, `aria-checked`), knob 16 (DESIGN.md §5). */
export function Switch({ checked, onChange, label, disabled, id }: { checked: boolean; onChange(next: boolean): void; label: string; disabled?: boolean; id?: string }) {
  return (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cx(
        'relative inline-flex h-6 w-10 shrink-0 items-center rounded-full border transition-colors duration-(--dur-base)',
        checked ? 'border-accent bg-accent' : 'border-border-strong bg-active',
        'disabled:opacity-45',
      )}
    >
      <span
        aria-hidden
        className={cx('absolute top-0.5 left-0.5 size-4 rounded-full transition-transform duration-(--dur-base) ease-out', checked ? 'translate-x-4 bg-on-accent' : 'bg-fg-3')}
      />
    </button>
  );
}
