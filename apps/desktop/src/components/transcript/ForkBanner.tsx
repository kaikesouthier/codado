import { GitFork } from 'lucide-react';
import { useForksOf, useSession } from '@/lib/api';
import { forkFromMeta } from '@/lib/protocol/schemas';
import type { MessageId, SessionId } from '@/lib/protocol/types';
import { Menu } from '../common';
import { openSession } from '../app/route';

/**
 * Banner on top of a fork (docs/FORKS_PLAN.md): "Forked from <title>" with the source as a link, and
 * how many files the source changed after the fork point: they stay as they are on disk, so what
 * this chat remembers of them may be out of date. Lane "transcript".
 */
export function ForkBanner({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const fork = session ? forkFromMeta(session.meta) : null;
  const source = useSession(fork?.from_session);
  if (!fork) return null;
  const title = source?.title || (source ? 'Untitled' : 'a session that is gone');
  const files = fork.changed_files;
  return (
    <div
      role="note"
      aria-label={`Forked from ${title}`}
      data-fork-banner
      className="flex h-8.5 shrink-0 items-center gap-2 border-b border-border-subtle bg-app pr-2 pl-6 text-xs whitespace-nowrap text-fg-3"
    >
      <GitFork size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
      <span className="flex min-w-0 items-center gap-1">
        <span className="shrink-0">Forked from</span>
        {source ? (
          <a
            href={`#session/${source.id}`}
            onClick={(e) => {
              e.preventDefault();
              openSession(source.id, { split: e.ctrlKey || e.metaKey });
            }}
            title="Open the original (Ctrl+click: split view)"
            className="min-w-0 truncate font-semibold text-fg-2 underline-offset-2 hover:text-fg hover:underline"
          >
            {title}
          </a>
        ) : (
          <span className="min-w-0 truncate font-semibold text-fg-2">{title}</span>
        )}
        {files.length ? (
          <>
            <span aria-hidden className="shrink-0 text-faint">
              ·
            </span>
            <span className="min-w-0 truncate" title={`The original changed these later, and they stay as they are now:\n${files.join('\n')}`}>
              {files.length === 1 ? '1 file' : `${files.length.toLocaleString('en-US')} files`} changed there later
            </span>
          </>
        ) : null}
      </span>
    </div>
  );
}

/** "1 fork" under a message or turn: the sessions forked from it, a click away. */
export function ForkChips({ mids }: { mids: readonly MessageId[] }) {
  const forks = useForksOf(mids);
  if (!forks.length) return null;
  const label = forks.length === 1 ? '1 fork' : `${forks.length.toLocaleString('en-US')} forks`;
  const chip = (
    <button type="button" className="tx-link-btn" title={forks.length === 1 ? forks[0]!.title : undefined} onClick={forks.length === 1 ? (e) => openSession(forks[0]!.id, { split: e.ctrlKey || e.metaKey }) : undefined}>
      <GitFork size={12} strokeWidth={1.75} aria-hidden />
      <span className="tnum">{label}</span>
    </button>
  );
  if (forks.length === 1) return chip;
  return <Menu trigger={chip} label="Forks of this message" items={forks.map((s) => ({ label: s.title || 'Untitled', onSelect: () => openSession(s.id) }))} />;
}
