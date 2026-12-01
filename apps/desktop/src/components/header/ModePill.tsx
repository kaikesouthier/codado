import { ChevronDown, Shield, ShieldAlert, ShieldCheck, ShieldOff } from 'lucide-react';
import type { ReactNode } from 'react';
import { setPermissionMode } from '@/lib/api';
import { PERMISSION_MODES, type PermissionMode, type Session } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Menu, Tag, cx } from '../common';
import { MODE_MENU_KEY } from '../app/route';

export const MODE_LABEL: Record<PermissionMode, string> = {
  auto: 'Auto',
  accept_edits: 'Accept edits',
  ask_writes: 'Ask writes',
  read_only: 'Read-only',
};

/** Long labels (settings radio cards). */
export const MODE_TITLE: Record<PermissionMode, string> = {
  auto: 'Auto',
  accept_edits: 'Accept edits',
  ask_writes: 'Ask before writes',
  read_only: 'Read-only',
};

/** One-line meanings (menu, settings). */
export const MODE_MEANING: Record<PermissionMode, string> = {
  auto: 'Everything runs without asking.',
  accept_edits: 'Workspace edits run; shell asks.',
  ask_writes: 'Reads run; edits, writes and shell ask.',
  read_only: 'Mutating tools are denied.',
};

export function modeIcon(mode: PermissionMode, size = 14): ReactNode {
  const p = { size, strokeWidth: 1.75, 'aria-hidden': true } as const;
  if (mode === 'auto') return <ShieldAlert {...p} />;
  if (mode === 'accept_edits') return <ShieldCheck {...p} />;
  if (mode === 'read_only') return <ShieldOff {...p} />;
  return <Shield {...p} />;
}

export interface ModeMenuProps {
  mode: PermissionMode;
  onChange(mode: PermissionMode): void;
  trigger: React.ReactElement;
  /** Controlled by the global Ctrl Shift M when `menuKey` is given. */
  menuKey?: string;
  align?: 'start' | 'end';
  side?: 'top' | 'bottom';
}

/** The four permission modes with one-line meanings; Auto is tagged "Risky". */
export function ModeMenu({ mode, onChange, trigger, menuKey, align = 'end', side = 'bottom' }: ModeMenuProps) {
  const [open, setOpen] = useUiValue<boolean>(menuKey ?? 'app:mode-menu-local', false);
  return (
    <Menu
      label="Permission mode"
      align={align}
      side={side}
      open={menuKey ? open : undefined}
      onOpenChange={menuKey ? setOpen : undefined}
      className="w-72"
      trigger={trigger}
      items={[
        { heading: 'Permission mode' },
        ...PERMISSION_MODES.map((m) => ({
          icon: modeIcon(m),
          label: (
            <>
              {MODE_TITLE[m]}
              {m === 'auto' ? <Tag tone="warn">Risky</Tag> : null}
            </>
          ),
          description: MODE_MEANING[m],
          checked: m === mode,
          onSelect: () => onChange(m),
        })),
      ]}
    />
  );
}

/** Mode pill: shield · "Ask writes" · chevron → menu (label = header compression step 3). */
export function ModePill({ session, menuKey = MODE_MENU_KEY }: { session: Session; menuKey?: string }) {
  return (
    <ModeMenu
      mode={session.permission_mode}
      menuKey={menuKey}
      onChange={(m) => void setPermissionMode(session.id, m).catch((e) => console.warn('[codado] set mode failed', e))}
      trigger={
        <button
          type="button"
          aria-label={`Permission mode: ${MODE_LABEL[session.permission_mode]} (Ctrl Shift M)`}
          data-icon-pill
          className={cx(
            'inline-flex h-7.5 shrink-0 items-center gap-1.75 rounded-md border px-2.5 text-sm font-medium whitespace-nowrap transition-colors duration-(--dur-fast)',
            session.permission_mode === 'auto'
              ? 'border-warn-border text-warn hover:bg-hover'
              : 'border-border-subtle text-fg-2 hover:border-border hover:bg-hover hover:text-fg aria-expanded:bg-hover',
          )}
        >
          <span className={session.permission_mode === 'auto' ? 'text-warn' : 'text-fg-3'}>{modeIcon(session.permission_mode)}</span>
          <span data-hide="3" data-hid="mode" data-gap="7">
            {MODE_LABEL[session.permission_mode]}
          </span>
          <span data-hide="5" data-hid="mode-chev" data-gap="5" className="-ml-0.5 flex text-faint">
            <ChevronDown size={12} strokeWidth={2} aria-hidden />
          </span>
        </button>
      }
    />
  );
}
