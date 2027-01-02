import { memo } from 'react';
import type { SessionId } from '@/lib/protocol/types';
import { cx } from '../common';
import { ImageRow, ProseRow, ThinkingRow } from './AssistantMessage';
import { RowBoundary } from './Contained';
import { useTranscript } from './context';
import { DiscardedAttempt } from './DiscardedAttempt';
import { EndFooter } from './EndFooter';
import { OpenCards } from './OpenCards';
import { RemovedMessages } from './RemovedMessages';
import type { Row } from './rows';
import { StatusRow } from './StatusRow';
import { ToolCall } from './tools/ToolCall';
import { ToolGroup } from './tools/ToolGroup';
import { TurnSummary } from './tools/TurnSummary';
import { TurnFooter } from './TurnFooter';
import { UserMessage } from './UserMessage';

export interface TranscriptRowProps {
  row: Row;
  sessionId: SessionId;
}

const GAP: Record<Row['gap'], string> = { turn: 'tx-gap-turn', block: 'tx-gap-block', tight: 'tx-gap-tight', none: '' };

/**
 * One virtual row of the transcript (DESIGN.md §6.6): the gap above it (32 between turns, 16
 * between blocks, 12 between paragraphs; compact 24/12), the centered column, and the part group
 * it renders. Memoized on the row object, which ./rows keeps identical while only text streams,
 * so a token re-renders only the leaf subscribed to that part. Lane "transcript".
 */
export const TranscriptRow = memo(function TranscriptRow({ row, sessionId }: TranscriptRowProps) {
  // The status row pads itself (it is often empty: zero height, no gap).
  if (row.kind === 'status')
    return (
      <RowBoundary rowKey={row}>
        <StatusRow sessionId={sessionId} row={row} />
      </RowBoundary>
    );
  return (
    <div className={cx('tx-row', GAP[row.gap])}>
      <div className="col">
        <RowBoundary rowKey={row}>
          <RowBody row={row} sessionId={sessionId} />
        </RowBoundary>
      </div>
    </div>
  );
});

function RowBody({ row, sessionId }: TranscriptRowProps) {
  const { cwd } = useTranscript();
  switch (row.kind) {
    case 'user':
      return <UserMessage sessionId={sessionId} messageId={row.mid} last={row.last} />;
    case 'thinking':
      return <ThinkingRow sessionId={sessionId} messageId={row.mid} index={row.index} live={row.live} />;
    case 'prose':
      return <ProseRow sessionId={sessionId} messageId={row.mid} index={row.index} live={row.live} />;
    case 'image':
      return <ImageRow sessionId={sessionId} messageId={row.mid} index={row.index} />;
    case 'tool':
      return <ToolCall sessionId={sessionId} messageId={row.mid} index={row.index} latest={row.latest} turnOpen={row.turnOpen} />;
    case 'group':
      return <ToolGroup sessionId={sessionId} calls={row.calls} turnOpen={row.turnOpen} cwd={cwd} />;
    case 'summary':
      return <TurnSummary sessionId={sessionId} turn={row.turn} stats={row.stats} expanded={row.expanded} hidden={row.hidden} />;
    case 'end':
      return <EndFooter sessionId={sessionId} messageId={row.mid} reason={row.reason} abortedTools={row.abortedTools} last={row.last} userMid={row.turn.startsWith('t0:') ? null : row.turn} />;
    case 'footer':
      return (
        <>
          <OpenCards sessionId={sessionId} mids={row.mids} />
          <TurnFooter sessionId={sessionId} mids={row.mids} userMid={row.userMid} last={row.last} />
        </>
      );
    case 'discarded':
      return <DiscardedAttempt sessionId={sessionId} messageId={row.mid} />;
    case 'removed':
      return <RemovedMessages sessionId={sessionId} mids={row.mids} at={row.at} />;
    default:
      return null;
  }
}
