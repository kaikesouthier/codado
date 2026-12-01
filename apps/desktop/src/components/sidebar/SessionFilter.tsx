import { ArrowDownWideNarrow, X } from 'lucide-react';
import type { SessionCounts, SessionListFilter } from '@/lib/api';
import { SESSION_SORTS, type SessionSort } from '@/lib/sessionOrder';
import { IconButton, Menu, Segmented } from '../common';
import type { SidebarView } from '../app/route';

type GroupBy = NonNullable<SessionListFilter['groupBy']>;

/** All N / Active N / Unread N + a menu to group (project, recency) and sort; the status bar's error filter shows as a chip. */
export function SessionFilter({
  view,
  onView,
  groupBy,
  onGroupBy,
  sort,
  onSort,
  counts,
}: {
  view: SidebarView;
  onView(v: SidebarView): void;
  groupBy: GroupBy;
  onGroupBy(g: GroupBy): void;
  sort: SessionSort;
  onSort(s: SessionSort): void;
  counts: SessionCounts;
}) {
  if (view === 'archived') {
    return (
      <div className="flex shrink-0 items-center gap-1 px-3 pt-1 pb-2">
        <div className="flex h-7 flex-1 items-center gap-2 rounded-md border border-border bg-raised pr-0.5 pl-2.5 text-xs font-semibold text-fg-2" data-archived-filter>
          <span className="flex-1">
            Archived <span className="tnum font-medium">{counts.archived}</span>
          </span>
          <IconButton label="Clear filter" size={24} onClick={() => onView('all')}>
            <X size={13} strokeWidth={2} />
          </IconButton>
        </div>
      </div>
    );
  }
  if (view === 'error') {
    return (
      <div className="flex shrink-0 items-center gap-1 px-3 pt-1 pb-2">
        <div className="flex h-7 flex-1 items-center gap-2 rounded-md border border-danger-border bg-danger-soft pr-0.5 pl-2.5 text-xs font-semibold text-danger">
          <span className="flex-1">
            Errors <span className="tnum font-medium">{counts.error}</span>
          </span>
          <IconButton label="Clear filter" size={24} className="text-danger" onClick={() => onView('all')}>
            <X size={13} strokeWidth={2} />
          </IconButton>
        </div>
      </div>
    );
  }
  return (
    <div className="flex shrink-0 items-center gap-1 px-3 pt-1 pb-2">
      <Segmented<SidebarView>
        label="Filter sessions"
        value={view}
        onChange={onView}
        fill
        className="flex-1"
        items={[
          { value: 'all', label: 'All', count: counts.all },
          { value: 'active', label: 'Active', count: counts.active },
          { value: 'unread', label: 'Unread', count: counts.unread },
        ]}
      />
      <Menu
        align="end"
        label="Group and sort sessions"
        trigger={
          <IconButton label="Group and sort sessions" size={28} noTooltip>
            <ArrowDownWideNarrow size={16} strokeWidth={1.75} />
          </IconButton>
        }
        items={[
          { heading: 'Group by' },
          { label: 'Project', checked: groupBy === 'project', onSelect: () => onGroupBy('project') },
          { label: 'Recency', checked: groupBy === 'recency', onSelect: () => onGroupBy('recency') },
          { heading: 'Sort by' },
          ...SESSION_SORTS.map((s) => ({ label: s.label, checked: sort === s.value, onSelect: () => onSort(s.value) })),
          { heading: 'Show' },
          { label: counts.archived ? `Archived sessions (${counts.archived})` : 'Archived sessions', onSelect: () => onView('archived') },
        ]}
      />
    </div>
  );
}
