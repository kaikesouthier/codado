import { ChevronDown } from 'lucide-react';
import { memo, useMemo, type ReactNode } from 'react';
import type { HighlightLines } from '@/lib/highlight';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../../common';
import { useHighlight } from '../CodeBlock';
import { buildDiffModel, langFromPath, mergeMarks, toSplitRows, type DiffRow } from './diffModel';
import { Windowed } from './Windowed';

/** Collapsed diffs show this many lines + "Show N more lines" (DESIGN.md §6.10). */
export const DIFF_PREVIEW_LINES = 12;
/** Beyond this, the expanded unified diff renders windowed (fixed 20 px lines). */
const DIFF_WINDOW_AFTER = 400;
const LINE_H = 20;
const NEW_FILE_HUGE = 400;
const NEW_FILE_PREVIEW = 40;

export type DiffLayout = 'unified' | 'split';

export interface DiffViewProps {
  diff: string;
  /** File path (syntax language). */
  path?: string | null;
  /** UI-state key prefix ("Show more" survives virtualization). */
  uiKey: string;
  layout?: DiffLayout;
  /** Lines shown before "Show N more lines" (default 12). */
  previewLines?: number;
  /** A whole new file (write): above 400 lines show the first 40 and "Open full diff". */
  newFile?: boolean;
  className?: string;
}

function CodeText({ row, tokens }: { row: DiffRow; tokens: HighlightLines | null }) {
  // Removed lines stay plain --diff-del-fg (no syntax) so the new code reads first.
  const lineTokens = row.kind !== 'del' && row.newIndex != null && tokens ? tokens[row.newIndex] ?? null : null;
  const segs = mergeMarks(lineTokens, row.text, row.marks);
  return (
    <>
      {segs.map((s, i) => {
        const style = row.kind === 'del' ? undefined : { color: s.color, fontStyle: s.italic ? 'italic' : undefined, fontWeight: s.bold ? 700 : undefined };
        if (s.mark) {
          return (
            <span key={i} className="tx-diff-w" style={style}>
              {s.content}
            </span>
          );
        }
        return style && (s.color || s.italic || s.bold) ? (
          <span key={i} style={style}>
            {s.content}
          </span>
        ) : (
          s.content
        );
      })}
    </>
  );
}

function UnifiedRow({ row, tokens }: { row: DiffRow; tokens: HighlightLines | null }) {
  if (row.kind === 'hunk') {
    return (
      <div role="row" className="tx-diff-ln is-hunk">
        <span className="tx-diff-hunk">{row.text}</span>
      </div>
    );
  }
  return (
    <div role="row" className={cx('tx-diff-ln', row.kind === 'add' && 'is-add', row.kind === 'del' && 'is-del')}>
      <span className="tx-diff-no tnum" aria-hidden>
        {row.oldNo ?? ''}
      </span>
      <span className="tx-diff-no tnum" aria-hidden>
        {row.newNo ?? ''}
      </span>
      <span className="tx-diff-sign" aria-label={row.kind === 'add' ? 'added' : row.kind === 'del' ? 'removed' : undefined}>
        {row.kind === 'add' ? '+' : row.kind === 'del' ? '−' : ''}
      </span>
      <span className="tx-diff-code">
        <CodeText row={row} tokens={tokens} />
      </span>
    </div>
  );
}

function SplitHalf({ row, tokens, side }: { row: DiffRow | null; tokens: HighlightLines | null; side: 'left' | 'right' }) {
  if (!row) return <span className="tx-diff-half is-empty" aria-hidden />;
  const no = side === 'left' ? row.oldNo : row.newNo;
  return (
    <span className={cx('tx-diff-half', row.kind === 'add' && 'is-add', row.kind === 'del' && 'is-del')}>
      <span className="tx-diff-no tnum" aria-hidden>
        {no ?? ''}
      </span>
      <span className="tx-diff-code">
        <CodeText row={row} tokens={tokens} />
      </span>
    </span>
  );
}

/**
 * Diff body (DESIGN.md §6.10): unified by default (gutters 44 + 44 + 20, line numbers 11.5 px),
 * Split on wide cards. Added and context lines keep syntax colors on the add tint (Shiki over the
 * new side, mapped back per line); removed lines are plain --diff-del-fg; word-level highlights on
 * paired lines. First 12 lines + a full-width "Show N more lines" row; huge diffs render windowed.
 * Lane "transcript".
 */
export const DiffView = memo(function DiffView({ diff, path, uiKey, layout = 'unified', previewLines: preview = DIFF_PREVIEW_LINES, newFile = false, className }: DiffViewProps) {
  const model = useMemo(() => buildDiffModel(diff), [diff]);
  const [all, setAll] = useUiValue(`${uiKey}:diff-all`, false);
  const tokens = useHighlight(model.newSide, langFromPath(path), true);
  const rows = model.rows;
  const huge = newFile && rows.length > NEW_FILE_HUGE;
  const previewLines = huge ? NEW_FILE_PREVIEW : preview;
  const limit = all ? rows.length : previewLines;
  const more = rows.length - Math.min(limit, rows.length);
  let body: ReactNode;
  if (layout === 'split') {
    const split = toSplitRows(rows.slice(0, limit));
    body = (
      <div className="tx-diff-inner is-split">
        {split.map((r, i) =>
          r.kind === 'hunk' ? (
            <div key={i} role="row" className="tx-diff-ln is-hunk">
              <span className="tx-diff-hunk">{r.hunk!.text}</span>
            </div>
          ) : (
            <div key={i} role="row" className="tx-diff-split">
              <SplitHalf row={r.left} tokens={tokens} side="left" />
              <SplitHalf row={r.right} tokens={tokens} side="right" />
            </div>
          ),
        )}
      </div>
    );
  } else if (all && rows.length > DIFF_WINDOW_AFTER) {
    body = <Windowed count={rows.length} lineHeight={LINE_H} label="Full diff" className="tx-diff-window" renderLine={(i) => <UnifiedRow key={i} row={rows[i]!} tokens={tokens} />} />;
  } else {
    body = (
      <div className="tx-diff-inner">
        {rows.slice(0, limit).map((r, i) => (
          <UnifiedRow key={i} row={r} tokens={tokens} />
        ))}
      </div>
    );
  }
  return (
    <div className={cx('tx-diff', className)}>
      <div role="table" aria-label={path ? `Diff of ${path}` : 'Diff'} className="tx-diff-scroll">
        {body}
      </div>
      {more > 0 ? (
        <button type="button" className="tx-diff-more" onClick={() => setAll(true)}>
          <ChevronDown size={12} strokeWidth={2} aria-hidden />
          {huge ? `Open full diff · ${rows.length.toLocaleString('en-US')} lines` : `Show ${more.toLocaleString('en-US')} more ${more === 1 ? 'line' : 'lines'}`}
        </button>
      ) : all && rows.length > previewLines ? (
        <button type="button" className="tx-diff-more" onClick={() => setAll(false)}>
          <ChevronDown size={12} strokeWidth={2} aria-hidden className="rotate-180" />
          Show less
        </button>
      ) : null}
    </div>
  );
});
