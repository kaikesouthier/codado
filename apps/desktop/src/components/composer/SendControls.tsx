import { ArrowUp, Bot, ChevronDown, Square } from 'lucide-react';
import { Button, Kbd, Menu, Spinner, Tooltip } from '../common';

export interface SendControlsProps {
  running: boolean;
  /** There is text or an attachment. */
  hasDraft: boolean;
  /** Uploads still running: Send waits for them (the button shows a spinner). */
  uploading?: boolean;
  /** A send is in flight (or the session is compacting). */
  busy?: boolean;
  /** Enter answers the session's pending question (ask_user) instead of queueing. */
  answer?: boolean;
  onSend(): void;
  /** `keepAgents`: stop only this session, its agents keep working. */
  onStop(keepAgents?: boolean): void;
  /** Agents below this session that are running: Stop then asks whether they stop too. */
  runningAgents?: number;
}

/**
 * Actions (DESIGN.md §6.14): idle → Send (32 px primary icon button, disabled until there is text or
 * an attachment). Running → Stop (secondary, square icon) and, when there is a draft, Queue ⏎
 * (primary). The label always says what Enter will do.
 */
export function SendControls({ running, hasDraft, uploading, busy, answer, onSend, onStop, runningAgents = 0 }: SendControlsProps) {
  if (running) {
    const stopIcon = <Square size={10} fill="currentColor" strokeWidth={0} aria-hidden />;
    return (
      <span className="flex shrink-0 items-center gap-1.5">
        {runningAgents > 0 ? (
          // Esc stays the one kill switch; the button asks.
          <Menu
            label="Stop"
            align="end"
            side="top"
            trigger={
              <Button variant="secondary" icon={stopIcon} aria-label={`Stop: this session has ${runningAgents} running agent${runningAgents === 1 ? '' : 's'}`}>
                Stop <ChevronDown size={12} strokeWidth={2} aria-hidden />
              </Button>
            }
            items={[
              {
                label: 'Stop everything',
                icon: <Square size={12} fill="currentColor" strokeWidth={0} />,
                shortcut: 'Esc',
                description: `This session and its ${runningAgents} running agent${runningAgents === 1 ? '' : 's'} stop.`,
                onSelect: () => onStop(false),
              },
              {
                label: 'Stop only this session',
                icon: <Bot size={14} />,
                description: 'Its agents keep working. Their reports wait here until you write again.',
                onSelect: () => onStop(true),
              },
            ]}
          />
        ) : (
          <Tooltip content="Stop the turn" shortcut="Esc" side="top">
            <Button variant="secondary" icon={stopIcon} onClick={() => onStop(false)} aria-label="Stop (Esc)">
              Stop
            </Button>
          </Tooltip>
        )}
        {hasDraft ? (
          <Button variant="primary" onClick={onSend} disabled={busy} aria-label={answer ? 'Answer (Enter)' : 'Queue (Enter)'}>
            {answer ? 'Answer' : 'Queue'} <Kbd keys="Enter" tone="on-accent" className="h-4.25 min-w-4.25 px-1" />
          </Button>
        ) : null}
      </span>
    );
  }
  return (
    <Tooltip content={uploading ? 'Waiting for uploads…' : 'Send'} shortcut={uploading ? undefined : 'Enter'} side="top">
      <button
        type="button"
        aria-label="Send (Enter)"
        disabled={!hasDraft || busy}
        onClick={onSend}
        className="inline-flex size-8 shrink-0 items-center justify-center rounded-md bg-accent text-on-accent transition-colors duration-(--dur-fast) hover:bg-accent-hover disabled:pointer-events-none disabled:opacity-45"
      >
        {uploading || busy ? <Spinner size={14} decorative className="text-on-accent" /> : <ArrowUp size={16} strokeWidth={2} aria-hidden />}
      </button>
    </Tooltip>
  );
}
