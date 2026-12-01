import { ArrowDownWideNarrow, FileDiff } from 'lucide-react';
import { useMemo, useState } from 'react';
import { useChangedFiles, type ChangedFile } from '@/lib/api';
import { splitPath } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { Segmented } from '../common';
import { InspectorEmpty, InspectorSection } from './Inspector';
import { ReviewSheet } from './ReviewSheet';

function FileRow({ f, onOpen }: { f: ChangedFile; onOpen(path: string): void }) {
  const { dir, base } = splitPath(f.path);
  return (
    <button
      type="button"
      onClick={() => onOpen(f.path)}
      title={f.path}
      aria-label={`${f.path}, ${f.added} added, ${f.removed} removed. Review`}
      className="tnum -mx-1.5 grid h-6.5 w-[calc(100%+12px)] grid-cols-[minmax(0,1fr)_auto] items-center gap-2 rounded-sm px-1.5 text-left text-xs hover:bg-hover"
    >
      <span className="truncate font-mono text-code-sm leading-4.5">
        <span className="text-fg-3">{dir}</span>
        <span className="text-fg-2">{base}</span>
      </span>
      <span className="flex gap-1.25 font-semibold">
        {f.added ? <span className="text-ok">+{f.added}</span> : null}
        {f.removed ? <span className="text-danger">−{f.removed}</span> : null}
      </span>
    </button>
  );
}

/** Changed files (DESIGN.md §6.16): dir text-3 + basename text-2 (mono 11.5) and `+N −N`; click opens the review sheet. */
export function ChangedFilesSection({ sessionId }: { sessionId: SessionId }) {
  const files = useChangedFiles(sessionId);
  const [review, setReview] = useState<string | null | false>(false);
  if (!files.length) return null;
  const shown = files.slice(0, 8);
  return (
    <InspectorSection
      icon={<FileDiff size={14} strokeWidth={1.75} />}
      title="Changed files"
      count={files.length}
    >
      <div className="flex flex-col">
        {shown.map((f) => (
          <FileRow key={f.path} f={f} onOpen={setReview} />
        ))}
      </div>
      {files.length > shown.length ? (
        <button type="button" onClick={() => setReview(null)} className="mt-1 text-xs font-medium text-accent-text hover:underline">
          {files.length - shown.length} more · review all
        </button>
      ) : null}
      {review !== false ? <ReviewSheet sessionId={sessionId} focusPath={review} onClose={() => setReview(false)} /> : null}
    </InspectorSection>
  );
}

type Sort = 'order' | 'path' | 'size';

/** Files tab: the full list with sorting (first touched / path / most changed). */
export function FilesTab({ sessionId }: { sessionId: SessionId }) {
  const files = useChangedFiles(sessionId);
  const [sort, setSort] = useState<Sort>('order');
  const [review, setReview] = useState<string | null | false>(false);
  const sorted = useMemo(() => {
    const list = [...files];
    if (sort === 'path') list.sort((a, b) => a.path.localeCompare(b.path));
    else if (sort === 'size') list.sort((a, b) => b.added + b.removed - (a.added + a.removed));
    return list;
  }, [files, sort]);
  if (!files.length) return <InspectorEmpty>No files changed in this session yet.</InspectorEmpty>;
  const totals = files.reduce((a, f) => ({ added: a.added + f.added, removed: a.removed + f.removed }), { added: 0, removed: 0 });
  return (
    <div>
      <div className="mb-3 flex items-center gap-2">
        <ArrowDownWideNarrow size={14} strokeWidth={1.75} className="text-fg-3" aria-hidden />
        <Segmented<Sort>
          label="Sort files"
          value={sort}
          onChange={setSort}
          items={[
            { value: 'order', label: 'Order' },
            { value: 'path', label: 'Path' },
            { value: 'size', label: 'Size' },
          ]}
        />
        <span className="tnum ml-auto text-xs font-semibold">
          <span className="text-ok">+{totals.added}</span> <span className="text-danger">−{totals.removed}</span>
        </span>
      </div>
      <div className="flex flex-col">
        {sorted.map((f) => (
          <FileRow key={f.path} f={f} onOpen={setReview} />
        ))}
      </div>
      <button type="button" onClick={() => setReview(null)} className="mt-3 text-xs font-medium text-accent-text hover:underline">
        Review all changes
      </button>
      {review !== false ? <ReviewSheet sessionId={sessionId} focusPath={review} onClose={() => setReview(false)} /> : null}
    </div>
  );
}
