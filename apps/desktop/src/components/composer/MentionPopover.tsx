import { File, Folder, Link2, Plug } from 'lucide-react';
import { useEffect, useRef, type CSSProperties } from 'react';
import type { FileSearchState } from '@/lib/api';
import { visibleText } from '@/lib/mcp';
import type { FileEntry } from '@/lib/protocol/types';
import { Kbd, Spinner, Tag, cx } from '../common';
import type { ResourceRow } from './mcpContext';

export interface PopoverAnchor {
  /** px from the composer's left edge (clamped by the popover). */
  left: number;
  /** px from the composer's bottom edge to the popover's bottom (opens upward). */
  bottom: number;
}

export const POPOVER_W = 360;

export function popoverStyle(anchor: PopoverAnchor): CSSProperties {
  return { left: Math.max(0, anchor.left), bottom: anchor.bottom, width: POPOVER_W };
}

/** Says that more may come: a server that is still starting. */
export function StartingServers({ names }: { names: readonly string[] }) {
  if (!names.length) return null;
  return (
    <div role="status" className="flex h-7 items-center gap-2 border-t border-border-subtle px-3 text-2xs text-fg-3">
      <Spinner size={11} decorative />
      <span className="truncate">Starting {names.join(', ')}…</span>
    </div>
  );
}

export interface MentionPopoverProps {
  id: string;
  query: string;
  state: FileSearchState;
  active: number;
  anchor: PopoverAnchor;
  /** Matching resources of MCP servers: rows after the files (`active` counts on). */
  resources?: readonly ResourceRow[];
  starting?: readonly string[];
  onPick(file: FileEntry): void;
  onPickResource?(row: ResourceRow): void;
  onActive(index: number): void;
}

/** Visible rows of the @ popover (max 8 rows; DESIGN.md §6.14). */
export const MENTION_LIMIT = 50;

function splitPath(path: string): { dir: string; base: string } {
  const p = path.replace(/\\/g, '/').replace(/\/$/, '');
  const i = p.lastIndexOf('/');
  return i < 0 ? { dir: '', base: p } : { dir: p.slice(0, i + 1), base: p.slice(i + 1) };
}

/**
 * `@` file mention popover (`--z-menu`, anchored to the caret, 360 px, max 8 rows): fuzzy results
 * from the daemon's `list_files`, path dimmed, basename bold; ⏎/Tab inserts the mention. The
 * composer keeps focus and drives the keyboard (aria-activedescendant).
 */
export function MentionPopover({ id, query, state, active, anchor, resources = [], starting = [], onPick, onPickResource, onActive }: MentionPopoverProps) {
  const listRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [active]);
  const files = state.files;
  return (
    <div
      ref={listRef}
      className="ui-pop absolute z-(--z-menu) animate-fade-in overflow-hidden rounded-xl border border-border bg-raised shadow-pop"
      style={popoverStyle(anchor)}
      onMouseDown={(e) => e.preventDefault() /* keep the caret in the composer */}
    >
      <div className="flex h-8 items-center gap-2 border-b border-border-subtle px-3 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">
        Files
        {query ? <span className="truncate font-mono text-code-sm font-medium tracking-normal normal-case">{query}</span> : null}
        <span className="flex-1" />
        {state.status === 'loading' || state.provisional ? <Spinner size={11} decorative /> : null}
      </div>
      {files.length ? (
        <ul id={id} role="listbox" aria-label="Files" className={cx('overflow-y-auto p-1', resources.length ? 'max-h-42' : 'max-h-66')}>
          {files.map((f, i) => {
            const { dir, base } = splitPath(f.path);
            return (
              <li
                key={f.path}
                id={`${id}-${i}`}
                data-index={i}
                role="option"
                aria-selected={i === active}
                onMouseMove={() => i !== active && onActive(i)}
                onClick={() => onPick(f)}
                className={cx('flex h-8 items-center gap-2 rounded-md border px-2 text-sm', i === active ? 'border-accent-border bg-accent-soft' : 'border-transparent')}
              >
                {f.is_dir ? <Folder size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden /> : <File size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />}
                <span className="flex min-w-0 flex-1 items-baseline gap-2 font-mono text-code-sm leading-4.5">
                  <span className="shrink-0 font-semibold text-fg">{base}</span>
                  <span className="ui-ltrunc min-w-0 text-fg-3">
                    <bdi>{dir}</bdi>
                  </span>
                </span>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="px-3 py-3 text-xs text-fg-3">
          {state.status === 'error' ? `Couldn't list files: ${state.error ?? 'unknown error'}` : state.status === 'ready' ? `No files match “${query}”.` : 'Searching…'}
        </div>
      )}
      {resources.length ? (
        <>
          <div className="flex h-7 items-center border-t border-border-subtle px-3 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">MCP servers</div>
          <ul role="listbox" aria-label="Resources" className="max-h-42 overflow-y-auto p-1 pt-0">
            {resources.map((r, n) => {
              const i = files.length + n;
              const Icon = r.kind === 'resource' ? Plug : Link2;
              const address = r.kind === 'resource' ? r.item.uri : r.item.uri_template;
              return (
                <li
                  key={`${r.item.server} ${address}`}
                  id={`${id}-${i}`}
                  data-index={i}
                  role="option"
                  aria-selected={i === active}
                  title={visibleText(address)}
                  onMouseMove={() => i !== active && onActive(i)}
                  onClick={() => onPickResource?.(r)}
                  className={cx('flex h-10 items-center gap-2 rounded-md border px-2', i === active ? 'border-accent-border bg-accent-soft' : 'border-transparent')}
                >
                  <Icon size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate text-sm leading-4.5 font-semibold text-fg">
                      {visibleText(r.item.title ?? r.item.name)}
                      {r.kind === 'template' ? '…' : ''}
                    </span>
                    <span className="truncate text-xs leading-4 text-fg-3">{visibleText(r.item.description || address)}</span>
                  </span>
                  <Tag>{r.item.server}</Tag>
                </li>
              );
            })}
          </ul>
        </>
      ) : null}
      <StartingServers names={starting} />
      <div className="flex h-7 items-center gap-3 border-t border-border-subtle bg-sunken px-3 text-2xs text-fg-3">
        <span className="flex items-center gap-1">
          <Kbd keys="Up" size="sm" />
          <Kbd keys="Down" size="sm" /> move
        </span>
        <span className="flex items-center gap-1">
          <Kbd keys="Enter" size="sm" /> insert
        </span>
        <span className="flex items-center gap-1">
          <Kbd keys="Esc" size="sm" /> close
        </span>
        {state.truncated ? <span className="ml-auto">more files: keep typing</span> : null}
      </div>
    </div>
  );
}
