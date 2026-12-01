/**
 * The order of the session list (docs/SIDEBAR_SCROLL_PLAN.md). The rule: rows move only when you do
 * something. `updated_at` changes on every model step, so it drives only the "Last activity" sort.
 * Pure. Owner: data lane.
 */
import type { Session } from './protocol/types';

export type SessionSort = 'you' | 'created' | 'name' | 'activity';

export const SESSION_SORTS: ReadonlyArray<{ value: SessionSort; label: string }> = [
  { value: 'you', label: 'Your last message' },
  { value: 'created', label: 'Created' },
  { value: 'name', label: 'Name' },
  { value: 'activity', label: 'Last activity' },
];

export const DEFAULT_SESSION_SORT: SessionSort = 'you';

type Sortable = Pick<Session, 'id' | 'title' | 'created_at' | 'updated_at'> & { last_user_at?: number | null };

/** When the user last did something with the session: their last message, else creating it. */
export function lastUserTime(s: Pick<Sortable, 'created_at' | 'last_user_at'>): number {
  return s.last_user_at ?? s.created_at;
}

/** The time a session is filed under in the Today / Yesterday / ... groups. */
export function recencyTime(s: Sortable, sort: SessionSort): number {
  if (sort === 'activity') return s.updated_at;
  return sort === 'created' ? s.created_at : lastUserTime(s);
}

/** Newest first, except Name; session ids break ties, so an order never depends on the input's. */
export function compareSessions(sort: SessionSort): (a: Sortable, b: Sortable) => number {
  const byId = (a: Sortable, b: Sortable) => (a.id < b.id ? 1 : a.id > b.id ? -1 : 0);
  switch (sort) {
    case 'name':
      return (a, b) => (a.title || 'Untitled').localeCompare(b.title || 'Untitled', undefined, { sensitivity: 'base', numeric: true }) || byId(a, b);
    case 'created':
      return (a, b) => b.created_at - a.created_at || byId(a, b);
    case 'activity':
      return (a, b) => b.updated_at - a.updated_at || byId(a, b);
    case 'you':
      return (a, b) => lastUserTime(b) - lastUserTime(a) || byId(a, b);
  }
}

interface GroupRank {
  created: number;
  user: number;
}

/**
 * Project groups by the newest session created in them, so only starting a session moves a group.
 * `sessions` are all of the list's sessions, not just those a filter lets through: switching to Active
 * must not reshuffle the groups. The newest message breaks ties.
 */
export function orderProjectGroups<G extends { key: string }>(groups: readonly G[], sessions: readonly (Sortable & { cwd: string })[]): G[] {
  const ranks = new Map<string, GroupRank>();
  for (const s of sessions) {
    const rank = ranks.get(s.cwd);
    if (rank) {
      rank.created = Math.max(rank.created, s.created_at);
      rank.user = Math.max(rank.user, lastUserTime(s));
    } else ranks.set(s.cwd, { created: s.created_at, user: lastUserTime(s) });
  }
  const rankOf = (g: G): GroupRank => ranks.get(g.key) ?? { created: 0, user: 0 };
  return [...groups].sort((a, b) => {
    const ra = rankOf(a);
    const rb = rankOf(b);
    return rb.created - ra.created || rb.user - ra.user || a.key.localeCompare(b.key);
  });
}

// ---- holding the order while the pointer is over the list ----------------------------------

export interface HeldOrder {
  groups: readonly string[];
  rows: ReadonlyMap<string, readonly string[]>;
}

interface Row {
  session: { id: string };
}

export function snapshotOrder(groups: ReadonlyArray<{ key: string; rows: readonly Row[] }>): HeldOrder {
  return { groups: groups.map((g) => g.key), rows: new Map(groups.map((g) => [g.key, g.rows.map((r) => r.session.id)])) };
}

/**
 * `groups` in the held order: what the list showed when the hold began. The rows' content stays
 * live; only their places hold. What is new since then waits at the end, where it moves nothing.
 */
export function holdGroupOrder<G extends { key: string; rows: readonly R[] }, R extends Row>(groups: readonly G[], held: HeldOrder): G[] {
  const place = (order: readonly string[], key: string): number => {
    const i = order.indexOf(key);
    return i < 0 ? order.length : i;
  };
  const ordered = [...groups].sort((a, b) => place(held.groups, a.key) - place(held.groups, b.key));
  const out = ordered.map((g) => {
    const order = held.rows.get(g.key);
    if (!order) return g;
    const rows = [...g.rows].sort((a, b) => place(order, a.session.id) - place(order, b.session.id));
    return rows.every((r, i) => r === g.rows[i]) ? g : { ...g, rows };
  });
  return out;
}
