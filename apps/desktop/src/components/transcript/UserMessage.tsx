import { Bot, ChevronDown, EyeOff, FileClock, GitFork, History, Info, Layers, MoreHorizontal, Pencil, Redo2, Shield, Undo2, type LucideIcon } from 'lucide-react';
import { memo, useMemo, useState, type ReactNode } from 'react';
import { useFeature, useFileRewinds, useMessage, useSession } from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import { formatClock } from '@/lib/format';
import type { AttachmentMeta, Message, MessageId, SessionId } from '@/lib/protocol/types';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { Lightbox, Menu, cx, type MenuItem } from '../common';
import { AttachmentThumb } from './AttachmentThumb';
import { CopyButton } from './CopyButton';
import { FileChip } from './FileChip';
import { plural, startFileRewind, undoableRewind } from './fileRewind';
import { ForkChips } from './ForkBanner';
import { forkToComposer, removeTurn, rewindTo, useSummaryGuard } from './messageActions';
import { MessageEditor } from './MessageEditor';
import { QuickReply } from './QuickReply';

export interface OriginInfo {
  label: string;
  icon: LucideIcon;
  /** `session:<id>` origins: the source session id (label resolved from its title). */
  sessionId?: string;
}

/** Origin label for messages not typed by the user (DESIGN.md §6.7). Null for the user. */
export function originInfo(origin: string): OriginInfo | null {
  if (origin === 'user' || origin === 'assistant') return null;
  if (origin === 'watchguard') return { label: 'Watchguard', icon: Shield };
  if (origin === 'orchestrator') return { label: 'Orchestrator', icon: Bot };
  if (origin === 'system') return { label: 'System', icon: Info };
  if (origin.startsWith('session:')) return { label: 'From session', icon: Layers, sessionId: origin.slice('session:'.length) };
  // An agent's report the daemon queued in its parent (data from another agent).
  if (origin.startsWith('subagent:')) return { label: 'From agent', icon: Bot, sessionId: origin.slice('subagent:'.length) };
  return { label: origin.charAt(0).toUpperCase() + origin.slice(1), icon: Info };
}

/** User text with `inline code` chips; no other markdown (the user's voice is plain). */
function richText(text: string): ReactNode[] {
  const parts = text.split('`');
  if (parts.length < 3) return [text];
  return parts.map((p, i) => (i % 2 === 1 && i < parts.length - 1 ? <code key={i}>{p}</code> : p));
}

const CLAMP_LINES = 30;
const CLAMP_CHARS = 4000;

export function messageText(m: Message): string {
  let text = '';
  for (const p of m.parts) if (p.type === 'text') text += (text ? '\n\n' : '') + p.text;
  return text;
}

function SessionOrigin({ info }: { info: OriginInfo }) {
  const s = useSession(info.sessionId);
  const Icon = info.icon;
  return (
    <span className="tx-origin">
      <Icon size={12} strokeWidth={1.75} aria-hidden />
      {info.label}
      {info.sessionId ? (
        <>
          <span aria-hidden className="text-faint">
            ·
          </span>
          <span className="truncate">{s?.title ?? info.sessionId}</span>
        </>
      ) : null}
    </span>
  );
}

/**
 * Runs once the menu has closed and handed focus back to its trigger: a dialog opened first would
 * see that focus move as "outside" and close.
 */
const afterMenu = (run: () => void) => void setTimeout(run, 0);

/** "Rewind files to here", "Rewind conversation and files" and, while that rewind stands, its undo (docs/CHECKPOINTS_PLAN.md). */
function fileRewindItems(
  sid: SessionId,
  m: Message,
  running: boolean,
  undoable: { id: string; files: number } | null,
  guard: (seq: number, run: (allowSummaryReset: boolean) => void) => void,
): MenuItem[] {
  const items: MenuItem[] = [
    {
      label: running ? 'Stop and rewind files to here' : 'Rewind files to here',
      icon: <FileClock size={14} />,
      description: 'Files the agent changed from here on go back to how they were. The conversation stays.',
      onSelect: () => afterMenu(() => void startFileRewind(sid, { messageId: m.id })),
    },
    {
      label: running ? 'Stop and rewind conversation and files' : 'Rewind conversation and files',
      icon: <History size={14} />,
      description: 'The files go back too, and this message and everything after it leave the context.',
      onSelect: () => guard(m.seq, (allowSummaryReset) => afterMenu(() => void startFileRewind(sid, { messageId: m.id }, { conversation: true, allowSummaryReset }))),
    },
  ];
  if (undoable) {
    const id = undoable.id;
    items.push({
      label: running ? 'Stop and undo file rewind' : 'Undo file rewind',
      icon: <Redo2 size={14} />,
      description: `Puts back the ${plural(undoable.files, 'file')} that rewind changed.`,
      onSelect: () => afterMenu(() => void startFileRewind(sid, { rewindId: id })),
    });
  }
  return items;
}

export interface UserMessageProps {
  sessionId: SessionId;
  messageId: MessageId;
  /** The latest user message of the session (offers "Edit and resend"). */
  last?: boolean;
}

/**
 * User turn (DESIGN.md §6.7): right-aligned sans bubble (14 px / 1.6, radius 18, max 86 %), image
 * thumbnails (184 × 115, lightbox) and file chips above it, an origin label + dashed transparent
 * bubble for watchguard / orchestrator / other sessions. Hover (or focus) shows the time, Copy and,
 * on the latest message, Edit (puts the text back in the composer). Very long pastes clamp to 30
 * lines with "Show all". Lane "transcript".
 */
export const UserMessage = memo(function UserMessage({ sessionId, messageId, last = false }: UserMessageProps) {
  const m = useMessage(sessionId, messageId);
  const [viewer, setViewer] = useState<number | null>(null);
  const [expanded, setExpanded] = useUiValue(`tx:user-open:${messageId}`, false);
  const [editing, setEditing] = useUiValue(`tx:user-edit:${messageId}`, false);
  const canFork = useFeature('fork_session') !== false;
  const canRemove = useFeature('discard_messages') !== false;
  // A daemon without removing (older) cannot rewind files either.
  const canRewindFiles = useFeature('preview_file_rewind') !== false && canRemove;
  const running = isRunningStatus(useSession(sessionId)?.status);
  const rewinds = useFileRewinds(canRewindFiles ? sessionId : null);
  const undoable = useMemo(() => undoableRewind(rewinds, messageId), [rewinds, messageId]);
  const { guard, dialog } = useSummaryGuard(sessionId);
  const forkMids = useMemo(() => [messageId], [messageId]);
  const { images, files, text } = useMemo(() => {
    const images: AttachmentMeta[] = [];
    const files: AttachmentMeta[] = [];
    if (m) for (const p of m.parts) if (p.type === 'attachment') (p.attachment.kind.type === 'image' ? images : files).push(p.attachment);
    return { images, files, text: m ? messageText(m) : '' };
  }, [m]);
  if (!m) return null;
  if (editing) return <MessageEditor sessionId={sessionId} message={m} last={last} onClose={() => setEditing(false)} />;
  const origin = originInfo(m.origin);
  const lines = text.split('\n');
  const clamp = !expanded && (lines.length > CLAMP_LINES || text.length > CLAMP_CHARS);
  const wide = lines.some((l) => l.length > 60);
  const shown = clamp ? lines.slice(0, CLAMP_LINES).join('\n').slice(0, CLAMP_CHARS) : text;
  return (
    <div className="tx-user group">
      {images.length || files.length ? (
        <div className="tx-attachments">
          {images.map((a, i) => (
            <AttachmentThumb key={a.id} attachment={a} onOpen={() => setViewer(i)} />
          ))}
          {files.map((a) => (
            <FileChip key={a.id} attachment={a} />
          ))}
        </div>
      ) : null}
      {origin ? <SessionOrigin info={origin} /> : null}
      {text ? (
        <div className="tx-bubble-wrap">
          <div className="tx-user-actions" role="toolbar" aria-label="Message actions">
            {/* A wide bubble leaves room only for the buttons; the time is on the Copy tooltip's row then. */}
            {wide ? null : (
              <span className="tnum tx-user-time" title={new Date(m.created_at).toLocaleString()}>
                {formatClock(m.created_at)}
              </span>
            )}
            <CopyButton text={text} iconOnly label="Copy message" />
            {!origin && (canFork || canRemove) ? (
              <button type="button" className="tx-icon-btn" aria-label="Edit and send again" title="Edit and send again: in a fork, or rewind to here" onClick={() => setEditing(true)}>
                <Pencil size={14} strokeWidth={1.75} aria-hidden />
              </button>
            ) : last && !origin ? (
              <button
                type="button"
                className="tx-icon-btn"
                aria-label="Edit and resend"
                title="Edit and resend"
                onClick={() => {
                  setUiValue(`draft:${sessionId}`, text);
                  requestAnimationFrame(() => (document.querySelector('textarea[aria-label="Message"]') as HTMLTextAreaElement | null)?.focus());
                }}
              >
                <Pencil size={14} strokeWidth={1.75} aria-hidden />
              </button>
            ) : null}
            {canFork ? (
              <button type="button" className="tx-icon-btn" aria-label="Fork from before this message" title="Fork: a new session with the context before this message" onClick={() => void forkToComposer(sessionId, m.id, 'before')}>
                <GitFork size={14} strokeWidth={1.75} aria-hidden />
              </button>
            ) : null}
            {canRemove ? (
              <Menu
                label="More message actions"
                align="end"
                trigger={
                  <button type="button" className="tx-icon-btn" aria-label="More message actions" title="More">
                    <MoreHorizontal size={14} strokeWidth={1.75} aria-hidden />
                  </button>
                }
                items={[
                  {
                    label: running ? 'Stop and rewind to here' : 'Rewind to here',
                    icon: <Undo2 size={14} />,
                    description: 'This message and everything after it leave the context. The text comes back to the composer.',
                    onSelect: () => guard(m.seq, (allowSummaryReset) => void rewindTo(sessionId, m.id, { allowSummaryReset })),
                  },
                  {
                    label: running ? 'Stop and remove from context' : 'Remove from context',
                    icon: <EyeOff size={14} />,
                    description: 'This turn leaves the context; later turns stay. You can restore it.',
                    onSelect: () => guard(m.seq, (allowSummaryReset) => void removeTurn(sessionId, m.id, allowSummaryReset)),
                  },
                  ...(canRewindFiles ? ['separator' as const, ...fileRewindItems(sessionId, m, running, undoable, guard)] : []),
                ]}
              />
            ) : null}
          </div>
          <div className={cx('tx-bubble selectable', origin && 'is-origin', clamp && 'is-clamped')}>{richText(shown)}</div>
          {clamp || (expanded && (lines.length > CLAMP_LINES || text.length > CLAMP_CHARS)) ? (
            <button type="button" className="tx-bubble-more" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
              <ChevronDown size={12} strokeWidth={2} aria-hidden className={cx('tx-chev-down', expanded && 'is-open')} />
              {expanded ? 'Show less' : `Show all ${lines.length.toLocaleString('en-US')} lines`}
            </button>
          ) : null}
        </div>
      ) : null}
      {m.parts.map((p, i) => (p.type === 'quick_reply' ? <QuickReply key={i} text={p.text} /> : null))}
      <ForkChips mids={forkMids} />
      {dialog}
      {viewer !== null ? <Lightbox images={images} index={viewer} onIndexChange={setViewer} onClose={() => setViewer(null)} /> : null}
    </div>
  );
});
