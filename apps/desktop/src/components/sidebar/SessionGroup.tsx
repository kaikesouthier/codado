import { ChevronDown, FolderOpen, History, MoreHorizontal, Plus } from 'lucide-react';
import { useState } from 'react';
import type { SessionGroupModel, SessionRowModel } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { useUiValue } from '@/lib/uiState';
import { IconButton, Menu, cx } from '../common';
import { goHome } from '../app/route';
import { SshChip } from '../header/Header';
import { SessionTree } from './AgentNest';

const WEEK = 7 * 24 * 3_600_000;

/** uiState keys of a group's expanded state and its "N older sessions" fold (the sidebar order reads them too). */
export const groupOpenKey = (key: string) => `app:sb-group-open:${key}`;
export const groupOlderKey = (key: string) => `app:sb-older:${key}`;

/**
 * Rows older than 7 days that are idle and read fold into "N older sessions" (DESIGN.md §6.2); a row
 * whose agents are not all idle and read stays out of the fold.
 */
export function splitOlder(rows: readonly SessionRowModel[], now: number, agents?: SessionGroupModel['agents']): { recent: SessionRowModel[]; older: SessionRowModel[] } {
  const recent: SessionRowModel[] = [];
  const older: SessionRowModel[] = [];
  const quiet = (r: SessionRowModel): boolean => r.glyph === 'idle' && !r.unread && !r.open && (agents?.[r.session.id] ?? []).every(quiet);
  for (const r of rows) {
    if (now - r.session.updated_at > WEEK && quiet(r)) older.push(r);
    else recent.push(r);
  }
  return { recent, older };
}

/** What a collapsed group hides, most urgent first: "1 needs you · 3 running". Null when nothing is happening. */
export function groupSummary(rows: readonly SessionRowModel[], agents?: SessionGroupModel['agents']): string | null {
  const all = [...rows, ...Object.values(agents ?? {}).flat()];
  const count = (...kinds: readonly SessionRowModel['glyph'][]) => all.filter((r) => kinds.includes(r.glyph)).length;
  const needs = count('needs_you');
  const errors = count('error');
  const running = count('running', 'stalled');
  const parts = [needs ? `${needs} needs you` : null, errors ? `${errors} ${errors === 1 ? 'error' : 'errors'}` : null, running ? `${running} running` : null].filter(Boolean);
  return parts.length ? parts.join(' · ') : null;
}

export interface SessionGroupProps {
  group: SessionGroupModel;
  now: number;
  tabStop: string | null;
  onFocusRow(id: string): void;
  /** A filtered list (Active, Unread, Errors): agents that matched always show. */
  filtering?: boolean;
}

/** Group header (chevron, project name, path or SSH chip, count; hover "+" and "⋯") + rows (agents nested) + older fold. */
export function SessionGroup({ group, now, tabStop, onFocusRow, filtering = false }: SessionGroupProps) {
  const [open, setOpen] = useUiValue<boolean>(groupOpenKey(group.key), true);
  const [showOlder, setShowOlder] = useUiValue<boolean>(groupOlderKey(group.key), false);
  const { recent, older } = splitOlder(group.rows, now, group.agents);
  const visible = showOlder ? group.rows : recent;
  const project = group.kind === 'project';
  const [menuOpen, setMenuOpen] = useState(false);
  const summary = open ? null : groupSummary(group.rows, group.agents);
  const urgent = !!summary && /needs you|error/.test(summary);
  return (
    <div role="group" aria-label={group.label} className="group/grp">
      <div className="relative flex h-7 items-center">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
          className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-md px-2 text-xs whitespace-nowrap text-fg-3 hover:bg-hover"
        >
          <ChevronDown size={12} strokeWidth={2} className={cx('shrink-0 text-faint transition-transform duration-(--dur-base)', !open && '-rotate-90')} aria-hidden />
          {/* The name keeps its width (up to 70 %) and the path gives up its own first: a shared shrink cut
              "ledger-sync" to "l…" beside a long path. */}
          <span className="min-w-0 max-w-[70%] shrink-0 truncate font-semibold text-fg-2">{group.label}</span>
          {!open && summary ? (
            <span className={cx('tnum min-w-0 truncate text-2xs', urgent ? 'text-warn' : '')} data-group-summary>
              {summary}
            </span>
          ) : group.sshHost ? (
            <SshChip host={group.sshHost} />
          ) : group.path ? (
            // Paths truncate from the left (DESIGN.md §3.4): the meaningful tail stays.
            <span className="ui-ltrunc min-w-0 font-mono text-2xs leading-none" title={group.cwd ?? undefined}>
              <bdi>{group.path}</bdi>
            </span>
          ) : null}
          {/* While the hover actions show, the hidden count keeps their width (40 px) so the path ends before them. */}
          <span className={cx('tnum ml-auto shrink-0 pl-1 text-2xs', menuOpen ? 'invisible min-w-10' : 'group-hover/grp:invisible group-hover/grp:min-w-10 group-focus-within/grp:invisible group-focus-within/grp:min-w-10')}>
            {group.rows.length}
          </span>
        </button>
        {project && group.cwd ? (
          <div className={cx('absolute right-0.5 items-center gap-0.5', menuOpen ? 'flex' : 'hidden group-hover/grp:flex group-focus-within/grp:flex')}>
            <IconButton label={`New session in ${group.label}`} size={24} tabIndex={-1} onClick={() => goHome(group.cwd)}>
              <Plus size={14} strokeWidth={1.75} />
            </IconButton>
            <Menu
              align="end"
              label="Project actions"
              open={menuOpen}
              onOpenChange={setMenuOpen}
              trigger={
                <IconButton label="Project actions" size={24} tabIndex={-1} noTooltip>
                  <MoreHorizontal size={14} strokeWidth={1.75} />
                </IconButton>
              }
              items={[
                { label: 'New session here', icon: <Plus size={14} />, onSelect: () => goHome(group.cwd) },
                ...(group.sshHost ? [] : [{ label: 'Reveal in file manager', icon: <FolderOpen size={14} />, onSelect: () => void getBridge().revealPath(group.cwd!) }]),
                { label: open ? 'Collapse group' : 'Expand group', icon: <ChevronDown size={14} />, onSelect: () => setOpen(!open) },
              ]}
            />
          </div>
        ) : null}
      </div>
      {open ? (
        <div className="flex flex-col gap-px">
          {visible.map((r) => (
            <SessionTree key={r.session.id} row={r} agents={group.agents} tabStop={tabStop} onFocusRow={onFocusRow} filtering={filtering} />
          ))}
          {older.length ? (
            <button
              type="button"
              aria-expanded={showOlder}
              onClick={() => setShowOlder(!showOlder)}
              className="flex h-7.5 items-center gap-1.5 rounded-md pr-2 pl-8 text-xs text-fg-3 hover:bg-hover"
            >
              <History size={13} strokeWidth={1.75} aria-hidden />
              {showOlder ? 'Hide older sessions' : `${older.length} older ${older.length === 1 ? 'session' : 'sessions'}`}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
