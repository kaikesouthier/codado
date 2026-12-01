import { CornerDownLeft } from 'lucide-react';
import { cx } from './cx';

export interface KbdProps {
  /** One chord per chip: "Ctrl+Enter" renders as a single chip "Ctrl ⏎". */
  keys: string;
  tone?: 'default' | 'on-accent';
  /** `sm` = 16 px (hint row, picker/palette key rows); default 18 px. */
  size?: 'md' | 'sm';
  className?: string;
}

const GLYPH: Record<string, string> = { up: '↑', down: '↓', left: '←', right: '→', arrowup: '↑', arrowdown: '↓' };

/** Keycap hint (never a click target). Only where DESIGN.md §5 lists keycaps. */
export function Kbd({ keys, tone = 'default', size = 'md', className }: KbdProps) {
  const parts = keys
    .split('+')
    .map((p) => p.trim())
    .filter(Boolean);
  return (
    <kbd
      className={cx(
        'ui-kbd inline-flex shrink-0 items-center justify-center gap-0.75 rounded-xs border font-ui leading-none font-medium whitespace-nowrap',
        size === 'sm' ? 'h-4 min-w-4 px-1 text-[10.5px]' : 'h-4.5 min-w-4.5 px-1.25 text-2xs',
        tone === 'on-accent' ? 'ui-kbd-on-accent' : 'border-border-subtle bg-sunken-2 text-fg-3',
        className,
      )}
    >
      {parts.map((p, i) =>
        p.toLowerCase() === 'enter' ? (
          <CornerDownLeft key={i} size={10} strokeWidth={2.2} aria-label="Enter" />
        ) : (
          <span key={i}>{GLYPH[p.toLowerCase()] ?? p}</span>
        ),
      )}
    </kbd>
  );
}
