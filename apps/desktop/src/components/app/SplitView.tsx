import type { SessionId } from '@/lib/protocol/types';
import { useActivePane } from './route';
import { Stage } from './Stage';

/**
 * Split view (Ctrl \): two panes, min 560 px each (disabled below 1240 px); each pane has a compact
 * header; the active pane gets a 2 px accent line and the inspector follows it (DESIGN.md §6.21).
 * The main pane keeps its tree position so opening/closing the split never remounts its transcript.
 */
export function SplitView({ main, split }: { main: SessionId; split: SessionId | null }) {
  const active = useActivePane();
  return (
    <div className="flex min-h-0 min-w-0 flex-1">
      <Stage key="main" sessionId={main} pane="main" split={!!split} active={!split || active === 'main'} />
      {split ? <div aria-hidden className="w-px shrink-0 bg-border-subtle" /> : null}
      {split ? <Stage key="split" sessionId={split} pane="split" split active={active === 'split'} /> : null}
    </div>
  );
}
