import { CircleAlert, Info, TriangleAlert } from 'lucide-react';
import type { ReactNode } from 'react';
import type { Notice } from '@/lib/api';
import { Spinner, cx } from '../common';

export type NoticeGlyph = 'info' | 'warn' | 'error' | 'spinner' | 'stall';

/** Pick a glyph from the notice text: retries spin, slow providers get the stalled ring. */
export function noticeGlyph(n: Pick<Notice, 'level' | 'message'>): NoticeGlyph {
  if (/^retrying|retry in|retrying in/i.test(n.message)) return 'spinner';
  if (/no tokens|slow|stalled/i.test(n.message)) return 'stall';
  return n.level;
}

function Glyph({ kind }: { kind: NoticeGlyph }) {
  switch (kind) {
    case 'spinner':
      return <Spinner size={12} decorative />;
    case 'stall':
      return (
        <svg width={12} height={12} viewBox="0 0 16 16" aria-hidden className="text-st-attn">
          <circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" strokeWidth="2" strokeDasharray="3.2 2.4" />
        </svg>
      );
    case 'error':
      return <CircleAlert size={13} strokeWidth={1.75} aria-hidden className="text-danger" />;
    case 'warn':
      return <TriangleAlert size={13} strokeWidth={1.75} aria-hidden className="text-warn" />;
    default:
      return <Info size={13} strokeWidth={1.75} aria-hidden />;
  }
}

/**
 * Inline notice (DESIGN.md §6.12: 12 px, text-3, glyph): "Retrying in 4s · provider 429 (attempt 2
 * of 5)", "No tokens for 6m · z.ai is slow; the request is still open" + "Retry now".
 * Lane "transcript".
 */
export function InlineNotice({ notice, glyph, action, className }: { notice: Pick<Notice, 'level' | 'message'>; glyph?: NoticeGlyph; action?: ReactNode; className?: string }) {
  return (
    <div className={cx('tx-notice', className)}>
      <span className="tx-notice-glyph">
        <Glyph kind={glyph ?? noticeGlyph(notice)} />
      </span>
      <span className="tx-notice-text">{notice.message}</span>
      {action}
    </div>
  );
}
