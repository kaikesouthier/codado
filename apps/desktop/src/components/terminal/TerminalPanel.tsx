import { ChevronDown, MessageSquarePlus, Plus, TerminalSquare, X } from 'lucide-react';
import { lazy, Suspense, useCallback, useState, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from 'react';
import { useConnection } from '@/lib/api';
import type { SessionId, TerminalInfo } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { ErrorBoundary } from '../app/ErrorBoundary';
import { Button, cx, IconButton, Menu } from '../common';
import { draftKey } from '../composer/send';
import { isShellKey } from './terminalKeys';
import {
  clampHeight,
  closeTerminal,
  focusComposer,
  openTerminal,
  PANEL_MIN_H,
  readHeight,
  saveHeight,
  setActiveTerminal,
  toggleTerminalPanel,
  useSessionTerminals,
} from './terminalState';

const Emulator = lazy(() => import('./Emulator'));

/** "PowerShell", and "PowerShell 2" when there are several. */
export function tabNames(terminals: readonly TerminalInfo[]): string[] {
  const seen = new Map<string, number>();
  return terminals.map((t) => {
    const name = t.label || t.shell;
    const n = (seen.get(name) ?? 0) + 1;
    seen.set(name, n);
    return n > 1 ? `${name} ${n}` : name;
  });
}

/** The selected text as a block at the end of what is being written. */
export function addToDraft(draft: string, selected: string): string {
  const text = selected.replace(/[ \t]+$/gm, '').replace(/^\n+|\n+$/g, '');
  // A fence longer than any in the text, so the text cannot end it.
  const fence = '`'.repeat(Math.max(3, ...[...text.matchAll(/`+/g)].map((m) => m[0].length + 1)));
  return `${draft.trimEnd()}${draft.trim() ? '\n\n' : ''}${fence}\n${text}\n${fence}\n`;
}

function ResizeHandle({ height, onHeight }: { height: number; onHeight: (h: number, done: boolean) => void }) {
  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startY = e.clientY;
    const el = e.currentTarget;
    el.setPointerCapture?.(e.pointerId);
    const move = (ev: PointerEvent) => onHeight(clampHeight(height + (startY - ev.clientY)), false);
    const up = (ev: PointerEvent) => {
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', up);
      el.removeEventListener('pointercancel', up);
      onHeight(clampHeight(height + (startY - ev.clientY)), true);
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
  };
  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 64 : 16;
    if (e.key === 'ArrowUp') onHeight(clampHeight(height + step), true);
    else if (e.key === 'ArrowDown') onHeight(clampHeight(height - step), true);
    else return;
    e.preventDefault();
  };
  return (
    <div
      role="separator"
      aria-orientation="horizontal"
      aria-label="Resize the terminal"
      aria-valuenow={height}
      aria-valuemin={PANEL_MIN_H}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      className="absolute inset-x-0 -top-1 z-10 h-2 cursor-row-resize touch-none outline-none hover:bg-accent/30 focus-visible:bg-accent/40"
    />
  );
}

/** The user's terminals of the focused session, under the conversation (Ctrl+`). */
export function TerminalPanel({ sessionId }: { sessionId: SessionId }) {
  const { list, active } = useSessionTerminals(sessionId);
  const connected = useConnection().status === 'connected';
  const [height, setHeight] = useState(readHeight);
  const [selected, setSelected] = useState('');
  const names = tabNames(list.terminals);

  const onHeight = useCallback((h: number, done: boolean) => {
    setHeight(h);
    if (done) saveHeight(h);
  }, []);
  const toChat = () => {
    const key = draftKey(sessionId);
    setUiValue(key, addToDraft(getUiValue(key, ''), selected));
    focusComposer();
  };
  const onTabKey = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const dir = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
    const at = list.terminals.findIndex((t) => t.id === active?.id);
    const next = list.terminals[(at + dir + list.terminals.length) % list.terminals.length];
    if (!dir || !next) return;
    e.preventDefault();
    setActiveTerminal(sessionId, next.id);
    e.currentTarget.querySelectorAll<HTMLElement>('[role="tab"]')[list.terminals.indexOf(next)]?.focus();
  };

  return (
    <section
      aria-label="Terminal"
      data-focus-zone="terminal"
      style={{ height }}
      // What the shell gets is not also a shortcut of the app.
      onKeyDown={(e) => {
        if ((e.target as Element).closest('[data-terminal]') && isShellKey(e.nativeEvent)) e.stopPropagation();
      }}
      className="relative flex max-h-[70%] min-h-0 shrink-0 flex-col border-t border-border-subtle bg-(--term-bg)"
    >
      <ResizeHandle height={height} onHeight={onHeight} />
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-border-subtle bg-app px-2">
        <div role="tablist" aria-label="Terminals" onKeyDown={onTabKey} className="flex min-w-0 items-center gap-1 overflow-x-auto [scrollbar-width:none]">
          {list.terminals.map((t, i) => {
            const on = t.id === active?.id;
            return (
              <div key={t.id} className={cx('group/tab flex h-6.5 shrink-0 items-center rounded-md', on ? 'bg-selected text-fg' : 'text-fg-3 hover:bg-hover hover:text-fg-2')}>
                <button
                  type="button"
                  role="tab"
                  aria-selected={on}
                  tabIndex={on ? 0 : -1}
                  title={[t.title, t.cwd].filter(Boolean).join('\n')}
                  onClick={() => setActiveTerminal(sessionId, t.id)}
                  onAuxClick={(e) => e.button === 1 && void closeTerminal(t)}
                  className="flex h-full items-center gap-1.5 rounded-md pl-2 text-xs"
                >
                  <TerminalSquare size={13} strokeWidth={1.75} aria-hidden />
                  <span className={cx(!t.running && 'line-through')}>{names[i]}</span>
                </button>
                <button
                  type="button"
                  aria-label={`Close ${names[i]}`}
                  title={t.running ? 'Close (ends what runs in it)' : 'Close'}
                  onClick={() => void closeTerminal(t)}
                  className={cx('mx-0.5 flex size-5 items-center justify-center rounded-sm hover:bg-active', !on && 'opacity-0 group-hover/tab:opacity-100 focus-visible:opacity-100')}
                >
                  <X size={12} strokeWidth={2} aria-hidden />
                </button>
              </div>
            );
          })}
        </div>
        <IconButton label="New terminal" size={28} disabled={!connected} onClick={() => void openTerminal(sessionId)}>
          <Plus size={14} strokeWidth={1.75} />
        </IconButton>
        {list.shells.length > 1 ? (
          <Menu
            side="top"
            label="New terminal with"
            trigger={
              <IconButton label="Choose a shell" size={24} noTooltip disabled={!connected}>
                <ChevronDown size={12} strokeWidth={1.75} />
              </IconButton>
            }
            items={list.shells.map((s) => ({ label: s.label, onSelect: () => void openTerminal(sessionId, s.id) }))}
          />
        ) : null}
        <span className="flex-1" />
        {selected.trim() ? (
          <Button size="sm" variant="ghost" icon={<MessageSquarePlus size={13} strokeWidth={1.75} />} onClick={toChat}>
            Add to chat
          </Button>
        ) : null}
        <IconButton label="Hide the terminal" shortcut="Ctrl `" size={28} onClick={() => toggleTerminalPanel(sessionId, false)}>
          <X size={14} strokeWidth={1.75} />
        </IconButton>
      </div>
      {active ? (
        <ErrorBoundary
          name="terminal"
          resetKey={active.id}
          fallback={(_e, reset) => (
            <div className="flex flex-1 items-center justify-center gap-3 text-sm text-fg-2">
              The terminal's view stopped working. What runs in it goes on.
              <Button size="sm" onClick={reset}>
                Show it again
              </Button>
            </div>
          )}
        >
          <div className="min-h-0 flex-1 py-1.5 pr-1 pl-3">
            <Suspense fallback={null}>
              <Emulator key={active.id} id={active.id} label={names[list.terminals.indexOf(active)] ?? 'Terminal'} onSelection={setSelected} />
            </Suspense>
          </div>
          {!active.running ? (
            <div role="status" className="flex h-9 shrink-0 items-center gap-2 border-t border-border-subtle bg-app px-3 text-xs text-fg-2">
              <span className="min-w-0 flex-1 truncate">This shell ended{active.exit_code === null ? '' : ` with code ${active.exit_code}`}.</span>
              <Button size="sm" variant="ghost" onClick={() => void closeTerminal(active)}>
                Close
              </Button>
              <Button size="sm" onClick={() => void openTerminal(sessionId, active.shell).then(() => closeTerminal(active))}>
                Open a new one
              </Button>
            </div>
          ) : null}
        </ErrorBoundary>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 text-sm text-fg-3">
          {list.loaded ? 'No terminal is open in this session.' : connected ? null : 'Waiting for codado…'}
          {list.loaded ? (
            <Button size="sm" onClick={() => void openTerminal(sessionId)}>
              Open a terminal
            </Button>
          ) : null}
        </div>
      )}
    </section>
  );
}
