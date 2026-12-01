import { Box, ChevronsUpDown } from 'lucide-react';
import { updateConfig, useConfig, useFeature, useModel, useModels } from '@/lib/api';
import { modelLabel, splitModelRef } from '@/lib/format';
import type { Effort } from '@/lib/protocol/types';
import { ProviderTile, Switch } from '../common';
import { openModelPicker } from '../app/route';
import { EffortSegment } from '../composer/EffortSegment';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Models & defaults (DESIGN.md §6.19): default model (opens the model picker; Enter sets
 * the default) and reasoning effort (only the model's levels; Off is hidden for models with mandatory
 * thinking). Changing these never touches a running session.
 */
export function DefaultsSection() {
  const config = useConfig();
  const models = useModels();
  const model = useModel(config?.default_model);
  const canWrite = useFeature('update_config') !== false;
  if (!config) {
    return (
      <SettingsCard id="models" icon={<Box size={16} strokeWidth={1.75} />} title="Defaults for new sessions" description="Changing these never touches a running session.">
        <Unsupported>This daemon doesn't share its configuration with the app yet. Defaults come from config.toml.</Unsupported>
      </SettingsCard>
    );
  }
  return (
    <SettingsCard id="models" icon={<Box size={16} strokeWidth={1.75} />} title="Defaults for new sessions" description="Changing these never touches a running session.">
      <SetRow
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
        <SetRow label="Reasoning effort" help="Off is hidden for models with mandatory thinking">
          <EffortSegment
            model={model}
            value={config.default_effort}
            onChange={(e: Effort) => void saveSetting('the default effort', () => updateConfig({ default_effort: e }))}
          />
        </SetRow>
      ) : null}
      <SetRow label="Resume on start" help="Turns interrupted by a daemon restart continue when it comes back">
        <ResumeSwitch />
      </SetRow>
      {!canWrite ? <Unsupported>This daemon can't change its configuration from the app yet.</Unsupported> : null}
    </SettingsCard>
  );
}


function ResumeSwitch() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false;
  if (!config) return null;
  return (
    <Switch
      label="Resume interrupted turns on start"
      checked={config.resume_on_start}
      disabled={!canWrite}
      onChange={(v) => void saveSetting('resume on start', () => updateConfig({ resume_on_start: v }))}
    />
  );
}
