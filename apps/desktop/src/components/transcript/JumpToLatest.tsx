import { ArrowDown } from 'lucide-react';
import { cx } from '../common';

export interface JumpToLatestProps {
  /** Scrolled up during streaming, or new content arrived below. */
  visible: boolean;
  /** The session is streaming (live dot). */
  live: boolean;
  /** Rows that arrived since the user scrolled away. */
  newCount?: number;
  onJump(): void;
}

/**
 * "Jump to latest" (DESIGN.md §6.6): when visible the fade above the dock grows to 72 px and the
 * pill (live dot · "Jump to latest · 3 new" · arrow) floats inside it, centered on the column, so it
 * never sits on a crisp text line. Fades with opacity only. End / Ctrl End do the same.
 * Lane "transcript".
 */
export function JumpToLatest({ visible, live, newCount = 0, onJump }: JumpToLatestProps) {
  return (
    <div className={cx('tx-jump-zone', visible && 'is-visible')} aria-hidden={!visible}>
      <div className="col tx-jump-col">
        <button type="button" tabIndex={visible ? 0 : -1} onClick={onJump} className="tx-jump" title="Jump to latest (End)">
          {live ? <span className="tx-jump-live" aria-hidden /> : null}
          Jump to latest
          {newCount > 0 ? (
            <span className="tnum tx-jump-count">
              <span aria-hidden className="tx-sep">
                ·
              </span>
              {newCount} new
            </span>
          ) : null}
          <ArrowDown size={13} strokeWidth={1.75} aria-hidden />
        </button>
      </div>
    </div>
  );
}
