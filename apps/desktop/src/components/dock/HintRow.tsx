import { COMPACT_TIMEOUT_MS, useAllowRules, useCompacting, useNow, usePendingPermissions, useSession } from '@/lib/api';
import { formatElapsed } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Kbd, Spinner, cx } from '../common';
import { STOP_ARMED_KEY } from '../app/GlobalShortcuts';
import { TRAY_COLLAPSED_KEY } from '../app/route';
import { draftKey, pendingQuestion } from '../composer/send';
import { MODE_LABEL, modeIcon } from '../header/ModePill';

type Hint = [keys: string, label: string];

const RUNNING: Hint[] = [
  ['Enter', 'queue'],
  ['Ctrl+Enter', 'steer now'],
  ['Shift+Enter', 'new line'],
  ['Esc', 'stop'],
];
const IDLE: Hint[] = [
  ['Enter', 'send'],
  ['Shift+Enter', 'new line'],
  ['@', 'mention a file'],
  ['/', 'commands'],
];
// From the composer only Enter (empty composer, in-session card) is a bare key; letters are text
// there, so A / D need Alt (bare letters work only with focus inside the card).
const PERMISSION: Hint[] = [
  ['Enter', 'allow'],
  ['Alt+A', 'always'],
  ['Alt+D', 'deny'],
  ['Ctrl+J', 'next that needs you'],
];
const PERMISSION_ALT: Hint[] = [
  ['Alt+Enter', 'allow'],
  ['Alt+A', 'always'],
  ['Alt+D', 'deny'],
  ['Ctrl+J', 'next that needs you'],
];

// A question (ask_user) is answered, never approved by a key: Enter in the empty composer moves
// to the card's answer field; with text, Enter sends the text as the answer.
const QUESTION: Hint[] = [
  ['Enter', 'answer'],
  ['Alt+D', 'dismiss'],
  ['Ctrl+J', 'next that needs you'],
];
const QUESTION_DRAFT: Hint[] = [
  ['Enter', 'send as the answer'],
  ['Ctrl+Enter', 'steer instead'],
  ['Shift+Enter', 'new line'],
];

/**
 * `ownCard`: the live request is this session's own (inline) card, not another session's tray card.
 * `question`: that own card is an `ask_user` question.
 */
export function hintsFor(state: { running: boolean; permissionLive: boolean; composerEmpty: boolean; ownCard?: boolean; question?: boolean }): Hint[] {
  if (state.question && state.ownCard !== false) return state.composerEmpty ? QUESTION : QUESTION_DRAFT;
  if (state.permissionLive) return state.composerEmpty && state.ownCard !== false ? PERMISSION : PERMISSION_ALT;
  return state.running ? RUNNING : IDLE;
}

/**
 * Hint row under the composer (DESIGN.md §6.14, 11 px text-3): what Enter does now ("⏎ queue ·
 * Ctrl ⏎ steer now · Shift ⏎ new line · Esc stop" while running; "⏎ send …" when idle; "⏎ allow ·
 * Alt A always · Alt D deny · Ctrl J next that needs you" when the session's own permission card is
 * live and the composer is empty, all-Alt keys for a tray request or a draft; "⏎ answer" for the
 * session's own question). Right side: permission mode + allow-rule count. "Press Esc again to
 * stop" replaces it for 2 s after the first Esc of a long run; "Compacting the context · 12s"
 * replaces it while the session compacts (per session, whichever surface started it).
 */
export function HintRow({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const [draft] = useUiValue<string>(draftKey(sessionId), '');
  const own = usePendingPermissions(sessionId);
  const all = usePendingPermissions('all');
  const [trayCollapsed] = useUiValue(TRAY_COLLAPSED_KEY, false);
  const [armed] = useUiValue<{ sid: SessionId; at: number } | null>(STOP_ARMED_KEY, null);
  const rules = useAllowRules(sessionId);
  const compacting = useCompacting(sessionId);
  const running = session?.status === 'running' || session?.status === 'awaiting_permission';
  const permissionLive = own.length > 0 || (!trayCollapsed && all.length > own.length);
  // Keys go to the oldest own card (permissionKeys `primaryTarget`); the composer answers that same
  // request when it is a question (one selector for both: send.ts `pendingQuestion`).
  const hints = hintsFor({ running, permissionLive, composerEmpty: !draft.trim(), ownCard: own.length > 0, question: pendingQuestion(own) !== null });
  const stopArmed = armed?.sid === sessionId;

  return (
    <div className="flex h-7 min-w-0 items-center gap-4 overflow-hidden px-4 pt-2 text-2xs whitespace-nowrap text-fg-3">
      {stopArmed ? (
        <span role="status" className="flex items-center gap-1.25 font-semibold text-warn">
          <Kbd keys="Esc" size="sm" /> Press Esc again to stop
        </span>
      ) : compacting ? (
        <CompactingHint startedAt={compacting.startedAt} />
      ) : (
        hints.map(([k, label]) => (
          <span key={label} className="flex items-center gap-1.25">
            <Kbd keys={k} size="sm" />
            {label}
          </span>
        ))
      )}
      <span className="min-w-0 flex-1" />
      {session ? (
        <span className={cx('flex min-w-0 items-center gap-1.25', session.permission_mode === 'auto' && 'text-warn')}>
          {modeIcon(session.permission_mode, 12)}
          <span className="truncate">
            {MODE_LABEL[session.permission_mode]}
            {rules && rules.length ? ` · ${rules.length} allow ${rules.length === 1 ? 'rule' : 'rules'}` : ''}
          </span>
        </span>
      ) : null}
    </div>
  );
}

/** "Compacting the context · 12s" with a ring that fills over the request's time budget. */
function CompactingHint({ startedAt }: { startedAt: number }) {
  const now = useNow(1000);
  const elapsed = Math.max(0, now - startedAt);
  return (
    <span role="status" className="flex items-center gap-1.25 text-fg-2">
      <Spinner size={11} decorative className="text-st-running" progress={Math.min(1, elapsed / COMPACT_TIMEOUT_MS)} />
      Compacting the context
      <span aria-hidden className="text-faint">
        ·
      </span>
      <span className="tnum">{formatElapsed(elapsed)}</span>
    </span>
  );
}
