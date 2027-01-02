import { memo, useState } from 'react';
import { sendMessage, useActivity, useModels, useNotices, useNow, useSession } from '@/lib/api';
import { waitsForProvider } from '@/lib/agents';
import { STALL_MS } from '@/lib/derive';
import { formatElapsed, modelLabel, providerTile, splitModelRef } from '@/lib/format';
import type { Notice } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { Spinner, cx } from '../common';
import { InlineNotice } from './InlineNotice';
import { useWatchable } from './OpenCards';
import type { Row } from './rows';

type StatusRowModel = Extract<Row, { kind: 'status' }>;

/** Notices shown inline under the running turn (the newest few). */
const MAX_NOTICES = 3;

/** Notices that belong to this turn (raised after it started). */
export function turnNotices(notices: readonly Notice[], since: number): Notice[] {
  const out: Notice[] = [];
  for (let i = notices.length - 1; i >= 0 && out.length < MAX_NOTICES; i--) {
    const n = notices[i]!;
    if (n.at >= since) out.unshift(n);
  }
  return out;
}

/**
 * The last turn's live status (DESIGN.md §6.6, §6.12, §6.13): inline notices (retries, slow
 * provider), the stall indicator ("No tokens for 6m · z.ai is slow; the request is still open" +
 * Retry now), "Waiting for the model" before the first token, and "streaming · 84 tok/s" in the
 * footer slot. Renders nothing (zero height, no gap) when there is nothing to say.
 * Lane "transcript".
 */
export const StatusRow = memo(function StatusRow({ sessionId, row }: { sessionId: SessionId; row: StatusRowModel }) {
  if (!row.open) return null;
  return <LiveStatus sessionId={sessionId} row={row} />;
});

function LiveStatus({ sessionId, row }: { sessionId: SessionId; row: StatusRowModel }) {
  const notices = useNotices(sessionId);
  const activity = useActivity(sessionId);
  const session = useSession(sessionId);
  const models = useModels();
  const now = useNow(1000);
  const [retrying, setRetrying] = useState(false);
  const shown = turnNotices(notices, row.since);
  const lastToken = activity?.last_token_at ?? null;
  const busy = session?.status === 'running' && waitsForProvider(activity);
  const stalled = session?.status === 'running' && !busy && activity?.kind !== 'tool' && lastToken != null && now - lastToken >= STALL_MS;
  // "streaming · 84 tok/s" only while tokens actually flow (not during tools or approvals).
  const streaming = session?.status === 'running' && (activity?.kind === 'text' || activity?.kind === 'thinking');
  const rate = streaming && activity?.tokens_per_sec && !stalled && !row.waiting ? Math.round(activity.tokens_per_sec) : null;
  const provider = session ? providerTile(splitModelRef(session.model).provider).label : 'The provider';
  const model = session ? modelLabel(models, session.model) : '';

  const watch = useWatchable(sessionId);
  const lines = shown.length > 0 || stalled || row.waiting || busy || rate != null || watch;
  if (!lines) return null;
  const waitElapsed = Math.max(0, now - row.since);
  return (
    <div className={cx('tx-row tx-status', row.gap === 'turn' ? 'tx-gap-turn' : 'tx-gap-tight')} aria-live="off">
      <div className="col tx-status-col">
        {shown.map((n) => (
          <InlineNotice key={n.id} notice={n} />
        ))}
        {stalled ? (
          <InlineNotice
            notice={{ level: 'warn', message: `No tokens for ${formatElapsed(now - lastToken!)} · ${provider} is slow; the request is still open` }}
            glyph="stall"
            action={
              <button
                type="button"
                className="tx-notice-action"
                disabled={retrying}
                title="Stop the stalled request and ask the model to continue"
                onClick={() => {
                  setRetrying(true);
                  void sendMessage(sessionId, 'Continue.', [], 'interrupt').finally(() => setRetrying(false));
                }}
              >
                Retry now
              </button>
            }
          />
        ) : null}
        {(row.waiting || busy) && !stalled ? (
          <div className="tx-notice">
            <span className="tx-notice-glyph">
              {/* Fills toward the stall notice; stays the running color (waiting is not a timeout). */}
              <Spinner size={12} decorative className="text-st-running" progress={Math.min(1, waitElapsed / STALL_MS)} />
            </span>
            <span className="tx-notice-text">
              {busy ? `Waiting: ${provider} takes no more requests for now` : `Waiting for ${model || 'the model'}`}
              {activity?.step && activity.step > 1 ? (
                <>
                  <span aria-hidden className="tx-sep">
                    ·
                  </span>
                  <span>step {activity.step}</span>
                </>
              ) : null}
              {row.waiting ? (
                <>
                  <span aria-hidden className="tx-sep">
                    ·
                  </span>
                  <span className="tnum">{formatElapsed(waitElapsed)}</span>
                </>
              ) : null}
            </span>
          </div>
        ) : null}
        {watch ? (
          <button type="button" className="tx-link-btn" onClick={watch.open}>
            {watch.label}
          </button>
        ) : null}
        {rate != null ? (
          <div className="tx-streaming tnum">
            streaming
            <span aria-hidden className="tx-sep">
              ·
            </span>
            {rate} tok/s
          </div>
        ) : null}
      </div>
    </div>
  );
}
