import { ChevronDown, ChevronUp, Clock, Pencil, Reply, RotateCw, WifiOff, X, Zap } from 'lucide-react';
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { promoteQueued, removeQueued, retryQueued, updateQueued, useFeature, useQueued, type QueuedItem } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Button, IconButton, Spinner, cx } from '../common';
import { QUEUE_EDIT_KEY } from '../app/route';
import { pushToast } from '../app/toastStore';

const warn = (what: string) => (e: unknown) => pushToast({ kind: 'error', title: `Couldn't ${what}`, body: e instanceof Error ? e.message : String(e), ttl: 6000 });

/** Whether "Steer now" still changes something: a message that joins the turn may be waiting for a long command. */
const canHurry = (q: Pick<QueuedItem, 'delivery' | 'keepTools'>) => q.delivery !== 'steer' || q.keepTools;

/** The queued message Ctrl Enter (an empty composer, a running turn) steers: the first one that can be. */
export function steerTarget<T extends Pick<QueuedItem, 'delivery' | 'keepTools' | 'status'>>(queued: readonly T[]): T | null {
  return queued.find((q) => canHurry(q) && q.status !== 'sending' && q.status !== 'failed') ?? null;
}

function whenText(q: QueuedItem): string {
  if (q.status === 'offline') return 'sends when the daemon is back';
  if (q.status === 'sending') return 'sending…';
  if (q.status === 'failed') return q.error ? `failed: ${q.error}` : 'failed';
  return q.delivery === 'steer' ? 'at the next step' : q.delivery === 'interrupt' ? 'interrupting…' : 'after this turn';
}

/**
 * Queued tab attached to the composer top (DESIGN.md §6.14, --bg-sunken-2): clock · "Queued" ·
 * count · first queued text · "after this turn" · Steer now (re-sends with `delivery: steer`) ·
 * edit · remove. Several queued messages expand into a list. ↑ in an empty composer edits the last
 * one inline (Enter saves, Esc cancels). Offline sends show "sends when the daemon is back";
 * failed ones offer Retry. A quick reply (docs/QUICK_REPLY.md) shows below its message.
 */
export function QueuedTab({ sessionId }: { sessionId: SessionId }) {
  const queued = useQueued(sessionId);
  const [editing, setEditing] = useUiValue<string | null>(QUEUE_EDIT_KEY(sessionId), null);
  const [expanded, setExpanded] = useState(true);
  const canEdit = useFeature('update_queued') !== false;
  const canRemove = useFeature('remove_queued') !== false;
  const canSteer = useFeature('promote_queued') !== false || canRemove;
  if (!queued.length) return null;
  const many = queued.length > 1;
  const keyId = steerTarget(queued)?.id ?? null;
  const props = { sessionId, editing, setEditing, canEdit, canRemove, canSteer, keyId };

  if (!many) {
    return (
      <div role="region" aria-label="Queued messages" className="mx-4 rounded-t-lg border border-b-0 border-border bg-sunken-2">
        <QueuedRow item={queued[0]!} label {...props} />
      </div>
    );
  }
  return (
    <div role="region" aria-label="Queued messages" className="mx-4 rounded-t-lg border border-b-0 border-border bg-sunken-2">
      <div className="flex min-h-8.5 items-center gap-2.5 py-1 pr-1 pl-3 text-xs text-fg-3">
        <Label count={queued.length} />
        <span className="min-w-0 flex-1 truncate">{expanded ? (queued.every((q) => q.delivery === 'steer') ? 'Delivered at the next step' : 'Run in order after this turn') : queued[0]!.text}</span>
        <IconButton label={expanded ? 'Collapse queued list' : 'Expand queued list'} size={24} aria-expanded={expanded} onClick={() => setExpanded((v) => !v)}>
          {expanded ? <ChevronDown size={14} strokeWidth={1.75} /> : <ChevronUp size={14} strokeWidth={1.75} />}
        </IconButton>
      </div>
      {expanded ? (
        <ol className="max-h-37 overflow-y-auto border-t border-border-subtle pb-1">
          {queued.map((q) => (
            <li key={q.id}>
              <QueuedRow item={q} {...props} />
            </li>
          ))}
        </ol>
      ) : null}
    </div>
  );
}

function Label({ count }: { count: number }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 font-semibold text-fg-2">
      <Clock size={14} strokeWidth={1.75} aria-hidden />
      Queued
      <span className="tnum inline-grid h-4 min-w-4 place-items-center rounded-full bg-active px-1 text-[10.5px] leading-none text-fg-2">{count}</span>
    </span>
  );
}

interface RowProps {
  item: QueuedItem;
  label?: boolean;
  sessionId: SessionId;
  editing: string | null;
  setEditing(id: string | null): void;
  canEdit: boolean;
  canRemove: boolean;
  canSteer: boolean;
  /** The row Ctrl Enter steers (its tooltip names the key). */
  keyId: string | null;
}

function QueuedRow({ item: q, label, sessionId, editing, setEditing, canEdit, canRemove, canSteer, keyId }: RowProps) {
  const keyTarget = keyId === q.id;
  const isEditing = editing === q.id;
  const failed = q.status === 'failed';
  const pending = q.status === 'sending';
  const row = (
    <div className={cx('flex min-h-8.5 items-center gap-2.5 py-1 pr-1 text-xs text-fg-3', label ? 'pl-3' : 'pl-9')}>
      {label ? <Label count={1} /> : null}
      {isEditing ? (
        <EditField item={q} sessionId={sessionId} onDone={() => setEditing(null)} />
      ) : (
        <>
          <span className={cx('min-w-0 flex-1 truncate text-fg-2', failed && 'text-danger')} title={q.text}>
            {q.text || <i className="text-fg-3">(attachments only)</i>}
          </span>
          <span className={cx('flex shrink-0 items-center gap-1.5', failed ? 'text-danger' : q.status === 'offline' && 'text-warn')}>
            {pending ? <Spinner size={11} decorative /> : q.status === 'offline' ? <WifiOff size={12} strokeWidth={1.75} aria-hidden /> : null}
            <span className="max-w-60 truncate">{whenText(q)}</span>
          </span>
          {failed ? (
            <Button size="sm" variant="ghost" icon={<RotateCw size={13} strokeWidth={1.75} aria-hidden />} onClick={() => retryQueued(q.id)}>
              Retry
            </Button>
          ) : canSteer && canHurry(q) && !pending ? (
            <Button size="sm" variant="ghost" title={`Deliver now; a long command moves to the background${keyTarget ? ' (Ctrl Enter)' : ''}`} icon={<Zap size={13} strokeWidth={1.75} aria-hidden />} onClick={() => void promoteQueued(sessionId, q.id).catch(warn('steer the message'))}>
              Steer now
            </Button>
          ) : null}
          {canEdit && !pending ? (
            <IconButton label="Edit queued message" size={24} onClick={() => setEditing(q.id)}>
              <Pencil size={13} strokeWidth={1.75} />
            </IconButton>
          ) : null}
          {canRemove || q.local ? (
            <IconButton label="Remove queued message" size={24} onClick={() => void removeQueued(sessionId, q.id).catch(warn('remove the message'))}>
              <X size={14} strokeWidth={1.75} />
            </IconButton>
          ) : null}
        </>
      )}
    </div>
  );
  if (!q.quickReply || isEditing) return row;
  return (
    <>
      {row}
      <div role="note" aria-label="Quick reply" className={cx('selectable flex max-h-24 gap-1.5 overflow-y-auto pr-3 pb-2 text-xs leading-normal text-fg-2', label ? 'pl-3' : 'pl-9')}>
        <Reply size={14} strokeWidth={1.75} className="mt-0.5 shrink-0 text-fg-3" aria-hidden />
        <span className="min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere]">{q.quickReply}</span>
      </div>
    </>
  );
}

function EditField({ item, sessionId, onDone }: { item: QueuedItem; sessionId: SessionId; onDone(): void }) {
  const [text, setText] = useState(item.text);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  const save = () => {
    const t = text.trim();
    // Back to this pane's composer (split view), not the first composer in the DOM.
    const pane = ref.current?.closest('section[data-pane]') ?? document;
    onDone();
    if (t && t !== item.text) void updateQueued(sessionId, item.id, t).catch(warn('edit the message'));
    requestAnimationFrame(() => pane.querySelector<HTMLTextAreaElement>('textarea[data-composer]')?.focus());
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === 'Enter') {
      e.preventDefault();
      save();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onDone();
    }
  };
  return (
    <>
      <input
        ref={ref}
        aria-label="Edit queued message"
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={onDone}
        className="h-6.5 min-w-0 flex-1 rounded-sm border border-border bg-sunken px-2 text-xs text-fg outline-none focus-visible:outline-2 focus-visible:outline-focus"
      />
      <Button size="sm" variant="primary" onMouseDown={(e) => e.preventDefault()} onClick={save}>
        Save
      </Button>
    </>
  );
}
