import { ForkBanner } from '../transcript/ForkBanner';
import { useRef } from 'react';
import type { SessionId } from '@/lib/protocol/types';
import { AgentBanner } from '../agents/AgentBanner';
import { ConfigBanner } from '../settings/ConfigNotices';
import { AgentTypesBanner } from '../settings/AgentTypesBanner';
import { McpBanner } from '../settings/McpBanner';
import { WorktreeBar } from '../agents/WorktreeBar';
import { cx } from '../common';
import { Dock } from '../dock/Dock';
import { Transcript } from '../transcript';
import { useStageWidthVar } from './layout';
import { PaneHeader } from './PaneHeader';
import { setActivePane, type PaneId } from './route';

export interface StageProps {
  sessionId: SessionId;
  /** Which pane this stage is (split view); `main` without a split shows no pane header. */
  pane?: PaneId;
  split?: boolean;
  active?: boolean;
}

/**
 * The stage = area between sidebar and inspector: transcript + composer dock share one column.
 * A ResizeObserver writes `--stage-w` so `.col` centers identically in every engine
 * (DESIGN.md §3.3). In split view each pane gets a compact header (§6.21). An agent's session gets
 * the agent banner ("Agent of <parent> · explore") on top; a session whose project has MCP servers
 * waiting for approval, the MCP banner; config.toml changed outside Settings in a less safe way (or
 * broken), the config banner.
 */
export function Stage({ sessionId, pane = 'main', split = false, active = true }: StageProps) {
  const ref = useRef<HTMLElement>(null);
  useStageWidthVar(ref);
  return (
    <section
      ref={ref}
      aria-label={split ? (pane === 'main' ? 'Left pane' : 'Right pane') : 'Session'}
      data-pane={pane}
      data-active-pane={split && active ? '' : undefined}
      onPointerDownCapture={split ? () => setActivePane(pane) : undefined}
      onFocusCapture={split ? () => setActivePane(pane) : undefined}
      className={cx('relative flex min-h-0 min-w-0 flex-1 basis-0 flex-col bg-canvas')}
    >
      {split ? <PaneHeader sessionId={sessionId} pane={pane} active={active} /> : null}
      <AgentBanner sessionId={sessionId} />
      <WorktreeBar sessionId={sessionId} />
      <ForkBanner sessionId={sessionId} />
      <McpBanner sessionId={sessionId} />
      <AgentTypesBanner sessionId={sessionId} />
      <ConfigBanner />
      <div data-focus-zone={`${pane}-transcript`} className="relative flex min-h-0 flex-1 flex-col">
        <Transcript sessionId={sessionId} />
      </div>
      <Dock sessionId={sessionId} pane={pane} />
    </section>
  );
}
