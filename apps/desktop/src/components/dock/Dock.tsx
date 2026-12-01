import type { SessionId } from '@/lib/protocol/types';
import type { PaneId } from '../app/route';
import { AgentsStrip } from '../agents/AgentsStrip';
import { Composer } from '../composer/Composer';
import { ApprovalTray } from './ApprovalTray';
import { HintRow } from './HintRow';
import { QueuedTab } from './QueuedTab';

/**
 * Composer dock (DESIGN.md §6.14), width = the column (`.col`, centered from --stage-w exactly
 * like the transcript): approval tray (other sessions) · agents strip (this session's agents) ·
 * queued tab · composer · hint row. A 36 px
 * fade sits above it.
 */
export function Dock({ sessionId, pane = 'main' }: { sessionId: SessionId; pane?: PaneId }) {
  return (
    <div className="relative z-(--z-dock) shrink-0 bg-canvas pb-2">
      <div aria-hidden className="pointer-events-none absolute inset-x-0 -top-9 h-9 bg-linear-to-b from-transparent to-canvas" />
      <div data-dock className="col flex flex-col">
        <ApprovalTray currentSessionId={sessionId} pane={pane} />
        <AgentsStrip sessionId={sessionId} />
        <QueuedTab sessionId={sessionId} />
        <Composer sessionId={sessionId} pane={pane} />
        <HintRow sessionId={sessionId} />
      </div>
    </div>
  );
}
