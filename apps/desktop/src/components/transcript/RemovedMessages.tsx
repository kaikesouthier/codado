import { ChevronRight, History, Redo2, RotateCcw, Trash2 } from 'lucide-react';
import { memo, useMemo, useState } from 'react';
import { getMessage, useFeature, useFileRewinds, useStoreValue } from '@/lib/api';
import type { Message, MessageId, SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { ConfirmDialog } from '../common/ConfirmDialog';
import { openFileRewind, undoableRewind } from './fileRewind';
import { eraseRemoved, filesChangedIn, restoreRemoved, useSummaryGuard } from './messageActions';
import { Markdown } from './Markdown';
import { messageText } from './UserMessage';

export interface RemovedMessagesProps {
  sessionId: SessionId;
  mids: readonly MessageId[];
  at: number;
}

const plural = (n: number, word: string) => `${n.toLocaleString('en-US')} ${word}${n === 1 ? '' : 's'}`;

/**
 * What one action took out of the context (`discard_messages`): one quiet line, "Removed from
 * context · 4 messages · 2 files stay changed", with Restore and Delete for good. The chevron shows
 * what was said, muted. Files are not rewound, so the line names how many stay changed; after
 * "Rewind conversation and files" it says they were rewound and offers the undo. Lane "transcript".
 */
export const RemovedMessages = memo(function RemovedMessages({ sessionId, mids, at }: RemovedMessagesProps) {
  const [open, setOpen] = useUiValue(`tx:removed:${sessionId}:${at}`, false);
  const [confirmErase, setConfirmErase] = useState(false);
  const eraseFeature = useFeature('erase_messages');
  const { guard, dialog } = useSummaryGuard(sessionId);
  const keys = mids.map((id) => `m:${id}` as const);
  const messages = useStoreValue(keys, () => mids.map((id) => getMessage(sessionId, id)).filter((m): m is Message => !!m), [sessionId, mids]);
  const rewindFeature = useFeature('preview_file_rewind');
  const rewinds = useFileRewinds(rewindFeature !== false ? sessionId : null);
  // The files of these messages went back with them (a standing rewind to one of them).
  const rewound = useMemo(() => {
    for (const id of mids) {
      const r = undoableRewind(rewinds, id);
      if (r) return r;
    }
    return null;
  }, [rewinds, mids]);
  if (!messages.length) return null;
  const files = filesChangedIn(messages);
  const said = messages.flatMap((m) => {
    const text = messageText(m).trim();
    return text ? [{ id: m.id, you: m.role === 'user', text, m }] : [];
  });
  const firstSeq = Math.min(...messages.map((m) => m.seq));
  return (
    <div className="tx-think tx-discarded" data-removed-row>
      <div className="flex min-w-0 items-center gap-1">
        <button type="button" aria-expanded={said.length ? open : undefined} disabled={!said.length} onClick={() => setOpen(!open)} className="tx-think-toggle min-w-0">
          <History size={14} strokeWidth={1.75} aria-hidden />
          <span>{messages.some((m) => m.role === 'user') ? 'Removed from context' : 'Answer removed from context'}</span>
          <span aria-hidden className="text-faint">
            ·
          </span>
          <span className="tnum">{plural(messages.length, 'message')}</span>
          {rewound ? (
            <>
              <span aria-hidden className="text-faint">
                ·
              </span>
              <span className="tnum">{plural(rewound.files, 'file')} rewound</span>
            </>
          ) : files.length ? (
            <>
              <span aria-hidden className="text-faint">
                ·
              </span>
              <span className="tnum" title={files.join('\n')}>
                {plural(files.length, 'file')} stay{files.length === 1 ? 's' : ''} changed
              </span>
            </>
          ) : null}
          {said.length ? <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('tx-chev', open && 'is-open')} /> : null}
        </button>
        <span className="flex-1" />
        <button type="button" className="tx-link-btn" onClick={() => guard(firstSeq, (allow) => void restoreRemoved(sessionId, mids, allow))}>
          <RotateCcw size={12} strokeWidth={1.75} aria-hidden />
          Restore
        </button>
        {rewound ? (
          <button type="button" className="tx-link-btn" onClick={() => openFileRewind(sessionId, { rewindId: rewound.id })}>
            <Redo2 size={12} strokeWidth={1.75} aria-hidden />
            Undo file rewind
          </button>
        ) : null}
        {eraseFeature !== false ? (
          <button type="button" className="tx-link-btn" onClick={() => setConfirmErase(true)}>
            <Trash2 size={12} strokeWidth={1.75} aria-hidden />
            Delete for good
          </button>
        ) : null}
      </div>
      {open && said.length ? (
        <div className="tx-think-full animate-fade-in">
          {said.map((s) => (
            <div key={s.id} className="mb-2 last:mb-0">
              {s.you ? <div className="text-xs font-semibold text-fg-3">You</div> : null}
              <Markdown text={s.text} tone="muted" cacheKey={s.m} />
            </div>
          ))}
        </div>
      ) : null}
      {dialog}
      <ConfirmDialog
        open={confirmErase}
        onOpenChange={setConfirmErase}
        title="Delete these messages for good?"
        body="Their text, tool output and attachments are erased from this computer and from search. This cannot be undone. What they cost still counts."
        confirmLabel="Delete for good"
        destructive
        onConfirm={() => void eraseRemoved(sessionId, mids)}
      />
    </div>
  );
});
