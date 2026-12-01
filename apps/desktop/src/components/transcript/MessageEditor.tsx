import { GitFork, Undo2, X } from 'lucide-react';
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { useFeature, useSession } from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import type { AttachmentMeta, Message, SessionId } from '@/lib/protocol/types';
import { Button } from '../common';
import { forkAndSend, rewindTo, touchesSummary, useSummaryGuard } from './messageActions';
import { messageText } from './UserMessage';

export interface MessageEditorProps {
  sessionId: SessionId;
  message: Message;
  /** The session's latest message: rewinding loses little, so it is the first choice there. */
  last: boolean;
  onClose(): void;
}

/**
 * A user message turned into an editor, where it stands (docs/FORKS_PLAN.md). The new text goes out
 * in a fork (the chat stays as it is) or after a rewind (what came after leaves the context, and can
 * be restored). Ctrl Enter takes the first choice. Lane "transcript".
 */
export function MessageEditor({ sessionId, message, last, onClose }: MessageEditorProps) {
  const [text, setText] = useState(() => messageText(message));
  const [attachments, setAttachments] = useState<AttachmentMeta[]>(() => message.parts.flatMap((p) => (p.type === 'attachment' ? [p.attachment] : [])));
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLTextAreaElement>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const running = isRunningStatus(useSession(sessionId)?.status);
  const canFork = useFeature('fork_session') !== false;
  const canRewind = useFeature('discard_messages') !== false;
  const { guard, dialog } = useSummaryGuard(sessionId);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
    // Opened near the edge of the transcript, the editor is taller than the bubble it replaced:
    // once the row is measured, all of it (the send buttons too) comes into view.
    const frame = requestAnimationFrame(() => boxRef.current?.scrollIntoView?.({ block: 'nearest' }));
    return () => cancelAnimationFrame(frame);
  }, []);
  const empty = !text.trim() && !attachments.length;
  const ids = attachments.map((a) => a.id);
  const send = (run: () => Promise<boolean>) => {
    setBusy(true);
    void run().then((ok) => {
      setBusy(false);
      if (ok) onClose();
    });
  };
  const inFork = () => send(() => forkAndSend(sessionId, message.id, text.trim(), ids));
  const rewind = () =>
    guard(message.seq, (allowSummaryReset) => send(() => rewindTo(sessionId, message.id, { allowSummaryReset, send: { text: text.trim(), attachments: ids } })));
  // Inside a summary a fork costs nothing extra, so it stays the first choice there too.
  const rewindFirst = canRewind && (!canFork || (last && !touchesSummary(sessionId, message.seq)));
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !empty && !busy) {
      e.preventDefault();
      if (rewindFirst) rewind();
      else inFork();
    }
  };
  const lines = text.split('\n').length;
  const forkButton = canFork ? (
    <Button size="sm" variant={rewindFirst ? 'secondary' : 'primary'} icon={<GitFork size={14} strokeWidth={1.75} />} disabled={empty || busy} onClick={inFork} title="A new session with the context before this message. This chat stays as it is.">
      Send in a fork
    </Button>
  ) : null;
  const rewindButton = canRewind ? (
    <Button
      size="sm"
      variant={rewindFirst ? 'primary' : 'secondary'}
      icon={<Undo2 size={14} strokeWidth={1.75} />}
      disabled={empty || busy}
      onClick={rewind}
      title="This message and everything after it leave the context here. You can restore them."
    >
      {running ? 'Stop, rewind and send' : 'Rewind and send'}
    </Button>
  ) : null;
  return (
    <div ref={boxRef} className="w-full rounded-2xl border border-border bg-raised p-2.5 shadow-composer" data-message-editor>
      {attachments.length ? (
        <div className="mb-1.5 flex flex-wrap gap-1">
          {attachments.map((a) => (
            <span key={a.id} className="inline-flex max-w-56 items-center gap-1 rounded-md border border-border-subtle px-1.5 py-0.5 text-xs text-fg-2">
              <span className="truncate">{a.name}</span>
              <button type="button" aria-label={`Remove ${a.name}`} className="text-fg-3 hover:text-fg" onClick={() => setAttachments(attachments.filter((x) => x.id !== a.id))}>
                <X size={12} strokeWidth={2} aria-hidden />
              </button>
            </span>
          ))}
        </div>
      ) : null}
      <textarea
        ref={ref}
        aria-label="Edit this message"
        value={text}
        rows={Math.min(16, Math.max(2, lines))}
        spellCheck
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKeyDown}
        className="block w-full resize-y bg-transparent px-1.5 py-0.5 text-md leading-[1.6] text-fg outline-none placeholder:text-fg-3"
      />
      <div className="mt-1.5 flex flex-wrap items-center justify-end gap-1.5">
        <Button size="sm" variant="ghost" onClick={onClose}>
          Cancel
        </Button>
        {rewindFirst ? forkButton : rewindButton}
        {rewindFirst ? rewindButton : forkButton}
      </div>
      {dialog}
    </div>
  );
}
