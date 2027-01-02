import { ArrowUpRight, Bot, Columns2, MoreHorizontal, Network, Square } from 'lucide-react';
import { memo, useState, type KeyboardEvent } from 'react';
import { useActivity, useAgentRoot, useAgents, useFeature, useNow, usePendingPermissions } from '@/lib/api';
import { AGENT_STATE_LABEL, agentActivityText, agentElapsedText, agentMetaOf, agentName, agentRemarks, agentState, agentTokensText, agentTypeLabel, isAgentLive } from '@/lib/agents';
import { formatCost, hasEstimatedCost } from '@/lib/format';
import type { Session, SessionId } from '@/lib/protocol/types';
import { Menu, cx } from '../common';
import { AgentGroupPanel } from './AgentGroupPanel';
import { AgentGlyph, openAgent, stopAgent } from './agentUi';

/** ← → Home End move between the strip's buttons (one tab stop, like the toolbar pattern). */
function onStripKey(e: KeyboardEvent<HTMLElement>): void {
  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key) || e.altKey || e.ctrlKey || e.metaKey) return;
  const items = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[data-agent-item]'));
  const cur = items.findIndex((el) => el === document.activeElement);
  if (cur < 0) return;
  const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : Math.max(0, Math.min(items.length - 1, cur + (e.key === 'ArrowRight' ? 1 : -1)));
  e.preventDefault();
  items[next]?.focus();
  items[next]?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

/**
 * Agents strip above the composer of a session that has agents (docs/SUBAGENTS_PLAN.md): one chip
 * per agent, in spawn order: status glyph · description · what it does now (`session_activity`) ·
 * tokens · cost · elapsed. A click opens the agent (Ctrl/⌘ click: in the split pane); the chip's
 * "⋯" menu has Open, Open in split, Stop. A toolbar: one tab stop, ← → between the buttons.
 */
export function AgentsStrip({ sessionId }: { sessionId: SessionId }) {
  const agents = useAgents(sessionId);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [groupOpen, setGroupOpen] = useState(false);
  const root = useAgentRoot(sessionId);
  const groups = useFeature('get_agent_group') !== false;
  if (!agents.length) return null;
  const running = agents.filter((a) => isAgentLive(a.status)).length;
  // The roving tab stop: the last focused button, else the first chip.
  const stop = focusId && (agents.some((a) => focusId.startsWith(a.id)) || focusId === GROUP_ID) ? focusId : `${agents[0]!.id}:open`;
  return (
    <>
    {groupOpen && root ? <AgentGroupPanel root={root} onClose={() => setGroupOpen(false)} /> : null}
    <div
      role="toolbar"
      aria-label={`Agents of this session: ${agents.length}${running ? `, ${running} running` : ''}`}
      onKeyDown={onStripKey}
      data-agents-strip
      // Chips wrap (nothing hides off the side); past two rows the strip scrolls.
      className="mx-4 mb-2 flex max-h-18 min-w-0 flex-wrap items-center gap-1.5 overflow-y-auto p-0.5"
    >
      <span className="flex h-7.5 shrink-0 items-center gap-1.5 pr-0.5 text-xs font-semibold text-fg-3">
        <Bot size={14} strokeWidth={1.75} aria-hidden />
        Agents
      </span>
      {agents.map((a) => (
        <AgentChip key={a.id} session={a} tabStop={stop} onFocusItem={setFocusId} />
      ))}
      {groups && root ? (
        <button
          type="button"
          data-agent-item
          tabIndex={stop === GROUP_ID ? 0 : -1}
          onFocus={() => setFocusId(GROUP_ID)}
          onClick={() => setGroupOpen((o) => !o)}
          aria-pressed={groupOpen}
          aria-label="Group: graph, activity and board"
          title="The group: who talks to whom, what it costs, and its board"
          className={cx(
            'flex h-7.5 shrink-0 items-center gap-1.5 rounded-full border border-border-subtle px-2.5 text-xs text-fg-3 hover:border-border hover:text-fg focus-visible:-outline-offset-2',
            groupOpen && 'bg-hover text-fg',
          )}
        >
          <Network size={13} strokeWidth={1.75} aria-hidden />
          Group
        </button>
      ) : null}
    </div>
    </>
  );
}

const GROUP_ID = 'group';

const AgentChip = memo(function AgentChip({ session, tabStop, onFocusItem }: { session: Session; tabStop: string; onFocusItem(id: string): void }) {
  const activity = useActivity(session.id);
  const perms = usePendingPermissions(session.id);
  const live = isAgentLive(session.status);
  const now = useNow(live ? 1_000 : 60_000);
  const [menuOpen, setMenuOpen] = useState(false);
  const state = agentState(session.status, perms.length);
  const name = agentName(session);
  const meta = agentMetaOf(session);
  const remarks = agentRemarks(meta).join(' · ');
  const doing = state === 'running' ? agentActivityText(activity) : null;
  const stats = [agentTokensText(session), formatCost(session.usage.cost_usd, { estimated: hasEstimatedCost(session.usage.estimated_cost_usd) }), agentElapsedText(session, activity, now)].filter(Boolean).join(' · ');
  const openId = `${session.id}:open`;
  const menuId = `${session.id}:menu`;
  const label = [`${name} (${agentTypeLabel(meta)} agent)`, AGENT_STATE_LABEL[state], doing, remarks, stats].filter(Boolean).join(', ');
  return (
    <div
      data-agent-chip={session.id}
      className={cx(
        'group/chip inline-flex h-7.5 max-w-full min-w-0 items-center rounded-full border bg-raised text-xs shadow-1 transition-colors duration-(--dur-fast)',
        state === 'needs_you' ? 'border-warn-border' : 'border-border-subtle hover:border-border',
      )}
    >
      <button
        type="button"
        data-agent-item
        tabIndex={tabStop === openId ? 0 : -1}
        onFocus={() => onFocusItem(openId)}
        onClick={(e) => openAgent(session.id, e)}
        aria-label={`${label}. Open agent`}
        title="Open the agent (Ctrl+click: split view)"
        className="flex h-full min-w-0 items-center gap-1.5 rounded-l-full pr-1.5 pl-2 hover:bg-hover focus-visible:-outline-offset-2"
      >
        <AgentGlyph state={state} />
        {/* The name keeps its width (up to 192 px); what it does gives way first. */}
        <span className="max-w-48 min-w-12 shrink-0 truncate font-medium text-fg-2">{name}</span>
        {doing ? <span className="max-w-56 min-w-0 truncate text-fg-3">{doing}</span> : state === 'needs_you' ? <span className="shrink-0 font-medium text-warn">Needs you</span> : meta?.missing?.length ? (
          <span className="shrink-0 font-medium text-warn" title={remarks}>
            Incomplete
          </span>
        ) : null}
        <span className="tnum shrink-0 text-fg-3">{stats}</span>
      </button>
      <Menu
        align="end"
        side="top"
        label={`Agent ${name}`}
        open={menuOpen}
        onOpenChange={setMenuOpen}
        trigger={
          <button
            type="button"
            data-agent-item
            tabIndex={tabStop === menuId ? 0 : -1}
            onFocus={() => onFocusItem(menuId)}
            aria-label={`Actions for agent ${name}`}
            className={cx('grid h-full w-6.5 shrink-0 place-items-center rounded-r-full text-fg-3 hover:bg-hover hover:text-fg focus-visible:-outline-offset-2', menuOpen && 'bg-hover text-fg')}
          >
            <MoreHorizontal size={14} strokeWidth={1.75} aria-hidden />
          </button>
        }
        items={[
          { label: 'Open agent', icon: <ArrowUpRight size={14} />, onSelect: () => openAgent(session.id) },
          { label: 'Open in split', icon: <Columns2 size={14} />, shortcut: 'Ctrl+Click', onSelect: () => openAgent(session.id, { ctrlKey: true, metaKey: false }) },
          'separator',
          { label: 'Stop agent', icon: <Square size={12} />, destructive: true, disabled: !live, onSelect: () => stopAgent(session.id, name) },
        ]}
      />
    </div>
  );
});
