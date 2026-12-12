import { ChevronsUpDown } from 'lucide-react';
import { updateConfig, useConfig, useFeature, useModel, useModels } from '@/lib/api';
import { modelLabel, splitModelRef } from '@/lib/format';
import { PERMISSION_MODES, type Effort, type PermissionMode } from '@/lib/protocol/types';
import { Kbd, ProviderTile, RadioCard, Switch, Tag } from '../common';
import { openModelPicker } from '../app/route';
import { EffortSegment } from '../composer/EffortSegment';
import { MODE_MEANING, MODE_TITLE } from '../header/ModePill';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Session defaults (DESIGN.md §6.19): what a new session starts with. Card Model: the
 * default model (opens the model picker; Enter sets the default) and reasoning effort (only the
 * model's levels). Card Permissions: the default permission mode as four radio cards, and a
 * footnote on "Always allow" rules (they belong to one session; the inspector lists them).
 * Card Desktop control: the switch that gives sessions the `desktop` tool (off by default).
 * Changing a default never touches a running session.
 */
export function DefaultsSection() {
  return (
    <>
      <ModelCard />
      <PermissionsCard />
      <DesktopCard />
    </>
  );
}

function ModelCard() {
  const config = useConfig();
  const models = useModels();
  const model = useModel(config?.default_model);
  const canWrite = useFeature('update_config') !== false;
  if (!config) {
    return (
      <SettingsCard id="defaults-model" title="Model" description="Changing these never touches a running session.">
        <Unsupported>This daemon doesn't share its configuration with the app yet. Defaults come from config.toml.</Unsupported>
      </SettingsCard>
    );
  }
  return (
    <SettingsCard id="defaults-model" title="Model" description="Changing these never touches a running session.">
      <SetRow
        row="default-model"
        label="Model"
        help={
          <>
            Used by New session and <code className="text-code-sm text-fg-2">codado run</code>
          </>
        }
      >
        <button
          type="button"
          disabled={!canWrite}
          onClick={() => openModelPicker('header', 'default')}
          className="inline-flex h-8 shrink-0 items-center gap-2 rounded-md border border-border bg-raised pr-2 pl-2.5 text-sm font-medium whitespace-nowrap text-fg transition-colors duration-(--dur-fast) hover:bg-raised-hover disabled:opacity-45"
        >
          <ProviderTile provider={splitModelRef(config.default_model).provider} />
          {modelLabel(models, config.default_model)}
          <ChevronsUpDown size={14} strokeWidth={1.75} className="text-fg-3" aria-hidden />
        </button>
      </SetRow>
      {model?.effort_levels.length ? (
        <SetRow row="default-effort" label="Reasoning effort" help="Only the levels this model has.">
          <EffortSegment model={model} value={config.default_effort} onChange={(e: Effort) => void saveSetting('the default effort', () => updateConfig({ default_effort: e }))} />
        </SetRow>
      ) : null}
      {!canWrite ? <Unsupported>This daemon can't change its configuration from the app yet.</Unsupported> : null}
    </SettingsCard>
  );
}

/** The default permission mode (Auto "Risky", Accept edits, Ask before writes, Read-only). */
export function PermissionsCard() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  const mode: PermissionMode = config?.permission_mode ?? 'ask_writes';
  const pick = (m: PermissionMode) => {
    if (canWrite && m !== mode) void saveSetting('the permission mode', () => updateConfig({ permission_mode: m }));
  };
  return (
    <SettingsCard id="defaults-permissions" title="Permissions" description="What new sessions may do without asking you first.">
      <SetRow row="permission-mode" column label="Permission mode" help="Each session can still change its own mode from the header.">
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
        <p className="m-0 text-xs text-fg-3">
          “Always allow” rules belong to one session. Review or remove them in the inspector (<Kbd keys="Ctrl+I" />).
        </p>
      </SetRow>
      {!canWrite ? <Unsupported>This daemon can't change its configuration from the app yet; the default mode comes from config.toml.</Unsupported> : null}
    </SettingsCard>
  );
}

/**
 * `[desktop] enabled`: sessions get the `desktop` tool (screenshots, mouse and keyboard). Which
 * apps are off-limits stays in config.toml (`deny_apps`, `allow_apps`).
 */
export function DesktopCard() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  return (
    <SettingsCard id="defaults-desktop" title="Desktop control" description="Let models see and operate the apps on your screen.">
      <SetRow
        row="desktop-control"
        label="Desktop control"
        help="Screenshots, mouse and keyboard on this computer. Asks before each new app unless the session is in Auto, never runs read-only, and never touches terminals, password managers, sign-in prompts or codado. Ctrl+Alt+Esc stops it."
      >
        <Switch
          label="Desktop control"
          checked={config?.desktop?.enabled ?? false}
          disabled={!canWrite}
          onChange={(v) => void saveSetting('desktop control', () => updateConfig({ desktop: { enabled: v } }))}
        />
      </SetRow>
    </SettingsCard>
  );
}
