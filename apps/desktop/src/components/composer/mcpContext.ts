/** What MCP servers offer the composer: prompts under `/`, resources under `@` (docs/MCP_PLAN.md §9). */
import { useEffect, useMemo, useRef, useState } from 'react';
import { useServerEvents } from '@/lib/api';
import { fetchMcpContext, type McpWhere } from '@/lib/mcp';
import type { ListMcpContextResult, McpResourceInfo, McpTemplateInfo } from '@/lib/protocol/types';

const EMPTY: ListMcpContextResult = { prompts: [], resources: [], templates: [], starting: [] };
/** Resource rows under the files of the `@` popover. */
export const RESOURCE_LIMIT = 50;

/**
 * The offers of the servers of a session or folder, asked for while `open` (a popover is up) and
 * again when a server says that something changed. Nothing is asked before.
 */
export function useMcpContext(open: boolean, where: McpWhere): ListMcpContextResult {
  const key = where.sessionId ?? `cwd:${where.cwd ?? ''}`;
  const [got, setGot] = useState<{ key: string; context: ListMcpContextResult }>({ key: '', context: EMPTY });
  const live = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const load = () => {
    const mine = ++live.current;
    fetchMcpContext(where)
      .then((context) => mine === live.current && setGot({ key, context: context ?? EMPTY }))
      .catch((e) => console.warn('[codado] MCP prompts and resources failed', e));
  };
  useEffect(() => {
    if (!open) return;
    load();
    return () => {
      live.current++;
      clearTimeout(timer.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `key` stands for `where`
  }, [open, key]);
  useServerEvents((ev) => {
    if (!open || ev.type !== 'mcp_status') return;
    clearTimeout(timer.current);
    timer.current = setTimeout(load, 100);
  });
  return got.key === key ? got.context : EMPTY;
}

export type ResourceRow = { kind: 'resource'; item: McpResourceInfo } | { kind: 'template'; item: McpTemplateInfo };

/** Resources, then templates, that hold `query` in their name, title, server or address; names first. */
export function matchResources(context: ListMcpContextResult, query: string): ResourceRow[] {
  const q = query.toLowerCase();
  const rows: ResourceRow[] = [
    ...context.resources.map((item) => ({ kind: 'resource', item }) as const),
    ...context.templates.map((item) => ({ kind: 'template', item }) as const),
  ];
  const rank = (r: ResourceRow) => {
    if (!q) return 0;
    const i = r.item;
    if (`${i.name} ${i.title ?? ''}`.toLowerCase().includes(q)) return 0;
    return `${i.server}:${r.kind === 'resource' ? r.item.uri : r.item.uri_template}`.toLowerCase().includes(q) ? 1 : -1;
  };
  return rows
    .map((r) => ({ r, s: rank(r) }))
    .filter((x) => x.s >= 0)
    .sort((a, b) => a.s - b.s)
    .slice(0, RESOURCE_LIMIT)
    .map((x) => x.r);
}

export function useMatchingResources(context: ListMcpContextResult, query: string | null): ResourceRow[] {
  return useMemo(() => (query === null ? [] : matchResources(context, query)), [context, query]);
}
