import { cx } from './cx';

/** Context usage ring: accent, amber ≥ 75 %, red ≥ 90 % (DESIGN.md §6.5). */
export function ContextRing({ ratio, size = 16, className }: { ratio: number; size?: number; className?: string }) {
  const r = 7;
  const c = 2 * Math.PI * r;
  const v = Math.max(0, Math.min(1, ratio));
  const color = v >= 0.9 ? 'var(--danger)' : v >= 0.75 ? 'var(--warn-dot)' : 'var(--accent-text)';
  return (
    <svg width={size} height={size} viewBox="0 0 18 18" aria-hidden className={cx('shrink-0 -rotate-90', className)}>
      <circle cx="9" cy="9" r={r} fill="none" stroke="var(--border)" strokeWidth="2.5" />
      <circle cx="9" cy="9" r={r} fill="none" stroke={color} strokeWidth="2.5" strokeLinecap="round" strokeDasharray={`${(c * v).toFixed(2)} ${c.toFixed(2)}`} />
    </svg>
  );
}
