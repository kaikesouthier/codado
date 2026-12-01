import { FileDiff, X } from 'lucide-react';
import { useEffect, useMemo, useRef } from 'react';
import { getMessages, useChangedFiles, useSession, type ChangedFile } from '@/lib/api';
import type { EditMetadata, SessionId } from '@/lib/protocol/types';
import { metadataOf, parseUnifiedDiff, type DiffLine } from '@/lib/tools';
import { IconButton, Modal, cx } from '../common';

/** The diffs of the calls that touched a file, oldest first. */
export function diffsOf(sid: SessionId, file: ChangedFile): string[] {
  const ids = new Set(file.callIds);
  const out: string[] = [];
  for (const m of getMessages(sid)) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call' || !ids.has(p.call_id)) continue;
      const d = metadataOf<EditMetadata>(p).diff;
      if (d) out.push(d);
    }
  }
  return out;
}

const MAX_LINES = 400;

function DiffBlock({ diff }: { diff: string }) {
  const lines = useMemo(() => parseUnifiedDiff(diff).filter((l) => l.kind !== 'meta'), [diff]);
  const shown = lines.slice(0, MAX_LINES);
  return (
    <div className="overflow-x-auto rounded-lg border border-border-subtle bg-diff-bg font-mono text-code leading-[1.6]">
      <table className="w-full border-collapse">
        <tbody>
          {shown.map((l, i) => (
            <Row key={i} line={l} />
          ))}
        </tbody>
      </table>
      {lines.length > MAX_LINES ? <div className="border-t border-border-subtle px-3 py-1.5 font-ui text-xs text-fg-3">{lines.length - MAX_LINES} more lines not shown</div> : null}
    </div>
  );
}

function Row({ line: l }: { line: DiffLine }) {
  if (l.kind === 'hunk') {
    return (
      <tr className="bg-diff-hunk-bg text-diff-hunk-fg">
        <td colSpan={3} className="px-3 py-0.5 text-code-sm whitespace-pre">
          {l.text}
        </td>
      </tr>
    );
  }
  const add = l.kind === 'add';
  const del = l.kind === 'del';
  return (
    <tr className={cx(add && 'bg-diff-add-bg', del && 'bg-diff-del-bg')}>
      <td className={cx('w-11 px-2 text-right align-top text-code-sm text-fg-3 select-none', add && 'bg-diff-add-gutter', del && 'bg-diff-del-gutter')}>{l.oldNo ?? ''}</td>
      <td className={cx('w-11 px-2 text-right align-top text-code-sm text-fg-3 select-none', add && 'bg-diff-add-gutter', del && 'bg-diff-del-gutter')}>{l.newNo ?? ''}</td>
      <td className={cx('pr-4 pl-2 whitespace-pre', add ? 'text-diff-add-fg' : del ? 'text-diff-del-fg' : 'text-syn-fg')}>
        <span aria-hidden className="mr-2 inline-block w-2 text-fg-3 select-none">
          {add ? '+' : del ? '−' : ' '}
        </span>
        {l.text}
      </td>
    </tr>
  );
}

/**
 * Review sheet (DESIGN.md §6.16 "click opens a review sheet with all diffs of the session"): every
 * changed file with its +/− and the unified diffs of the edits that touched it. Opens scrolled to
 * the clicked file.
 */
export function ReviewSheet({ sessionId, focusPath, onClose }: { sessionId: SessionId; focusPath: string | null; onClose(): void }) {
  const session = useSession(sessionId);
  const files = useChangedFiles(sessionId);
  const bodyRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!focusPath) return;
    requestAnimationFrame(() => bodyRef.current?.querySelector(`[data-path="${CSS.escape(focusPath)}"]`)?.scrollIntoView({ block: 'start' }));
  }, [focusPath]);
  const totals = files.reduce((a, f) => ({ added: a.added + f.added, removed: a.removed + f.removed }), { added: 0, removed: 0 });
  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="Review changes"
      hideTitle
      className="top-[6vh] left-1/2 flex h-[84vh] w-[min(1040px,calc(100vw-48px))] -translate-x-1/2 flex-col overflow-hidden"
    >
      <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-border-subtle pr-2 pl-4">
        <FileDiff size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
        <span className="text-md font-semibold text-fg">Review changes</span>
        <span className="truncate text-xs text-fg-3">{session?.title}</span>
        <span className="tnum ml-auto text-xs text-fg-3">
          {files.length} {files.length === 1 ? 'file' : 'files'} · <span className="text-ok">+{totals.added}</span> <span className="text-danger">−{totals.removed}</span>
        </span>
        <IconButton label="Close" shortcut="Esc" size={28} onClick={onClose}>
          <X size={16} strokeWidth={1.75} />
        </IconButton>
      </div>
      <div ref={bodyRef} className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
        {files.map((f) => (
          <section key={f.path} data-path={f.path} className="mb-6 last:mb-0">
            <h4 className="mb-2 flex items-center gap-2 font-mono text-code-sm text-fg">
              {f.path}
              <span className="tnum font-ui text-xs">
                <span className="text-ok">+{f.added}</span> {f.removed ? <span className="text-danger">−{f.removed}</span> : null}
              </span>
            </h4>
            <div className="flex flex-col gap-2">
              {diffsOf(sessionId, f).map((d, i) => (
                <DiffBlock key={i} diff={d} />
              ))}
            </div>
          </section>
        ))}
        {!files.length ? <p className="m-0 py-10 text-center text-sm text-fg-3">No files changed in this session yet.</p> : null}
      </div>
    </Modal>
  );
}
