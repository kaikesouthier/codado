import { MoreHorizontal, X } from 'lucide-react';
import { setPermissionMode, useSession } from '@/lib/api';
import { PERMISSION_MODES, type SessionId } from '@/lib/protocol/types';
import { IconButton, Menu, cx } from '../common';
import { ContextPill } from '../header/ContextPill';
import { MODE_TITLE, modeIcon } from '../header/ModePill';
import { StatePill } from '../header/StatePill';
import { TitleEditor } from '../header/TitleEditor';
import { closeSplit, openModelPicker, setActivePane, type PaneId } from './route';

/**
 * Compact pane header in split view (DESIGN.md §6.21): title, state pill, context pill; model and
 * mode inside "⋯"; close (Ctrl W, never stops a session). The active pane gets a 2 px
 * --accent-text line on the bottom edge.
 */
export function PaneHeader({ sessionId, pane, active }: { sessionId: SessionId; pane: PaneId; active: boolean }) {
  const session = useSession(sessionId);
  if (!session) return <div className="h-10 shrink-0 border-b border-border-subtle" />;
  return (
    <div className={cx('relative flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle bg-canvas pr-1.5 pl-4')}>
      <div className="flex min-w-0 flex-1 items-center gap-2">
        <TitleEditor session={session} className="text-sm" />
        <StatePill session={session} />
      </div>
      <ContextPill session={session} compact />
      <Menu
        align="end"
        label="Pane options"
        trigger={
          <IconButton label="Pane options" size={28}>
            <MoreHorizontal size={16} strokeWidth={1.75} />
          </IconButton>
        }
        items={[
          {
            label: 'Change model…',
            shortcut: 'Ctrl+M',
            onSelect: () => {
              setActivePane(pane);
              openModelPicker('header', 'session');
            },
          },
          'separator',
          { heading: 'Permission mode' },
          ...PERMISSION_MODES.map((m) => ({
            label: MODE_TITLE[m],
            icon: modeIcon(m),
            checked: session.permission_mode === m,
            onSelect: () => void setPermissionMode(session.id, m).catch(() => {}),
          })),
          'separator',
          { label: 'Close pane', shortcut: 'Ctrl+W', onSelect: () => closeSplit(pane) },
        ]}
      />
      <IconButton label="Close pane" shortcut="Ctrl W" size={28} onClick={() => closeSplit(pane)}>
        <X size={15} strokeWidth={1.75} />
      </IconButton>
      {active ? <span aria-hidden className="absolute inset-x-0 -bottom-px h-0.5 bg-accent-text" /> : null}
    </div>
  );
}
