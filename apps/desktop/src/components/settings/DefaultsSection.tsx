import { ChevronsUpDown, FolderPlus, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { fetchLspStatus, updateConfig, updateConfigFrom, useConfig, useFeature, useModel, useModels } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { modelLabel, splitModelRef } from '@/lib/format';
import { PERMISSION_MODES, type Effort, type LspStatusResult, type PermissionMode } from '@/lib/protocol/types';
import { Button, IconButton, Kbd, ProviderTile, RadioCard, Switch, Tag } from '../common';
import { openModelPicker } from '../app/route';
import { useAgentModels, useModelNames } from '../models/agentModels';
import { EffortSegment } from '../composer/EffortSegment';
import { MODE_MEANING, MODE_TITLE } from '../header/ModeMenu';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Session defaults (DESIGN.md §6.19): what a new session starts with. Card Model: the
 * default model (opens the model picker; Enter sets the default) and reasoning effort (only the
 * model's levels). Card Permissions: the default permission mode as four radio cards, and a
 * footnote on "Always allow" rules (they belong to one session; the inspector lists them).
 * Card While codado works: quick replies. Card Language servers: type-check feedback after edits (docs/LSP_PLAN.md).
 * Changing a default never touches a running session. Desktop control has its own page
 * (DesktopSection).
 */
export function DefaultsSection() {
  return (
    <>
      <ModelCard />
      <PermissionsCard />
      <WhileWorkingCard />
      <LspCard />
    </>
  );
}

function ModelCard() {
  const config = useConfig();
  const models = useModels();
  const model = useModel(config?.default_model);
  const canWrite = useFeature('update_config') !== false;
  const forAgents = useAgentModels('default', null);
  const agentNames = useModelNames(forAgents.list);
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
      {forAgents.supported ? (
        <SetRow row="default-agent-models" label="Models for agents" help={agentNames ? `New chats may start agents on ${agentNames}.` : "New chats start agents on the chat's own model. Choose more, and the chat picks one for each agent."}>
          <Button disabled={!canWrite} onClick={() => openModelPicker('header', 'default', true)}>
            {forAgents.list.length ? `${forAgents.list.length} chosen` : 'Choose…'}
          </Button>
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

/** `quick_reply`: a short answer at once to a message sent during a turn (docs/QUICK_REPLY.md). */
export function WhileWorkingCard() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false;
  // A daemon from before quick replies has no such setting.
  if (config?.quick_reply === undefined) return null;
  return (
    <SettingsCard id="defaults-working" title="While codado works">
      <SetRow row="quick-reply" label="Quick reply" help="When you write while codado is working, it answers in a few words right away and keeps working. Costs one small extra request per message.">
        <Switch label="Quick reply" checked={config.quick_reply} disabled={!canWrite} onChange={(v) => void saveSetting('quick replies', () => updateConfig({ quick_reply: v }))} />
      </SetRow>
    </SettingsCard>
  );
}

/**
 * `[lsp]`: after an edit, the file's language server checks it and the model sees the errors.
 * Servers run the project's code, so outside Auto mode they start only in trusted folders (added
 * here or with "Trust folder" on an edit card). Which server runs, and how, stays in config.toml.
 */
export function LspCard() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config?.lsp;
  const [status, setStatus] = useState<LspStatusResult | null>(null);
  const enabled = config?.lsp?.enabled ?? true;
  const dirs = config?.lsp?.trusted_dirs ?? [];
  useEffect(() => {
    let live = true;
    fetchLspStatus().then(
      (s) => live && setStatus(s),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [enabled, dirs.length]);
  // Changed on the list as the daemon has it now: a folder added to config.toml by hand meanwhile stays.
  const changeDirs = (change: (current: string[]) => string[] | null) =>
    void saveSetting('the trusted folders', () =>
      updateConfigFrom((c) => {
        const next = change(c.lsp?.trusted_dirs ?? []);
        return next ? { lsp: { trusted_dirs: next } } : null;
      }),
    );
  const addFolder = async () => {
    const dir = await getBridge().pickFolder({ title: 'Trust a folder for language servers' });
    if (dir && !dirs.includes(dir)) changeDirs((current) => (current.includes(dir) ? null : [...current, dir]));
  };
  return (
    <SettingsCard id="defaults-lsp" title="Language servers" description="Type-check a file after the model edits it, so it sees its errors without a build.">
      <SetRow
        row="language-servers"
        label="Check edits"
        help="rust-analyzer, typescript-language-server, pyright, gopls or clangd, when installed. A server runs the project's code (build scripts, plugins): in Auto mode it starts in any folder, otherwise only in the folders below."
      >
        <Switch label="Check edits" checked={enabled} disabled={!canWrite} onChange={(v) => void saveSetting('language servers', () => updateConfig({ lsp: { enabled: v } }))} />
      </SetRow>
      <SetRow row="lsp-warnings" label="Warnings too" help="Tell the model about warnings, not only errors. The app shows them either way.">
        <Switch label="Warnings too" checked={config?.lsp?.warnings ?? false} disabled={!canWrite || !enabled} onChange={(v) => void saveSetting('the warnings setting', () => updateConfig({ lsp: { warnings: v } }))} />
      </SetRow>
      <SetRow
        row="lsp-trusted"
        label="Trusted folders"
        help="Language servers may run in these folders and everything below them, and they run the project's code there (build scripts, proc macros, the project's own TypeScript). The agent's own edits in a trusted folder can make that code run, in every mode, Accept edits included. Not your home folder or a drive root."
        column
      >
        {dirs.length ? (
          <ul className="m-0 flex list-none flex-col gap-1 p-0">
            {dirs.map((d) => (
              <li key={d} className="flex items-center gap-2 text-sm">
                <code className="min-w-0 flex-1 truncate text-fg-2" title={d}>
                  {d}
                </code>
                <IconButton label={`Stop trusting ${d}`} size={24} disabled={!canWrite} onClick={() => changeDirs((current) => current.filter((x) => x !== d))}>
                  <X size={14} aria-hidden />
                </IconButton>
              </li>
            ))}
          </ul>
        ) : (
          <p className="m-0 text-xs text-fg-3">None yet. An edit card offers "Trust folder" when a server could check the file.</p>
        )}
        <div>
          <Button size="sm" variant="ghost" icon={<FolderPlus size={14} aria-hidden />} disabled={!canWrite} onClick={() => void addFolder()}>
            Add folder…
          </Button>
        </div>
      </SetRow>
      {status ? (
        <SetRow row="lsp-servers" label="Installed" help="Found on PATH, or set in config.toml ([lsp.servers.<language>])." column>
          <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
            {status.languages.map((l) => {
              const running = l.servers.filter((s) => s.state !== 'failed').length;
              const failed = l.servers.find((s) => s.state === 'failed');
              return (
                <li key={l.language} className="flex items-baseline gap-2 text-sm">
                  <span className="w-44 shrink-0 text-fg">{l.label}</span>
                  {!l.enabled ? (
                    <Tag tone="dashed">off</Tag>
                  ) : l.path ? (
                    <span className="min-w-0 flex-1 truncate text-fg-2" title={l.path}>
                      {l.server}
                      {running ? <span className="text-fg-3"> · {running} running</span> : null}
                      {failed ? <span className="text-danger" title={failed.detail ?? undefined}> · failed</span> : null}
                    </span>
                  ) : (
                    <span className="min-w-0 flex-1 truncate text-fg-3" title={l.install_hint}>
                      not installed: <code>{l.install_hint}</code>
                    </span>
                  )}
                </li>
              );
            })}
          </ul>
        </SetRow>
      ) : null}
      {!canWrite && config ? <Unsupported>This daemon can't change language servers from the app; they come from config.toml.</Unsupported> : null}
    </SettingsCard>
  );
}
