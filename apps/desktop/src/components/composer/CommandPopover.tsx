import { Archive, Cpu, Download, FilePlus2, Gauge, GitFork, ListX, Pencil, Shield, Sparkles, Undo2 } from 'lucide-react';
import { useEffect, useRef, type ReactNode } from 'react';
import { Kbd, cx } from '../common';
import { popoverStyle, type PopoverAnchor } from './MentionPopover';
import { fuzzyScore } from './triggers';

export const SLASH_COMMANDS = ['/new', '/model', '/effort', '/mode', '/rename', '/optimize', '/fork', '/rewind', '/compact', '/clear-queue', '/export'] as const;
export type SlashCommand = (typeof SLASH_COMMANDS)[number];

export interface SlashCommandItem {
  command: SlashCommand;
  description: string;
  shortcut?: string;
  icon: ReactNode;
  /** Shown but not selectable, with the reason as the description. */
  disabled?: string | null;
}

const ICON = { size: 14, strokeWidth: 1.75, 'aria-hidden': true } as const;

export const COMMAND_INFO: Record<SlashCommand, Omit<SlashCommandItem, 'command' | 'disabled'>> = {
  '/new': { description: 'Start a new session in this project', shortcut: 'Ctrl+N', icon: <FilePlus2 {...ICON} /> },
  '/model': { description: 'Change the model', shortcut: 'Ctrl+M', icon: <Cpu {...ICON} /> },
  '/effort': { description: 'Cycle the reasoning effort', shortcut: 'Ctrl+E', icon: <Gauge {...ICON} /> },
  '/mode': { description: 'Change the permission mode', shortcut: 'Ctrl+Shift+M', icon: <Shield {...ICON} /> },
  '/rename': { description: 'Rename this session', shortcut: 'F2', icon: <Pencil {...ICON} /> },
  '/optimize': { description: 'Turn a message into a better prompt', icon: <Sparkles {...ICON} /> },
  '/fork': { description: 'A new session with this whole chat', icon: <GitFork {...ICON} /> },
  '/rewind': { description: 'Take back your last message and what followed', icon: <Undo2 {...ICON} /> },
  '/compact': { description: 'Summarize older turns to free context', icon: <Archive {...ICON} /> },
  '/clear-queue': { description: 'Remove every queued message', icon: <ListX {...ICON} /> },
  '/export': { description: 'Save the transcript as Markdown', icon: <Download {...ICON} /> },
};

/** Commands matching the typed `/query`, best first; disabled ones sink. */
export function filterCommands(items: readonly SlashCommandItem[], query: string): SlashCommandItem[] {
  return items
    .map((it) => ({ it, s: fuzzyScore(it.command.slice(1), query) }))
    .filter((x) => x.s >= 0)
    .sort((a, b) => Number(!!a.it.disabled) - Number(!!b.it.disabled) || b.s - a.s)
    .map((x) => x.it);
}

export interface CommandPopoverProps {
  id: string;
  items: readonly SlashCommandItem[];
  active: number;
  anchor: PopoverAnchor;
  onPick(item: SlashCommandItem): void;
  onActive(index: number): void;
}

/** `/` commands popover (DESIGN.md §6.14): command, one-line meaning, shortcut. */
export function CommandPopover({ id, items, active, anchor, onPick, onActive }: CommandPopoverProps) {
  const listRef = useRef<HTMLUListElement>(null);
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [active]);
  return (
    <div
      className="ui-pop absolute z-(--z-menu) animate-fade-in overflow-hidden rounded-xl border border-border bg-raised shadow-pop"
      style={popoverStyle(anchor)}
      onMouseDown={(e) => e.preventDefault()}
    >
      {items.length ? (
        <ul ref={listRef} id={id} role="listbox" aria-label="Commands" className="max-h-82 overflow-y-auto p-1">
          {items.map((it, i) => (
            <li
              key={it.command}
              id={`${id}-${i}`}
              data-index={i}
              role="option"
              aria-selected={i === active}
              aria-disabled={it.disabled ? true : undefined}
              onMouseMove={() => i !== active && onActive(i)}
              onClick={() => !it.disabled && onPick(it)}
              className={cx(
                'flex h-10 items-center gap-2.5 rounded-md border px-2',
                i === active ? 'border-accent-border bg-accent-soft' : 'border-transparent',
                it.disabled && 'opacity-60',
              )}
            >
              <span className="flex size-6 shrink-0 items-center justify-center rounded-sm bg-sunken-2 text-fg-3">{it.icon}</span>
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="font-mono text-code-sm leading-4.5 font-semibold text-fg">{it.command}</span>
                <span className="truncate text-xs leading-4 text-fg-3">{it.disabled ?? it.description}</span>
              </span>
              {it.shortcut ? <Kbd keys={it.shortcut} /> : null}
            </li>
          ))}
        </ul>
      ) : (
        <div className="px-3 py-3 text-xs text-fg-3">No matching command.</div>
      )}
    </div>
  );
}
