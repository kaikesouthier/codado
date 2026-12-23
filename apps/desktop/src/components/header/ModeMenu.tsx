import { Shield, ShieldAlert, ShieldCheck, ShieldOff } from 'lucide-react';
import type { ReactNode } from 'react';
import { PERMISSION_MODES, type PermissionMode } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { Menu, Tag } from '../common';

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
