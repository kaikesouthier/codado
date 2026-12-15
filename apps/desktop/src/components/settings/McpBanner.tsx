import { Blocks, X } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { useConnection, useServerEvents, useSession } from '@/lib/api';
import { fetchMcpServers, mcpKey, withServer } from '@/lib/mcp';
import type { McpServerStatus, SessionId } from '@/lib/protocol/types';
import { openSettings } from '../app/route';

/** "Not now" for a project's waiting servers, by directory and which servers: a new one asks again. */
const dismissed = new Set<string>();

/**
 * Banner on top of a session whose project has MCP servers (`.mcp.json`) waiting for approval
 * (docs/MCP_PLAN.md §2): they never start on their own, so the user would otherwise not know the
 * project offers them. "Review" opens Settings › MCP, where the exact entry is shown before
 * approving it.
 */
export function McpBanner({ sessionId }: { sessionId: SessionId }) {
  const connected = useConnection().status === 'connected';
  const cwd = useSession(sessionId)?.cwd ?? null;
  const [servers, setServers] = useState<readonly McpServerStatus[]>([]);
  const [, setTick] = useState(0);
  const refresh = useCallback(async () => {
    if (!cwd) return setServers([]);
    const r = await fetchMcpServers(cwd).catch(() => undefined);
    setServers(r ? r.servers.filter((s) => s.scope === 'project') : []);
  }, [cwd]);
  useEffect(() => {
    if (connected) void refresh();
  }, [connected, refresh]);
  useServerEvents((ev) => {
    if (ev.type !== 'mcp_status' || ev.server.scope !== 'project') return;
    const s = ev.server;
    setServers((list) => (list.some((x) => mcpKey(x) === mcpKey(s)) ? withServer(list, s) : list));
  });
  const pending = servers.filter((s) => s.state === 'pending');
  if (!cwd || !pending.length) return null;
  const key = `${cwd}\n${pending.map((s) => s.name).join('\n')}`;
  if (dismissed.has(key)) return null;
  const names = pending.map((s) => s.name);
  const what = names.length === 1 ? `an MCP server, ${names[0]}, that` : `${names.length} MCP servers (${names.join(', ')}) that`;
  return (
    <div
      role="note"
      aria-label="MCP servers waiting for approval"
      data-mcp-banner
      className="flex h-8.5 shrink-0 items-center gap-2 border-b border-border-subtle bg-app pr-2 pl-6 text-xs whitespace-nowrap text-fg-3"
    >
      <Blocks size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
      <span className="min-w-0 truncate" title={names.join('\n')}>
        This project has {what} will not run until you approve {names.length === 1 ? 'it' : 'them'}.
      </span>
      <button type="button" className="shrink-0 font-semibold text-fg-2 underline-offset-2 hover:text-fg hover:underline" onClick={() => openSettings('mcp')}>
        Review
      </button>
      <span className="flex-1" />
      <button
        type="button"
        aria-label="Not now"
        title="Not now"
        className="grid size-6 shrink-0 place-items-center rounded text-fg-3 hover:bg-hover hover:text-fg"
        onClick={() => {
          dismissed.add(key);
          setTick((t) => t + 1);
        }}
      >
        <X size={14} strokeWidth={1.75} aria-hidden />
      </button>
    </div>
  );
}
