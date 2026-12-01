import type { ReactNode } from 'react';
import { cx } from './cx';

export type TagTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'outline' | 'dashed';

const TONE: Record<TagTone, string> = {
  neutral: 'bg-sunken-2 text-fg-2',
  accent: 'bg-accent-soft text-accent-text',
  ok: 'bg-ok-soft text-ok',
  warn: 'bg-warn-soft text-warn',
  danger: 'bg-danger-soft text-danger',
  outline: 'border border-border text-fg-2',
  dashed: 'border border-dashed border-border-strong text-fg-3',
};

/** 20 px tag, radius xs, 11 px semibold (DESIGN.md §5). */
export function Tag({ tone = 'neutral', className, children, title }: { tone?: TagTone; className?: string; children: ReactNode; title?: string }) {
  return (
    <span title={title} className={cx('tnum inline-flex h-5 shrink-0 items-center gap-1 rounded-xs px-1.75 text-2xs font-semibold tracking-[.01em] whitespace-nowrap', TONE[tone], className)}>
      {children}
    </span>
  );
}
