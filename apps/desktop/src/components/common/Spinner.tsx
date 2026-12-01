import { cx } from './cx';

const CIRCUMFERENCE = 2 * Math.PI * 6.5;

export interface SpinnerProps {
  size?: number;
  className?: string;
  label?: string;
  decorative?: boolean;
  /**
   * Optional 0..1 progress (e.g. elapsed / timeout). When provided, the ring fills dynamically
   * from 0% to 100% of the budget while keeping a subtle rotating pulse so it always reads as live.
   */
  progress?: number | null;
}

/**
 * 12 px ring (DESIGN.md §6.3). Indeterminate: two accent quarters rotating on a composited
 * wrapping `<span>` (PERF-6). Determinate (`progress` in `0..1`): dynamic progress arc filling
 * clockwise from 12 o'clock with a live rotating lead arc, shifting to `text-warn` (≥ 80 %) and
 * `text-danger` (≥ 95 %) as a timeout approaches.
 */
export function Spinner({ size = 12, className, label = 'Running', decorative = false, progress }: SpinnerProps) {
  const hasProgress = typeof progress === 'number' && Number.isFinite(progress);
  const clamped = hasProgress ? Math.min(1, Math.max(0, progress)) : null;
  const hasColorClass = !!className?.includes('text-');
  const toneClass = !hasColorClass
    ? clamped !== null && clamped >= 0.95
      ? 'text-danger'
      : clamped !== null && clamped >= 0.8
        ? 'text-warn'
        : 'text-st-running'
    : undefined;

  if (clamped !== null) {
    const arc = Math.max(0.08, clamped) * CIRCUMFERENCE;
    return (
      <span
        role={decorative ? undefined : 'img'}
        aria-label={decorative ? undefined : `${label} (${Math.round(clamped * 100)}%)`}
        aria-hidden={decorative ? true : undefined}
        data-progress={Math.round(clamped * 100)}
        className={cx('relative inline-flex shrink-0 items-center justify-center', toneClass, className)}
        style={{ width: size, height: size }}
      >
        <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden className="block">
          <circle cx="8" cy="8" r="6.5" fill="none" stroke="var(--border)" strokeWidth="2.25" />
          <circle
            cx="8"
            cy="8"
            r="6.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.25"
            strokeLinecap="round"
            strokeDasharray={`${arc.toFixed(2)} ${CIRCUMFERENCE.toFixed(2)}`}
            transform="rotate(-90 8 8)"
          />
        </svg>
        <span aria-hidden className="ui-spin pointer-events-none absolute inset-0 flex animate-spin">
          <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden className="block opacity-45">
            <path d="M8 1.5a6.5 6.5 0 0 1 4.6 1.9" fill="none" stroke="currentColor" strokeWidth="2.25" strokeLinecap="round" />
          </svg>
        </span>
      </span>
    );
  }

  return (
    <span
      role={decorative ? undefined : 'img'}
      aria-label={decorative ? undefined : label}
      aria-hidden={decorative ? true : undefined}
      className={cx('ui-spin flex shrink-0 animate-spin', toneClass, className)}
      style={{ width: size, height: size }}
    >
      <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden className="block">
        <circle cx="8" cy="8" r="6.5" fill="none" stroke="var(--border)" strokeWidth="2.25" />
        <path d="M8 1.5a6.5 6.5 0 0 1 6.5 6.5" fill="none" stroke="currentColor" strokeWidth="2.25" />
        <path d="M14.5 8A6.5 6.5 0 0 1 8 14.5" fill="none" stroke="currentColor" strokeWidth="2.25" />
        {/* third quarter: only shown under explicit in-app reduced motion (static three-quarter ring) */}
        <path className="ui-spin-q3" d="M8 14.5A6.5 6.5 0 0 1 1.5 8" fill="none" stroke="currentColor" strokeWidth="2.25" />
      </svg>
    </span>
  );
}
