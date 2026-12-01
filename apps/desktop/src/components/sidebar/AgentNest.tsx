import { Bot, ChevronRight } from 'lucide-react';
import { useId, type KeyboardEvent } from 'react';
import type { SessionGroupModel, SessionRowModel } from '@/lib/api';
import { useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { SessionRow } from './SessionRow';

/** uiState key of a parent's agent nest: true / false once the user toggled it, else null (automatic). */
export const agentsOpenKey = (parentId: string) => `app:sb-agents-open:${parentId}`;

const ACTIVE: ReadonlySet<SessionRowModel['glyph']> = new Set(['running', 'needs_you', 'stalled']);

/**
 * Whether a parent's agents show: the user's choice when they toggled it; otherwise open while
 * one of them works, waits for the user or is open in a pane, and collapsed once all finished.
 * A filtered list (Active, Unread, Errors) always shows the agents that matched.
 */
export function agentNestOpen(explicit: boolean | null | undefined, kids: readonly SessionRowModel[], filtering: boolean): boolean {
  if (filtering) return true;
  if (typeof explicit === 'boolean') return explicit;
  return kids.some((k) => ACTIVE.has(k.glyph) || k.open);
}

/** "2 agents · 1 running · 1 needs you" for the nest toggle. */
export function agentNestSummary(kids: readonly SessionRowModel[]): { text: string; warn: boolean } {
  const running = kids.filter((k) => k.glyph === 'running' || k.glyph === 'stalled').length;
  const needs = kids.filter((k) => k.glyph === 'needs_you').length;
  const failed = kids.filter((k) => k.glyph === 'error').length;
  const parts = [`${kids.length} ${kids.length === 1 ? 'agent' : 'agents'}`];
  if (needs) parts.push(`${needs} ${needs === 1 ? 'needs' : 'need'} you`);
  if (running) parts.push(`${running} running`);
  if (failed) parts.push(`${failed} failed`);
  if (!needs && !running && !failed) parts.push('done');
  return { text: parts.join(' · '), warn: needs > 0 };
}

/**
 * Ids of the rows a tree draws in order: the row, then (when its nest is open) its agents and
 * theirs. `explicit(parentId)` reads the user's toggle (the sidebar's tab stop and Ctrl 1…9).
 */
export function treeOrder(row: SessionRowModel, agents: SessionGroupModel['agents'], explicit: (parentId: string) => boolean | null, filtering: boolean, seen = new Set<string>()): string[] {
  const id = row.session.id;
  if (seen.has(id)) return [];
  seen.add(id);
  const kids = agents[id];
  if (!kids?.length || !agentNestOpen(explicit(id), kids, filtering)) return [id];
  return [id, ...kids.flatMap((k) => treeOrder(k, agents, explicit, filtering, seen))];
}

export interface SessionTreeProps {
  row: SessionRowModel;
  agents: SessionGroupModel['agents'];
  tabStop: string | null;
  onFocusRow(id: string): void;
  filtering: boolean;
}

/**
 * A sidebar row with its agents nested under it (docs/SUBAGENTS_PLAN.md "Sidebar"): the row, a
 * toggle "▸ 2 agents · 1 running", then the agents' own rows (usual glyph and line 2) indented on
 * a guide line. ← on the parent row collapses, → expands; ← on an agent row goes to its parent.
 */
export function SessionTree({ row, agents, tabStop, onFocusRow, filtering }: SessionTreeProps) {
  const id = row.session.id;
  const kids = agents[id];
  const [explicit, setExplicit] = useUiValue<boolean | null>(agentsOpenKey(id), null);
  const nestId = useId();
  if (!kids?.length) return <SessionRow row={row} tabStop={tabStop === id} onFocusRow={onFocusRow} />;
  const open = agentNestOpen(explicit, kids, filtering);
  const summary = agentNestSummary(kids);
  const title = row.session.title || 'Untitled';

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if ((e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const t = e.target as HTMLElement;
    const rowId = t.getAttribute('data-row');
    if (!rowId) return;
    if (rowId === id) {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === 'ArrowRight' && !open) setExplicit(true);
      else if (e.key === 'ArrowLeft' && open && !filtering) setExplicit(false);
      return;
    }
    if (e.key === 'ArrowLeft' && kids.some((k) => k.session.id === rowId)) {
      e.preventDefault();
      e.stopPropagation();
      // Session ids are `ses_<ulid>`: safe inside a quoted attribute selector.
      e.currentTarget.querySelector<HTMLElement>(`a[data-row="${id}"]`)?.focus();
    }
  };

  return (
    <div onKeyDown={onKeyDown} className="flex flex-col gap-px">
      <SessionRow row={row} tabStop={tabStop === id} onFocusRow={onFocusRow} />
      <button
        type="button"
        aria-expanded={open}
        aria-controls={open ? nestId : undefined}
        aria-label={`Agents of ${title}: ${summary.text}`}
        disabled={filtering}
        onClick={() => setExplicit(!open)}
        className={cx(
          'flex h-6 items-center gap-1.5 rounded-md pr-2 pl-8 text-xs text-fg-3 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg-2 disabled:hover:bg-transparent',
          summary.warn && 'text-warn hover:text-warn',
        )}
      >
        <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('shrink-0 text-faint transition-transform duration-(--dur-base)', open && 'rotate-90')} />
        <Bot size={12} strokeWidth={1.75} aria-hidden className="shrink-0" />
        <span className="tnum truncate">{summary.text}</span>
      </button>
      {open ? (
        <div id={nestId} role="group" aria-label={`Agents of ${title}`} className="ml-4 flex flex-col gap-px border-l border-border-subtle pl-1">
          {kids.map((k) => (
            <SessionTree key={k.session.id} row={k} agents={agents} tabStop={tabStop} onFocusRow={onFocusRow} filtering={filtering} />
          ))}
        </div>
      ) : null}
    </div>
  );
}
