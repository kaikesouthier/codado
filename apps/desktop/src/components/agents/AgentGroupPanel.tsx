import { StickyNote, X } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { loadAgentGroup, useAgentLinks, useAgentTree, useCostWithAgents, useNow, useSession } from '@/lib/api';
import { agentName, agentState, edgeTraffic, linkText, type EdgeTraffic } from '@/lib/agents';
import { formatCost, formatRelativeTime } from '@/lib/format';
import type { AgentLink, BoardEntry, Session, SessionId } from '@/lib/protocol/types';
import { IconButton, cx } from '../common';
import { openAgent } from './agentUi';

/** A link this recent is drawn as live traffic. */
const LIVE_MS = 10_000;
const NODE_W = 168;
const NODE_H = 30;
const ROW_H = 40;
const COL_W = 196;
const PAD = 10;
/** Activity lines listed under the graph. */
const ACTIVITY_SHOWN = 8;

interface Node {
  session: Session;
  depth: number;
  row: number;
}

/**
 * The agent group of a session (docs/CONNECTED_AGENTS_PLAN.md phase 2), above the agents strip: a
 * live graph of the tree (who started whom, who talks to whom, the cost of each member and of the
 * whole group, links lit up as they happen), the latest activity, and the group's board.
 */
export function AgentGroupPanel({ root, onClose }: { root: SessionId; onClose(): void }) {
  const [board, setBoard] = useState<readonly BoardEntry[] | null>(null);
  const links = useAgentLinks(root);
  const posts = links.filter((l) => l.kind === 'board').length;
  // The board is read on open and again whenever someone posts.
  useEffect(() => {
    let live = true;
    loadAgentGroup(root).then(
      (g) => live && setBoard(g?.board ?? []),
      () => live && setBoard([]),
    );
    return () => {
      live = false;
    };
  }, [root, posts]);
  const cost = useCostWithAgents(root);
  const tree = useAgentTree(root);
  return (
    <section
      aria-label="Agent group"
      data-agent-group
      className="mx-4 mb-2 flex max-h-80 min-h-0 flex-col overflow-hidden rounded-lg border border-border-subtle bg-raised text-xs shadow-1"
    >
      <header className="flex h-8 shrink-0 items-center gap-2 border-b border-border-subtle pr-1 pl-3">
        <span className="font-semibold text-fg-2">Group</span>
        <span data-group-summary className="tnum text-fg-3">
          {tree.length} agent{tree.length === 1 ? '' : 's'} · {formatCost(cost.total)} in all
        </span>
        <span className="flex-1" />
        <IconButton label="Close the group view" size={24} onClick={onClose}>
          <X size={14} strokeWidth={1.75} />
        </IconButton>
      </header>
      <div className="flex min-h-0 flex-1 flex-wrap gap-x-4 overflow-y-auto p-2">
        <div className="flex min-w-0 flex-[2_1_360px] flex-col gap-2">
          <AgentGraph root={root} tree={tree} links={links} />
          <Activity root={root} tree={tree} links={links} />
        </div>
        <Board posts={board} />
      </div>
    </section>
  );
}

function useNames(root: SessionId, tree: readonly { session: Session }[]): (id: SessionId) => string {
  const rootSession = useSession(root);
  return useMemo(() => {
    const names = new Map<SessionId, string>(tree.map((t) => [t.session.id, agentName(t.session)]));
    names.set(root, rootSession?.title || 'Lead');
    return (id: SessionId) => names.get(id) ?? id;
  }, [root, rootSession?.title, tree]);
}

function cut(s: string, n: number): string {
  return s.length > n ? `${s.slice(0, n - 1)}…` : s;
}

/** The tree as an outline graph: one row per member, columns by depth, traffic on the edges. */
export function AgentGraph({ root, tree, links }: { root: SessionId; tree: readonly { session: Session; depth: number }[]; links: readonly AgentLink[] }) {
  const rootSession = useSession(root);
  const now = useNow(1_000);
  const name = useNames(root, tree);
  if (!rootSession) return null;
  const nodes: Node[] = [{ session: rootSession, depth: 0, row: 0 }, ...tree.map((t, i) => ({ session: t.session, depth: t.depth, row: i + 1 }))];
  const at = new Map(nodes.map((n) => [n.session.id, n]));
  const traffic = edgeTraffic(links);
  const trafficOf = (a: SessionId, b: SessionId): { down?: EdgeTraffic; up?: EdgeTraffic } => ({
    down: traffic.find((t) => t.from === a && t.to === b),
    up: traffic.find((t) => t.from === b && t.to === a),
  });
  const maxDepth = Math.max(...nodes.map((n) => n.depth));
  const width = PAD * 2 + maxDepth * COL_W + NODE_W + 60;
  const height = PAD * 2 + nodes.length * ROW_H - (ROW_H - NODE_H);
  const x = (n: Node) => PAD + n.depth * COL_W;
  const y = (n: Node) => PAD + n.row * ROW_H;
  const treeEdges = nodes.filter((n) => n.depth > 0 && n.session.parent_id && at.has(n.session.parent_id));
  // Traffic between members that are not parent and child (teammates messaging each other).
  const side = traffic.filter((t) => at.has(t.from) && at.has(t.to) && at.get(t.to)!.session.parent_id !== t.from && at.get(t.from)!.session.parent_id !== t.to);
  const label = `Agent group of ${name(root)}: ${tree.length} agents; ${links.length} recent links`;
  return (
    <div className="overflow-x-auto">
      <svg role="img" aria-label={label} data-agent-graph width={width} height={height} viewBox={`0 0 ${width} ${height}`} className="block text-fg-3">
        {treeEdges.map((n) => {
          const p = at.get(n.session.parent_id!)!;
          const { down, up } = trafficOf(p.session.id, n.session.id);
          const lastAt = Math.max(down?.last ?? 0, up?.last ?? 0);
          const live = lastAt > 0 && now - lastAt < LIVE_MS;
          const x0 = x(p) + 12;
          const y0 = y(p) + NODE_H;
          const y1 = y(n) + NODE_H / 2;
          const counts = [down?.messages ? `${down.messages}↓` : '', up?.reports ? `${up.reports}↑` : '', up?.merges ? 'merged' : ''].filter(Boolean).join(' ');
          return (
            <g key={`e-${n.session.id}`} data-edge={`${p.session.id}>${n.session.id}`} data-live={live ? '' : undefined}>
              <path d={`M ${x0} ${y0} V ${y1} H ${x(n)}`} fill="none" strokeWidth={live ? 2 : 1} className={live ? 'stroke-accent' : 'stroke-border-strong'} />
              {counts ? (
                <text x={x0 + 4} y={y1 - 4} className="fill-current text-2xs">
                  {counts}
                </text>
              ) : null}
            </g>
          );
        })}
        {side.map((t) => {
          const a = at.get(t.from)!;
          const b = at.get(t.to)!;
          const live = now - t.last < LIVE_MS;
          const xr = Math.max(x(a), x(b)) + NODE_W + 8;
          const ya = y(a) + NODE_H / 2;
          const yb = y(b) + NODE_H / 2;
          const bend = xr + 18 + Math.abs(a.row - b.row) * 4;
          return (
            <g key={`s-${t.from}-${t.to}`} data-edge={`${t.from}>${t.to}`} data-live={live ? '' : undefined}>
              <path d={`M ${x(a) + NODE_W} ${ya} C ${bend} ${ya}, ${bend} ${yb}, ${x(b) + NODE_W} ${yb}`} fill="none" strokeDasharray="3 3" strokeWidth={live ? 2 : 1} className={live ? 'stroke-accent' : 'stroke-border-strong'} />
              <text x={bend - 2} y={(ya + yb) / 2} className="fill-current text-2xs">
                {t.messages}
              </text>
            </g>
          );
        })}
        {nodes.map((n) => {
          const state = agentState(n.session.status);
          const cost = formatCost(n.session.usage.cost_usd);
          return (
            <g
              key={n.session.id}
              data-node={n.session.id}
              transform={`translate(${x(n)} ${y(n)})`}
              className="cursor-pointer"
              onClick={(e) => openAgent(n.session.id, e)}
            >
              <title>{`${name(n.session.id)} · ${state} · ${cost}`}</title>
              <rect width={NODE_W} height={NODE_H} rx={8} className={cx('fill-sunken-2', state === 'running' ? 'stroke-accent' : state === 'needs_you' ? 'stroke-warn' : 'stroke-border')} />
              <circle cx={12} cy={NODE_H / 2} r={4} className={state === 'running' ? 'fill-accent' : state === 'needs_you' ? 'fill-warn' : state === 'failed' ? 'fill-danger' : state === 'done' ? 'fill-ok' : 'fill-border-strong'} />
              <text x={22} y={NODE_H / 2 + 4} className="fill-fg-2 text-xs">
                {cut(n.depth === 0 ? name(n.session.id) : agentName(n.session), 17)}
              </text>
              <text x={NODE_W - 6} y={NODE_H / 2 + 4} textAnchor="end" className="tnum fill-current text-2xs">
                {cost}
              </text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}

/** The latest links in words (the graph's text alternative). */
function Activity({ root, tree, links }: { root: SessionId; tree: readonly { session: Session }[]; links: readonly AgentLink[] }) {
  const name = useNames(root, tree);
  const now = useNow(10_000);
  const shown = links.slice(-ACTIVITY_SHOWN).reverse();
  if (!shown.length) return <p className="text-fg-3">No activity between members yet.</p>;
  return (
    <ul aria-label="Recent activity in the group" data-group-activity className="flex flex-col gap-0.5">
      {shown.map((l, i) => (
        <li key={`${l.at}-${i}`} className="flex min-w-0 gap-2">
          <span className="tnum w-14 shrink-0 text-fg-3">{formatRelativeTime(l.at, now)}</span>
          <span className="min-w-0 truncate text-fg-2" title={linkText(l, name)}>
            {linkText(l, name)}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The group's board: what members posted for everyone (`agent_board`). */
function Board({ posts }: { posts: readonly BoardEntry[] | null }) {
  const now = useNow(10_000);
  return (
    <section aria-label="Board" data-group-board className="flex min-w-0 flex-[1_1_240px] flex-col gap-1.5">
      <h3 className="flex items-center gap-1.5 font-semibold text-fg-2">
        <StickyNote size={12} strokeWidth={1.75} aria-hidden />
        Board
      </h3>
      {posts === null ? (
        <p className="text-fg-3">Loading…</p>
      ) : posts.length === 0 ? (
        <p className="text-fg-3">Nothing posted yet. Members share decisions and findings here with agent_board.</p>
      ) : (
        <ol className="flex flex-col gap-1.5">
          {[...posts].reverse().map((p) => (
            <li key={p.seq} data-post={p.seq} className="rounded-md bg-sunken-2 px-2 py-1.5">
              <div className="flex gap-2 text-fg-3">
                <span className="min-w-0 truncate font-medium text-fg-2">{p.label || p.author}</span>
                <span className="tnum shrink-0">#{p.seq}</span>
                <span className="tnum ml-auto shrink-0">{formatRelativeTime(p.at, now)}</span>
              </div>
              <p className="mt-0.5 break-words whitespace-pre-wrap text-fg">{p.text}</p>
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
