import { providerTile } from '@/lib/format';
import { cx } from './cx';

/** Single letter on a flat provider color (no vendor logos; DESIGN.md §4.1). */
export function ProviderTile({ provider, size = 16, className }: { provider: string; size?: 16 | 18 | 20 | 24 | 28 | 32; className?: string }) {
  const t = providerTile(provider);
  return (
    <span
      aria-hidden
      className={cx('inline-flex shrink-0 items-center justify-center font-bold text-on-accent', size >= 28 ? 'rounded-md' : 'rounded-xs', className)}
      style={{ width: size, height: size, background: `var(${t.colorVar})`, fontSize: size >= 28 ? 14 : Math.round(size * 0.6), lineHeight: `${size}px` }}
    >
      {t.letter}
    </span>
  );
}
