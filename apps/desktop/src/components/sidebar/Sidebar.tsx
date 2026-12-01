import { Plus, Search } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent } from 'react';
import { useActiveSessionId, useNow, useSessionCounts, useSessionList, type SessionGroupModel, type SessionListFilter } from '@/lib/api';
import type { SessionSort } from '@/lib/sessionOrder';
import { getUiValue, subscribeUiValue, useUiValue } from '@/lib/uiState';
import { Kbd, cx } from '../common';
import { newSessionInCurrentProject } from '../app/GlobalShortcuts';
import { openPalette, setSidebarOrder, SIDEBAR_GROUP_KEY, SIDEBAR_VIEW_KEY, useMainView, type SidebarView } from '../app/route';
import { agentsOpenKey, treeOrder } from './AgentNest';
import { useHeldOrder, useSidebarSort } from './listOrder';
import { SessionFilter } from './SessionFilter';
import { groupOlderKey, groupOpenKey, SessionGroup, splitOlder } from './SessionGroup';
import { SidebarFooter } from './SidebarFooter';
import { SidebarHeader } from './SidebarHeader';

type GroupBy = NonNullable<SessionListFilter['groupBy']>;

/** Several uiState values at once (one subscription per key; a stable snapshot string). */
function useUiFlags(keys: readonly string[], fallback: boolean): boolean[] {
  const sig = keys.join('\n');
  const subscribe = useCallback(
    (cb: () => void) => {
      const offs = sig ? sig.split('\n').map((k) => subscribeUiValue(k, cb)) : [];
      return () => offs.forEach((off) => off());
    },
    [sig],
  );
  const snap = useSyncExternalStore(subscribe, () => keys.map((k) => (getUiValue<boolean>(k, fallback) ? '1' : '0')).join(''));
  return useMemo(() => [...snap].map((c) => c === '1'), [snap]);
}

/** Sidebar groups for the current filter (the status bar's error filter included; agents nested). */
export function useSidebarGroups(view: SidebarView, groupBy: GroupBy, sort: SessionSort): SessionGroupModel[] {
  return useSessionList({ view, groupBy, sort });
}

/** A signature of several uiState values (re-renders when one changes). */
function useUiSignature(keys: readonly string[]): string {
  const sig = keys.join('\n');
  const subscribe = useCallback(
    (cb: () => void) => {
      const offs = sig ? sig.split('\n').map((k) => subscribeUiValue(k, cb)) : [];
      return () => offs.forEach((off) => off());
    },
    [sig],
  );
  return useSyncExternalStore(subscribe, () => (sig ? sig.split('\n').map((k) => String(getUiValue<boolean | null>(k, null))).join(',') : ''));
}

/**
 * Sidebar (264 px, DESIGN.md §6.2): brand row · New session (Ctrl N; Ctrl Shift N picks a folder) ·
 * Search (palette, Ctrl K) · filter segment · groups · footer. Rows use a roving tabindex
 * (↑ ↓ Home End, Enter opens); agents nest under their parent (← → collapse / expand).
 */
export function Sidebar({ overlay = false }: { overlay?: boolean } = {}) {
  const [view, setView] = useUiValue<SidebarView>(SIDEBAR_VIEW_KEY, 'all');
  const [groupBy, setGroupBy] = useUiValue<GroupBy>(SIDEBAR_GROUP_KEY, 'project');
  const [sort, setSort] = useSidebarSort();
  const { groups, handlers: holdHandlers } = useHeldOrder(useSidebarGroups(view, groupBy, sort));
  const listRef = useRef<HTMLElement>(null);
  const counts = useSessionCounts();
  const mainView = useMainView();
  const activeId = useActiveSessionId();
  // Home is on screen (the "New session" page): explicitly, or because no session is open.
  const onHome = mainView === 'home' || (mainView === 'session' && !activeId);
  const now = useNow(60_000);

  // The rows SessionGroup actually draws (collapsed groups and closed "older" folds excluded), for
  // the roving tab stop and Ctrl 1…9: a row hidden in a collapsed group never takes either.
  const openFlags = useUiFlags(groups.map((g) => groupOpenKey(g.key)), true);
  const olderFlags = useUiFlags(groups.map((g) => groupOlderKey(g.key)), false);
  // Agents nested under their parent count as drawn rows while their nest is open.
  const filtering = view !== 'all';
  const nestKeys = useMemo(() => groups.flatMap((g) => Object.keys(g.agents)).map(agentsOpenKey), [groups]);
  const nestSig = useUiSignature(nestKeys);
  const order = useMemo(() => {
    const explicit = (pid: string) => getUiValue<boolean | null>(agentsOpenKey(pid), null);
    return groups.flatMap((g, i) =>
      (!openFlags[i] ? [] : olderFlags[i] ? g.rows : splitOlder(g.rows, now, g.agents).recent).flatMap((r) => treeOrder(r, g.agents, explicit, filtering)),
    );
    // `nestSig` changes when the user toggles a nest (`explicit` reads it).
  }, [groups, now, openFlags, olderFlags, filtering, nestSig]);
  const openId = useMemo(() => groups.flatMap((g) => [...g.rows, ...Object.values(g.agents).flat()]).find((r) => r.open)?.session.id ?? null, [groups]);
  const [focusId, setFocusId] = useState<string | null>(null);
  const tabStop = focusId && order.includes(focusId) ? focusId : openId && order.includes(openId) ? openId : (order[0] ?? null);

  useEffect(() => setSidebarOrder(order), [order]);

  // Opened some other way than clicking its row (a shortcut, a notification): keep the row in view.
  useEffect(() => {
    if (!openId) return;
    const frame = requestAnimationFrame(() => {
      const rows = listRef.current?.querySelectorAll<HTMLElement>('a[data-row]') ?? [];
      Array.from(rows).find((r) => r.dataset.row === openId)?.scrollIntoView?.({ block: 'nearest' });
    });
    return () => cancelAnimationFrame(frame);
  }, [openId]);

  const onFocusRow = useCallback((id: string) => setFocusId(id), []);

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    // Modified keys are not list navigation: Ctrl End is the transcript's.
    if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const rows = Array.from(e.currentTarget.querySelectorAll<HTMLAnchorElement>('a[data-row]'));
    if (!rows.length) return;
    const cur = rows.findIndex((r) => r === document.activeElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? rows.length - 1 : Math.max(0, Math.min(rows.length - 1, cur + (e.key === 'ArrowDown' ? 1 : -1)));
    e.preventDefault();
    rows[next]?.focus();
  };

  return (
    <aside
      aria-label="Sessions"
      data-focus-zone={overlay ? undefined : 'sidebar'}
      className={cx('flex w-(--sidebar-w) min-h-0 min-w-0 flex-col border-r border-border-subtle bg-app', overlay && 'h-full')}
    >
      <SidebarHeader overlay={overlay} />
      <div className="grid shrink-0 gap-1 px-3 pb-2">
        <button
          type="button"
          onClick={() => newSessionInCurrentProject()}
          title="New session (Ctrl Shift N picks a folder)"
          className={cx(
            'flex h-9 items-center gap-2 rounded-md bg-raised pr-2 pl-3 text-sm font-semibold text-fg transition-colors duration-(--dur-fast) hover:bg-raised-hover',
            onHome ? 'shadow-[var(--shadow-1),0_0_0_1.5px_var(--accent-border)]' : 'shadow-[var(--shadow-1),var(--hl-top)]',
          )}
          aria-current={onHome ? 'page' : undefined}
        >
          <Plus size={16} strokeWidth={1.75} className="text-accent-text" aria-hidden />
          <span className="flex-1 text-left">New session</span>
          <Kbd keys="Ctrl+N" />
        </button>
        <button
          type="button"
          onClick={() => openPalette('all')}
          className="flex h-8 items-center gap-2 rounded-md pr-2 pl-3 text-sm text-fg-3 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg-2"
        >
          <Search size={16} strokeWidth={1.75} aria-hidden />
          <span className="flex-1 text-left">Search</span>
          <Kbd keys="Ctrl+K" />
        </button>
      </div>
      <SessionFilter view={view} onView={setView} groupBy={groupBy} onGroupBy={setGroupBy} sort={sort} onSort={setSort} counts={counts} />
      {/* No scroll anchoring: a row moving above the view must not drag the list along with it. */}
      <nav ref={listRef} aria-label="Session list" onKeyDown={onKeyDown} {...holdHandlers} className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-2 pt-1 pb-4 [overflow-anchor:none]">
        {groups.length ? (
          groups.map((g) => <SessionGroup key={g.key} group={g} now={now} tabStop={tabStop} onFocusRow={onFocusRow} filtering={filtering} />)
        ) : (
          <EmptyList view={view} />
        )}
      </nav>
      <SidebarFooter />
    </aside>
  );
}

function EmptyList({ view }: { view: SidebarView }) {
  const text =
    view === 'active' ? 'Nothing is running right now.' : view === 'unread' ? "You're all caught up." : view === 'error' ? 'No sessions in error.' : 'No sessions yet. Start one with New session.';
  return <p className="m-0 px-3 py-6 text-center text-xs text-fg-3">{text}</p>;
}
