import { Archive, ArchiveRestore, Columns2, Copy, GitFork, MoreHorizontal, Pencil, Trash2 } from 'lucide-react';
import { memo, useEffect, useRef, useState } from 'react';
import { abort, archiveSession, renameSession, useAppSettings, useFeature, useNow, type SessionRowModel } from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import type { SessionId } from '@/lib/protocol/types';
import { forkFromMeta } from '@/lib/protocol/schemas';
import { formatRelativeTime } from '@/lib/format';
import { useUiValue } from '@/lib/uiState';
import { IconButton, Menu, StatusGlyph, cx } from '../common';
import { openSession } from '../app/route';
import { forkWholeSession } from '../transcript/messageActions';
import { pushToast } from '../app/toastStore';
import { DeleteSessionDialog } from './DeleteSessionDialog';
import { Line2Text, PeekCard } from './SessionPeek';

export const SB_RENAME_KEY = 'app:sb-rename';

/**
 * Archive (or bring back) a session from its row. "Stop and archive" stops it first; its agents
 * wind down right after it, so a refusal because one of them still runs is retried for a moment.
 */
async function archiveFromRow(sid: SessionId, archived: boolean, running: boolean): Promise<void> {
  try {
    if (archived && running) await abort(sid);
    for (let attempt = 0; ; attempt++) {
      try {
        await archiveSession(sid, archived);
        return;
      } catch (e) {
        if (!archived || attempt >= 20 || !/running/i.test(e instanceof Error ? e.message : String(e))) throw e;
        await new Promise((r) => setTimeout(r, 250));
      }
    }
  } catch (e) {
    pushToast({ kind: 'error', title: archived ? "Couldn't archive the session" : "Couldn't bring the session back", body: e instanceof Error ? e.message : String(e) });
  }
}

/**
 * Session row (`<a href>` with aria-current; roving tabindex owned by the list): line 1 glyph ·
 * title · time; line 2 = what the session is doing now, only for non-idle or unread rows
 * (DESIGN.md §6.2). Hover actions: rename (F2) and ⋯ (Rename, Open in split, Copy session id,
 * Delete…); a truncated title shows the peek card.
 */
export const SessionRow = memo(function SessionRow({ row, tabStop, onFocusRow }: { row: SessionRowModel; tabStop: boolean; onFocusRow(id: string): void }) {
  const now = useNow(30_000);
  const canFork = useFeature('fork_session') !== false;
  const canArchive = useFeature('archive_session') !== false;
  const compact = useAppSettings().density === 'compact';
  const { session, glyph, line2, open } = row;
  const [renaming, setRenaming] = useUiValue<string | null>(SB_RENAME_KEY, null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const linkRef = useRef<HTMLAnchorElement>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const strong = open || row.unread || glyph === 'needs_you';
  const title = session.title || 'Untitled';
  const editing = renaming === session.id;
  const label = [title, glyphLabel(glyph), line2 ? `${line2.text}${line2.code ?? ''}${line2.suffix}` : null].filter(Boolean).join(', ');

  return (
    <div className="group/row relative">
      {editing ? (
        <RenameRow title={session.title} onDone={(next) => {
          setRenaming(null);
          if (next && next !== session.title) void renameSession(session.id, next).catch(() => pushToast({ kind: 'error', title: 'Rename failed', ttl: 4000 }));
        }} glyph={<StatusGlyph kind={glyph} />} />
      ) : (
        <PeekCard
          row={row}
          canOpen={() => {
            const t = linkRef.current?.querySelector<HTMLElement>('[data-row-title]');
            return !!t && t.scrollWidth > t.clientWidth + 1;
          }}
        >
          <a
            ref={linkRef}
            href={`#session/${session.id}`}
            data-row={session.id}
            aria-current={open ? 'page' : undefined}
            aria-label={label}
            tabIndex={tabStop ? 0 : -1}
            onFocus={() => onFocusRow(session.id)}
            onClick={(e) => {
              e.preventDefault();
              openSession(session.id, { split: e.ctrlKey || e.metaKey });
            }}
            onKeyDown={(e) => {
              if (e.key === 'F2') {
                e.preventDefault();
                setRenaming(session.id);
              } else if (e.key === 'Delete') {
                e.preventDefault();
                setConfirmDelete(true);
              }
            }}
            className={cx(
              'relative grid min-h-8 grid-cols-[16px_minmax(0,1fr)_auto] items-start gap-x-2 rounded-md px-2 py-1.5 no-underline transition-colors duration-(--dur-fast) compact:py-1',
              'focus-visible:-outline-offset-2',
              open ? 'bg-raised text-fg shadow-[var(--shadow-1),var(--hl-top)]' : 'text-fg-2 hover:bg-hover',
            )}
          >
            <span className="flex h-5 items-center">
              <StatusGlyph kind={glyph} />
            </span>
            <span data-row-title className={cx('truncate text-sm leading-5', strong ? 'font-semibold text-fg' : '')}>
              {forkFromMeta(session.meta) ? <GitFork size={12} strokeWidth={1.75} aria-hidden className="mr-1 inline-block align-[-1px] text-fg-3" /> : null}
              {title}
            </span>
            {/* While the hover actions (Rename, More: 50 px) show, the hidden time keeps 40 px so the
                truncated title ends before them instead of under them. */}
            <span className={cx('tnum text-2xs leading-5 text-fg-3', menuOpen ? 'invisible min-w-10' : 'group-hover/row:invisible group-hover/row:min-w-10 group-focus-within/row:invisible group-focus-within/row:min-w-10')}>
              {formatRelativeTime(session.updated_at, now)}
            </span>
            {/* Compact: one line for every row, so the height never depends on the status. */}
            {line2 && !compact ? <Line2Text line={line2} className="tnum col-start-2 col-end-4 h-4.25 truncate text-xs leading-4.25" /> : null}
          </a>
        </PeekCard>
      )}
      {!editing ? (
        <div className={cx('absolute top-1 right-1 flex items-center gap-0.5', menuOpen ? 'flex' : 'hidden group-hover/row:flex group-focus-within/row:flex')}>
          <IconButton label="Rename" shortcut="F2" size={24} tabIndex={-1} onClick={() => setRenaming(session.id)}>
            <Pencil size={13} strokeWidth={1.75} />
          </IconButton>
          <Menu
            align="start"
            side="bottom"
            label="Session actions"
            open={menuOpen}
            onOpenChange={setMenuOpen}
            trigger={
              <IconButton label="More actions" size={24} tabIndex={-1} noTooltip>
                <MoreHorizontal size={14} strokeWidth={1.75} />
              </IconButton>
            }
            items={[
              { label: 'Rename', icon: <Pencil size={14} />, shortcut: 'F2', onSelect: () => setRenaming(session.id) },
              ...(canFork ? [{ label: 'Fork session', icon: <GitFork size={14} />, onSelect: () => void forkWholeSession(session.id) }] : []),
              { label: 'Open in split', icon: <Columns2 size={14} />, shortcut: 'Ctrl+Click', disabled: open, onSelect: () => openSession(session.id, { split: true }) },
              ...(canArchive
                ? [
                    {
                      label: session.archived_at ? 'Unarchive' : isRunningStatus(session.status) ? 'Stop and archive' : 'Archive',
                      icon: session.archived_at ? <ArchiveRestore size={14} /> : <Archive size={14} />,
                      onSelect: () => void archiveFromRow(session.id, !session.archived_at, isRunningStatus(session.status)),
                    },
                  ]
                : []),
              {
                label: 'Copy session id',
                icon: <Copy size={14} />,
                onSelect: () => void navigator.clipboard?.writeText(session.id).then(() => pushToast({ kind: 'info', title: 'Session id copied', body: session.id, ttl: 2500 })),
              },
              'separator',
              { label: 'Delete…', icon: <Trash2 size={14} />, destructive: true, onSelect: () => setConfirmDelete(true) },
            ]}
          />
        </div>
      ) : null}
      {confirmDelete ? <DeleteSessionDialog session={session} open={confirmDelete} onOpenChange={setConfirmDelete} /> : null}
    </div>
  );
}, sameRow);

/** Rows are rebuilt on every store tick; re-render only when something visible changed. */
function sameRow(a: { row: SessionRowModel; tabStop: boolean; onFocusRow(id: string): void }, b: { row: SessionRowModel; tabStop: boolean; onFocusRow(id: string): void }): boolean {
  const x = a.row;
  const y = b.row;
  const l1 = x.line2;
  const l2 = y.line2;
  return (
    a.tabStop === b.tabStop &&
    a.onFocusRow === b.onFocusRow &&
    x.session === y.session &&
    x.glyph === y.glyph &&
    x.unread === y.unread &&
    x.open === y.open &&
    x.pendingPermissions === y.pendingPermissions &&
    (l1 === l2 || (!!l1 && !!l2 && l1.text === l2.text && l1.code === l2.code && l1.suffix === l2.suffix && l1.tone === l2.tone))
  );
}

function glyphLabel(g: SessionRowModel['glyph']): string | null {
  return g === 'idle' ? null : g === 'needs_you' ? 'needs you' : g;
}

function RenameRow({ title, glyph, onDone }: { title: string; glyph: React.ReactNode; onDone(next: string | null): void }) {
  const [draft, setDraft] = useState(title);
  const ref = useRef<HTMLInputElement>(null);
  const done = useRef(false);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    onDone(save ? draft.trim() : null);
  };
  return (
    <div className="grid min-h-8 grid-cols-[16px_minmax(0,1fr)] items-center gap-x-2 rounded-md bg-raised px-2 py-1">
      <span className="flex h-5 items-center">{glyph}</span>
      <input
        ref={ref}
        aria-label="Session title"
        value={draft}
        maxLength={200}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => finish(true)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            finish(true);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            finish(false);
          }
        }}
        className="h-6 min-w-0 rounded-sm border border-focus bg-sunken px-1 text-sm text-fg outline-none"
      />
    </div>
  );
}
