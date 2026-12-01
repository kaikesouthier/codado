import { memo, useMemo, useRef, type ReactNode } from 'react';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../../common';
import { useStickOnCommit } from '../context';
import { hasAnsi, parseTerminal, splitLines, type TermLine } from './ansi';
import { Windowed } from './Windowed';

/** Live tail and collapsed tail length (DESIGN.md §6.10). */
export const TERM_TAIL = 12;
/** Expanded output cap before the windowed "Show all" (frontend-perf §7.7). */
export const TERM_CAP = 200;
const LINE_H = 19;

export type TerminalView = 'tail' | 'full' | 'all';

export function TermLineView({ line }: { line: TermLine }) {
  return (
    <>
      {line.map((s, i) =>
        s.color || s.bold || s.italic ? (
          <span key={i} className={cx(s.color && `tx-t-${s.color}`, s.bold && 'font-bold', s.italic && 'italic')}>
            {s.text}
          </span>
        ) : (
          s.text
        ),
      )}
    </>
  );
}

/** Whether the plain-text colorizer already marked something (then errors keep their colors). */
function hasColor(lines: readonly TermLine[] | null): boolean {
  return !!lines?.some((l) => l.some((s) => !!s.color));
}

/** Last `n` lines of `text` without splitting all of it (live output can be megabytes). */
function lastLines(text: string, n: number): string[] {
  let end = text.length;
  if (text.endsWith('\n')) end--;
  let pos = end;
  for (let i = 0; i < n && pos > 0; i++) {
    const nl = text.lastIndexOf('\n', pos - 1);
    pos = nl < 0 ? 0 : nl;
    if (nl < 0) break;
  }
  const chunk = text.slice(pos === 0 ? 0 : pos + 1, end);
  return splitLines(chunk);
}

/** Line count of an append-only string, counted incrementally (live output). */
function useLineCount(text: string): number {
  const ref = useRef<{ text: string; count: number }>({ text: '', count: 0 });
  const prev = ref.current;
  if (text === prev.text) return prev.count;
  let count = 0;
  let from = 0;
  if (prev.text && text.startsWith(prev.text)) {
    count = prev.count - (prev.text.endsWith('\n') || prev.text === '' ? 0 : 1);
    from = prev.text.length;
  }
  for (let i = text.indexOf('\n', from); i >= 0; i = text.indexOf('\n', i + 1)) count++;
  if (text && !text.endsWith('\n')) count++;
  ref.current = { text, count };
  return count;
}

export interface TerminalOutputProps {
  text: string;
  /** Running: show the live tail (last 12 lines) with a caret. */
  live: boolean;
  /** UI-state key prefix (view mode survives virtualization). */
  uiKey: string;
  /** Default view when not live: 'tail' (collapsed head) or 'full'. */
  defaultView?: TerminalView;
  /** Danger tone for error text without ANSI (tool errors). */
  error?: boolean;
  footer?: ReactNode;
  className?: string;
}

/**
 * Terminal body (DESIGN.md §6.10): --term-bg, mono 12.5/19, pre-wrap + overflow-wrap anywhere,
 * ANSI colors (§4.1). Live: last 12 lines with a caret. Done: the tail with "··· N earlier lines"
 * (click: everything the daemon kept, capped at 200 lines, then a windowed "Show all").
 * Lane "transcript".
 */
export const TerminalOutput = memo(function TerminalOutput({ text, live, uiKey, defaultView = 'tail', error = false, footer, className }: TerminalOutputProps) {
  const [view, setView] = useUiValue<TerminalView>(`${uiKey}:term`, defaultView);
  const total = useLineCount(text);
  useStickOnCommit(live);
  const ansi = useMemo(() => hasAnsi(text), [text]);
  const mode: TerminalView = live ? 'tail' : view;
  const shownLines = useMemo(() => {
    if (mode === 'all') return null;
    const n = mode === 'tail' ? TERM_TAIL : TERM_CAP;
    return lastLines(text, n);
  }, [text, mode]);
  const parsed = useMemo(() => (shownLines ? parseTerminal(shownLines, ansi) : null), [shownLines, ansi]);
  const allLines = useMemo(() => (mode === 'all' ? splitLines(text) : null), [text, mode]);
  const hidden = Math.max(0, total - (shownLines?.length ?? total));

  if (!text && !live) return null;
  return (
    <div className={cx('tx-term-wrap', className)}>
      {allLines ? (
        <div className="tx-term is-windowed">
          <Windowed
            count={allLines.length}
            lineHeight={LINE_H}
            startAtEnd
            label="Full output"
            renderLine={(i) => (
              <div key={i} className="tx-term-row">
                <TermLineView line={parseTerminal([allLines[i]!], ansi)[0]!} />
              </div>
            )}
          />
          <button type="button" className="tx-term-fold" onClick={() => setView('tail')}>
            Collapse output
          </button>
        </div>
      ) : (
        <pre className={cx('tx-term selectable', error && !ansi && !hasColor(parsed) && 'is-error')}>
          {hidden > 0 ? (
            live ? (
              <span className="tx-term-fold-static">··· {hidden.toLocaleString('en-US')} earlier lines{'\n'}</span>
            ) : (
              <>
                <button type="button" className="tx-term-fold" onClick={() => setView(mode === 'tail' ? 'full' : 'all')}>
                  ··· {hidden.toLocaleString('en-US')} earlier lines
                  {mode === 'full' ? ' · Show all' : ''}
                </button>
                {'\n'}
              </>
            )
          ) : null}
          {parsed?.map((line, i) => (
            <span key={i}>
              <TermLineView line={line} />
              {i < parsed.length - 1 ? '\n' : null}
            </span>
          ))}
          {live ? <span className="tx-caret is-term" aria-hidden /> : null}
          {!live && mode !== 'tail' && total > TERM_TAIL ? (
            <>
              {'\n'}
              <button type="button" className="tx-term-fold" onClick={() => setView('tail')}>
                Show less
              </button>
            </>
          ) : null}
        </pre>
      )}
      {footer}
    </div>
  );
});
