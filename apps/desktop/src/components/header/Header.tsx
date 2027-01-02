import { Columns2, Eye, EyeOff, Folder, GitBranch, Globe, MoreHorizontal, Network, Palette, PanelRight, SquareTerminal } from 'lucide-react';
import { useRef } from 'react';
import { clearWatch, setAgentOptions, useAgent, useAgentOptions, useAppSettings, useCostWithAgents, useFeature, useModel, useSession, useSplitSessionId, useWatch, useWorkspaceInfo } from '@/lib/api';
import { displayPath, formatCost, hasEstimatedCost, sshHost } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { IconButton, Menu, Tag, Tooltip, cx, type MenuItem } from '../common';
import { toggleSplit } from '../app/GlobalShortcuts';
import { SPLIT_MIN_WIDTH, toggleInspector, useInspectorVisible, useWindowWidth } from '../app/layout';
import { WindowControls } from '../app/WindowControls';
import { toggleCanvasPane, useCanvasPaneOpen, useHasDesigns } from '../canvas/canvasState';
import { toggleBrowserPane, useBrowserPaneOpen } from '../browser/paneState';
import { toggleTerminalPanel, useTerminalPanelOpen } from '../terminal/terminalState';
import { useHeaderCompression } from './compression';
import { ContextPill } from './ContextPill';
import { NeedsYouPill, useNeedsYouPillVisible } from './NeedsYouPill';
import { StatePill, useTurnStart } from './StatePill';
import { TitleEditor } from './TitleEditor';
import { openWatchDialog } from '../watch/watchModel';
import { WatchPill } from '../watch/WatchPill';

/** The "⋯" menu's agent defaults: worktrees for `general` agents, and the manager disposition. */
function agentItems(sid: SessionId, opts: { worktrees: boolean; manager: boolean }): Array<MenuItem | 'separator'> {
  return [
    {
      label: 'Agents in git worktrees',
      icon: <GitBranch size={14} />,
      description: 'Each agent that changes code gets its own branch and checkout',
      checked: opts.worktrees,
      toggle: true,
      onSelect: () => void setAgentOptions(sid, { worktrees: !opts.worktrees }).catch(() => {}),
    },
    {
      label: 'Manager mode',
      icon: <Network size={14} />,
      description: 'Orchestrates agents and rarely interrupts you',
      checked: opts.manager,
      toggle: true,
      onSelect: () => void setAgentOptions(sid, { manager: !opts.manager }).catch(() => {}),
    },
    'separator',
  ];
}

/** Path shown in the header and project cards: `ssh://host/srv/x` → `/srv/x`, else `~/…`. */
export function workspacePath(cwd: string): string {
  const host = sshHost(cwd);
  return host ? cwd.replace(/^ssh:\/\/[^/]+/, '') || '/' : displayPath(cwd);
}

export function SshChip({ host, className }: { host: string; className?: string }) {
  return (
    <span className={cx('inline-flex h-4.5 shrink-0 items-center gap-1 rounded-xs bg-active px-1.5 text-2xs leading-none font-semibold text-fg-2', className)}>
      SSH <b className="font-mono text-[10.5px] font-medium">{host}</b>
    </span>
  );
}

/**
 * The header IS the title bar (DESIGN.md §6.5): drag region on empty space; row 1 title + state
 * pill, row 2 path · branch · message count · SSH chip; right cluster; caption buttons. The model,
 * its effort and the permission mode are the composer's: they are not repeated here.
 * Measured compression (§3.4) via `data-hdr`. With no session (Home) it shows "New session" and the
 * needs-you pill.
 */
export function Header({ sessionId }: { sessionId: SessionId | null }) {
  const session = useSession(sessionId);
  const settings = useAppSettings();
  const ws = useWorkspaceInfo(session?.cwd);
  const split = useSplitSessionId();
  const width = useWindowWidth();
  const inspector = useInspectorVisible();
  const browserOpen = useBrowserPaneOpen();
  const canvasOpen = useCanvasPaneOpen();
  const hasDesigns = useHasDesigns(sessionId);
  const terminalOpen = useTerminalPanelOpen();
  const terminals = useFeature('terminal_open') !== false;
  const ref = useRef<HTMLElement>(null);
  const model = useModel(session?.model);
  const turnStart = useTurnStart(session?.id);
  const needsPill = useNeedsYouPillVisible(session?.id ?? null);
  const watch = useWatch(session?.id);
  // The context pill's cost includes the session's agents ("$0.42 incl. agents").
  const withAgents = useCostWithAgents(session?.id);
  // An older daemon has no watchguard: the "⋯" menu then holds only Split view, as before.
  const watchable = useFeature('set_watch') !== false;
  // Agent defaults (worktrees, the manager disposition) are for top-level sessions.
  const agentOpts = useAgentOptions(session?.id);
  const isAgent = !!useAgent(session?.id);
  const agentDefaults = useFeature('set_agent_options') !== false && !!session && !isAgent;
  const hasMenu = watchable || agentDefaults;
  // The daemon follows every appended message with a session_upserted carrying the new count.
  const messageCount = session?.message_count ?? 0;
  // Everything that changes what the header holds (not the ticking elapsed text): a change re-measures.
  const contentKey = session
    ? [
        session.title,
        model?.context_window ?? 0,
        session.status,
        turnStart ? 1 : 0,
        needsPill ? 1 : 0,
        messageCount,
        formatCost(session.usage.cost_usd, { estimated: hasEstimatedCost(session.usage.estimated_cost_usd) }),
        withAgents.count ? formatCost(withAgents.total) : '',
        ws?.branch ?? '',
        watch ? `${watch.state}:${watch.nudges_used}` : '',
        agentOpts.manager ? 'manager' : '',
      ].join('|')
    : 'home';
  const step = useHeaderCompression(ref, contentKey);
  const host = session ? sshHost(session.cwd) : null;
  const splitDisabled = width < SPLIT_MIN_WIDTH && !split;

  return (
    <header
      ref={ref}
      data-hdr={step}
      className="ui-header drag-region relative flex h-(--header-h) min-w-0 shrink-0 items-center gap-3 border-b border-border-subtle bg-canvas pl-6"
    >
      {session ? (
        <>
          {/* The title block shrinks first (factor 1000) down to its 240 px floor; then the right
              cluster gives way (clipped), so the caption buttons are never pushed out (UI-08). */}
          <div className="flex min-w-60 flex-[1_1000_auto] flex-col justify-center gap-0.75 overflow-hidden">
            <div data-hdr-row1 className="flex min-w-0 items-center gap-2">
              <TitleEditor session={session} />
              <StatePill session={session} />
              <WatchPill sessionId={session.id} />
              {agentOpts.manager && !isAgent ? (
                <Tag tone="accent" title="Manager mode: this session orchestrates its agents and rarely interrupts you">
                  Manager
                </Tag>
              ) : null}
            </div>
            <div data-hdr-row2 className="flex min-w-0 items-center gap-3 text-xs whitespace-nowrap text-fg-3">
              <span className="flex min-w-15 shrink items-center gap-1.25" title={session.cwd}>
                <Folder size={12} strokeWidth={2} className="shrink-0" aria-hidden />
                <span data-trunc="72" className="ui-ltrunc font-mono text-code-sm">
                  <bdi>{workspacePath(session.cwd)}</bdi>
                </span>
              </span>
              {ws?.branch ? (
                <span className="flex shrink-0 items-center gap-1.25">
                  <GitBranch size={12} strokeWidth={2} aria-hidden />
                  <span className="font-mono text-code-sm">{ws.branch}</span>
                </span>
              ) : null}
              <span data-hide="1" data-hid="count" data-gap="12" className="tnum shrink-0">
                {messageCount.toLocaleString('en-US')} {messageCount === 1 ? 'message' : 'messages'}
              </span>
              {host ? <SshChip host={host} /> : null}
            </div>
          </div>
          <div data-hdr-right className="-mx-1 flex min-w-0 shrink items-center gap-1.5 overflow-hidden p-1">
            <NeedsYouPill currentSessionId={session.id} />
            <ContextPill session={session} />
            <span data-hide="4" data-hid="split" data-gap="6" className="flex">
              <Tooltip content={splitDisabled ? 'Split view needs a window at least 1240 px wide' : split ? 'Close split view' : 'Split view'} shortcut="Ctrl \">
                <span className="flex">
                  <IconButton noTooltip label="Split view" aria-pressed={!!split} disabled={splitDisabled} onClick={toggleSplit}>
                    <Columns2 size={16} strokeWidth={1.75} />
                  </IconButton>
                </span>
              </Tooltip>
            </span>
            {/* The "⋯" menu: Watch (always, when the daemon has the watchguard) and Split view (the
                split button's place from step 4 on). Without the watchguard it shows only from step
                4, and not at all below 1240 px, where split view (its only item) is unavailable. */}
            <span
              data-show-at={hasMenu ? undefined : '4'}
              data-hid={hasMenu || splitDisabled ? undefined : 'more'}
              data-gap="6"
              className={!hasMenu && splitDisabled ? 'hidden' : 'flex'}
            >
              <Menu
                align="end"
                label="More"
                trigger={
                  <IconButton label="More" noTooltip>
                    <MoreHorizontal size={16} strokeWidth={1.75} />
                  </IconButton>
                }
                items={[
                  ...(watchable
                    ? [
                        // Opened once the menu has closed and handed focus back to its trigger: a
                        // dialog opened first would see that focus move as "outside" and close.
                        { label: watch ? 'Watch settings…' : 'Watch…', icon: <Eye size={14} />, onSelect: () => void setTimeout(() => openWatchDialog(session.id), 0) },
                        ...(watch ? [{ label: 'Stop watching', icon: <EyeOff size={14} />, onSelect: () => void clearWatch(session.id).catch(() => {}) }] : []),
                        'separator' as const,
                      ]
                    : []),
                  ...(agentDefaults ? agentItems(session.id, agentOpts) : []),
                  { label: split ? 'Close split view' : 'Split view', icon: <Columns2 size={14} />, shortcut: 'Ctrl+\\', disabled: splitDisabled, onSelect: toggleSplit },
                ]}
              />
            </span>
            {settings.browserPane !== 'window' ? (
              <IconButton label="Browser" shortcut="Ctrl Shift B" aria-pressed={browserOpen} onClick={() => toggleBrowserPane()}>
                <Globe size={16} strokeWidth={1.75} />
              </IconButton>
            ) : null}
            {hasDesigns || canvasOpen ? (
              <IconButton label="Canvas" shortcut="Ctrl Shift D" aria-pressed={canvasOpen && !browserOpen} onClick={() => toggleCanvasPane()}>
                <Palette size={16} strokeWidth={1.75} />
              </IconButton>
            ) : null}
            {terminals ? (
              <IconButton label="Terminal" shortcut="Ctrl `" aria-pressed={terminalOpen} onClick={() => toggleTerminalPanel(session.id)}>
                <SquareTerminal size={16} strokeWidth={1.75} />
              </IconButton>
            ) : null}
            <IconButton
              label="Inspector"
              shortcut="Ctrl I"
              aria-pressed={inspector.docked || inspector.sheet}
              onClick={() => toggleInspector(settings.inspectorOpen)}
            >
              <PanelRight size={16} strokeWidth={1.75} />
            </IconButton>
          </div>
        </>
      ) : (
        <>
          <div className="flex min-w-0 flex-1 items-center">
            <span className="truncate text-md leading-5 font-medium text-fg-2">New session</span>
          </div>
          <div data-hdr-right className="flex shrink-0 items-center gap-1.5">
            <NeedsYouPill currentSessionId={null} />
          </div>
        </>
      )}
      <WindowControls />
    </header>
  );
}

