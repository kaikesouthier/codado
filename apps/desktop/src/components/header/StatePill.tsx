import type { ReactNode } from 'react';
import { getMessages, useActivity, useConfig, useMessageIds, useNow, usePendingPermissions } from '@/lib/api';
import { formatElapsed } from '@/lib/format';
import type { Session, SessionId } from '@/lib/protocol/types';
import { toolDurationMs, toolTimeoutMs } from '@/lib/tools';
import { StatusGlyph, cx } from '../common';

/**
 * Turn start (DESIGN.md §11): `session_activity.turn_started_at`, else the first assistant message
 * after the last user message (older daemons, subscribed sessions).
 */
export function useTurnStart(sid: SessionId | null | undefined): number | null {
  const activity = useActivity(sid);
  const ids = useMessageIds(sid);
  if (activity?.turn_started_at) return activity.turn_started_at;
  if (!sid || !ids.length) return null;
  const msgs = getMessages(sid);
  let lastUser = -1;
  for (let i = msgs.length - 1; i >= 0; i--) {
    if (msgs[i]!.role === 'user') {
      lastUser = i;
      break;
    }
  }
  const first = msgs.slice(lastUser + 1).find((m) => m.role === 'assistant');
  return first?.created_at ?? null;
}

function activeToolProgress(sid: SessionId, now: number, shellTimeoutMs?: number, shellMaxTimeoutMs?: number): number | null {
  const msgs = getMessages(sid);
  for (let i = msgs.length - 1; i >= 0; i--) {
    const m = msgs[i]!;
    if (m.discarded) continue;
    if (m.role === 'user') break;
    for (let j = m.parts.length - 1; j >= 0; j--) {
      const p = m.parts[j]!;
      if (p.type === 'tool_call' && p.state === 'running') {
        const elapsed = toolDurationMs(p, now);
        const timeout = toolTimeoutMs(p, shellTimeoutMs, shellMaxTimeoutMs);
        if (elapsed != null && timeout != null && timeout > 0) {
          return elapsed / timeout;
        }
        return null;
      }
    }
  }
  return null;
}

/**
 * State pill (DESIGN.md §6.5): "Running · 4m 12s" (accent-soft + spinner), "Needs you · 38s"
 * (warn-soft), "Error" (danger-soft), "Interrupted" (neutral), nothing when idle. The elapsed part
 * is header compression step 4 (`data-hide="4"`).
 */
export function StatePill({ session }: { session: Session }) {
  const perms = usePendingPermissions(session.id);
  const turnStart = useTurnStart(session.id);
  const config = useConfig();
  const now = useNow(1000);
  const s = session.status;
  if (perms.length || s === 'awaiting_permission') {
    const since = perms[0]?.created_at ?? now;
    return (
      <Pill tone="warn" glyph={<StatusGlyph kind="needs_you" size={14} />}>
        Needs you
        <Elapsed>{formatElapsed(now - since)}</Elapsed>
      </Pill>
    );
  }
  if (s === 'running') {
    const progress = activeToolProgress(session.id, now, config?.limits.shell_timeout_ms, config?.limits.shell_max_timeout_ms);
    return (
      <Pill tone="accent" glyph={<StatusGlyph kind="running" size={14} progress={progress} />}>
        Running
        {turnStart ? <Elapsed>{formatElapsed(now - turnStart)}</Elapsed> : null}
      </Pill>
    );
  }
  if (s === 'error') return <Pill tone="danger" glyph={<StatusGlyph kind="error" size={14} />}>Error</Pill>;
  if (s === 'interrupted') return <Pill tone="neutral" glyph={<StatusGlyph kind="interrupted" size={14} />}>Interrupted</Pill>;
  return null;
}

function Elapsed({ children }: { children: ReactNode }) {
  return (
    <span data-hide="4" data-hid="elapsed" className="font-medium">
      &nbsp;· {children}
    </span>
  );
}

function Pill({ tone, glyph, children }: { tone: 'accent' | 'warn' | 'danger' | 'neutral'; glyph: ReactNode; children: ReactNode }) {
  return (
    <span
      data-state-pill
      className={cx(
        'tnum inline-flex h-5.5 shrink-0 items-center gap-1.5 rounded-full pr-2 pl-1.25 text-xs font-semibold whitespace-nowrap',
        tone === 'accent' && 'bg-accent-soft text-accent-text',
        tone === 'warn' && 'bg-warn-soft text-warn',
        tone === 'danger' && 'bg-danger-soft text-danger',
        tone === 'neutral' && 'bg-sunken-2 text-fg-2',
      )}
    >
      {glyph}
      <span>{children}</span>
    </span>
  );
}
