import { Check, CircleAlert, CirclePause } from 'lucide-react';
import type { StatusGlyphKind } from '@/lib/api';
import { cx } from './cx';
import { Spinner } from './Spinner';

export const GLYPH_LABEL: Record<StatusGlyphKind, string> = {
  needs_you: 'Needs you',
  error: 'Error',
  stalled: 'Stalled',
  running: 'Running',
  interrupted: 'Interrupted',
  unread: 'Unread',
  idle: 'Idle',
  done: 'Done',
};

/**
 * One glyph per session state in a 16 px box (DESIGN.md §6.3). Shape carries the meaning; color is
 * redundant. `idle` renders an empty box unless `showIdle` (rail, recent lists: 7 px hollow ring).
 */
export function StatusGlyph({
  kind,
  showIdle = false,
  className,
  size = 16,
  progress,
}: {
  kind: StatusGlyphKind;
  showIdle?: boolean;
  className?: string;
  size?: 14 | 16;
  progress?: number | null;
}) {
  const box = cx('relative inline-flex shrink-0 items-center justify-center', size === 14 ? 'size-3.5' : 'size-4', className);
  switch (kind) {
    case 'running':
      return (
        <span className={box}>
          <Spinner size={size === 14 ? 11 : 12} label={GLYPH_LABEL.running} progress={progress} />
        </span>
      );
    case 'needs_you':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.needs_you}>
          <span aria-hidden className="ui-attn-halo absolute inset-px rounded-full border-[1.5px] border-st-attn" />
          <span aria-hidden className="size-2 rounded-full bg-st-attn ring-3 ring-warn-ring" />
        </span>
      );
    case 'unread':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.unread}>
          <span aria-hidden className="size-2 rounded-full bg-st-unread" />
        </span>
      );
    case 'error':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.error}>
          <CircleAlert size={14} strokeWidth={2} className="text-st-error" aria-hidden />
        </span>
      );
    case 'stalled':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.stalled}>
          <span aria-hidden className="size-3 rounded-full border-2 border-dashed border-st-attn" />
        </span>
      );
    case 'interrupted':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.interrupted}>
          <CirclePause size={14} strokeWidth={1.75} className="text-fg-3" aria-hidden />
        </span>
      );
    case 'done':
      return (
        <span className={box} role="img" aria-label={GLYPH_LABEL.done}>
          <Check size={14} strokeWidth={2.25} className="text-st-done" aria-hidden />
        </span>
      );
    case 'idle':
      return showIdle ? (
        <span className={box} role="img" aria-label={GLYPH_LABEL.idle}>
          <span aria-hidden className="size-1.75 rounded-full border-[1.5px] border-st-idle" />
        </span>
      ) : (
        <span className={box} aria-hidden />
      );
  }
}
