import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { cx } from '../../common';

export interface WindowedProps {
  count: number;
  /** Fixed line height in px (lines never wrap inside a windowed view). */
  lineHeight: number;
  /** Height of the inner scroll box in px. */
  height?: number;
  renderLine(index: number): ReactNode;
  /** Start scrolled to the end (terminal tails). */
  startAtEnd?: boolean;
  className?: string;
  label?: string;
}

const OVERSCAN = 20;

/**
 * Windowed list of fixed-height lines in an inner scroll box (frontend-perf §3.5, §7.7): a
 * 20,000-line log expands in ~10 ms because only the visible lines + 20 overscan are mounted.
 * Lane "transcript".
 */
export function Windowed({ count, lineHeight, height = 420, renderLine, startAtEnd = false, className, label }: WindowedProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(0);
  useLayoutEffect(() => {
    const el = ref.current;
    if (el && startAtEnd) {
      el.scrollTop = el.scrollHeight;
      setTop(el.scrollTop);
    }
  }, [startAtEnd]);
  const boxH = Math.min(height, count * lineHeight);
  const first = Math.max(0, Math.floor(top / lineHeight) - OVERSCAN);
  const last = Math.min(count, Math.ceil((top + boxH) / lineHeight) + OVERSCAN);
  const items: ReactNode[] = [];
  for (let i = first; i < last; i++) items.push(renderLine(i));
  return (
    <div
      ref={ref}
      role="region"
      aria-label={label}
      tabIndex={0}
      className={cx('tx-windowed', className)}
      style={{ height: boxH }}
      onScroll={(e) => setTop(e.currentTarget.scrollTop)}
    >
      <div style={{ height: count * lineHeight, position: 'relative' }}>
        <div style={{ position: 'absolute', left: 0, right: 0, top: 0, transform: `translateY(${first * lineHeight}px)` }}>{items}</div>
      </div>
    </div>
  );
}
