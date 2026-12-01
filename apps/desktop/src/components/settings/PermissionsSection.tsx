import { ShieldCheck } from 'lucide-react';
import { updateConfig, useConfig, useFeature } from '@/lib/api';
import { PERMISSION_MODES, type PermissionMode } from '@/lib/protocol/types';
import { RadioCard, Tag } from '../common';
import { MODE_MEANING, MODE_TITLE } from '../header/ModePill';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Permissions (DESIGN.md §6.19): the default permission mode as four radio cards (Auto
 * "Risky", Accept edits, Ask before writes, Read-only) with one-line meanings. Allow rules are
 * remembered per session and listed in the inspector.
 */
export function PermissionsSection() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  const mode: PermissionMode = config?.permission_mode ?? 'ask_writes';
  const pick = (m: PermissionMode) => {
    if (canWrite && m !== mode) void saveSetting('the permission mode', () => updateConfig({ permission_mode: m }));
  };
  return (
    <SettingsCard id="permissions" icon={<ShieldCheck size={16} strokeWidth={1.75} />} title="Permissions" description="What new sessions may do without asking you first.">
      <SetRow column label="Permission mode" help="Each session can still change its own mode from the header.">
        <div role="radiogroup" aria-label="Default permission mode" className="grid grid-cols-2 gap-2">
          {PERMISSION_MODES.map((m) => (
            <RadioCard
              key={m}
              checked={mode === m}
              onSelect={() => pick(m)}
              title={MODE_TITLE[m]}
              badge={m === 'auto' ? <Tag tone="warn">Risky</Tag> : undefined}
              description={MODE_MEANING[m]}
            />
          ))}
        </div>
      </SetRow>
      <SetRow label="Allow rules" help="“Always allow” remembers a command prefix or path for one session. Review or remove them in the inspector (Ctrl I)." />
      {!canWrite ? <Unsupported>This daemon can't change its configuration from the app yet; the default mode comes from config.toml.</Unsupported> : null}
    </SettingsCard>
  );
}
