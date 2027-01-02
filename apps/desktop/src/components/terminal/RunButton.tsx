import { Play } from 'lucide-react';
import { useState } from 'react';
import { useFeature } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import type { Runnable } from './runnable';
import { runInTerminal } from './terminalState';

/** Runs a command the agent wrote in the user's own terminal, where they see and steer it. */
export function RunButton({ sessionId, run }: { sessionId: SessionId; run: Runnable }) {
  const supported = useFeature('terminal_run') !== false;
  const [busy, setBusy] = useState(false);
  if (!supported) return null;
  const onClick = async (e: React.MouseEvent) => {
    e.stopPropagation();
    setBusy(true);
    await runInTerminal(sessionId, run.command, run.shell);
    // A double click is one run.
    setTimeout(() => setBusy(false), 600);
  };
  return (
    <button type="button" className="tx-ghost-btn" title="Run in your terminal" disabled={busy} onClick={onClick}>
      <Play size={13} strokeWidth={1.75} aria-hidden />
      Run
    </button>
  );
}
