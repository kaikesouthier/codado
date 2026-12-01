import { useEffect, useRef, useState } from 'react';
import { renameSession } from '@/lib/api';
import type { Session } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Tooltip, cx } from '../common';
import { RENAME_KEY } from '../app/route';

/**
 * Session title (14 px semibold); click or F2 renames inline (Enter saves, Esc cancels). A long
 * title truncates with an ellipsis and shows the full text in a tooltip (DESIGN.md §6.5).
 */
export function TitleEditor({ session, className }: { session: Session; className?: string }) {
  const [renaming, setRenaming] = useUiValue<string | null>(RENAME_KEY, null);
  const editing = renaming === session.id;
  const [draft, setDraft] = useState(session.title);
  const [truncated, setTruncated] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const titleRef = useRef<HTMLButtonElement>(null);

  const done = useRef(false);

  useEffect(() => {
    if (!editing) return;
    // Only when editing starts; later title changes from the daemon must not clobber the draft.
    done.current = false;
    setDraft(session.title);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  }, [editing]); // eslint-disable-line react-hooks/exhaustive-deps

  const stop = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    const next = draft.trim();
    setRenaming(null);
    if (save && next && next !== session.title) void renameSession(session.id, next).catch((e) => console.warn('[codado] rename failed', e));
    requestAnimationFrame(() => titleRef.current?.focus());
  };

  if (editing) {
    return (
      <input
        ref={inputRef}
        aria-label="Session title"
        value={draft}
        maxLength={200}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => stop(true)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            stop(true);
          } else if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            stop(false);
          }
        }}
        className={cx(
          'no-drag -ml-1 h-6 min-w-50 flex-1 rounded-sm border border-focus bg-sunken px-1 text-md leading-5 font-semibold text-fg outline-none',
          className,
        )}
      />
    );
  }

  const title = session.title || 'Untitled';
  return (
    <Tooltip content={title} disabled={!truncated} side="bottom" align="start">
      <button
        ref={titleRef}
        type="button"
        aria-label={`Session title: ${title} (F2 to rename)`}
        onPointerEnter={(e) => setTruncated(e.currentTarget.scrollWidth > e.currentTarget.clientWidth + 1)}
        onClick={() => setRenaming(session.id)}
        data-title
        // Compression measures the title at its natural width (it truncates only past step 4).
        data-trunc=""
        className={cx(
          '-my-0.5 -ml-1 min-w-20 truncate rounded-sm border-y-2 border-transparent bg-clip-padding px-1 text-left text-md leading-5 font-semibold text-fg transition-colors duration-(--dur-fast) hover:bg-hover',
          !session.title && 'font-medium text-fg-2',
          className,
        )}
      >
        {title}
      </button>
    </Tooltip>
  );
}
