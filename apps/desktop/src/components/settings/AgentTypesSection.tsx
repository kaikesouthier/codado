import { Check, ChevronRight, Plus, ShieldX } from 'lucide-react';
import { useCallback, useState } from 'react';
import { listAgentTypes, trustAgentType, useActiveSessionId, useSession } from '@/lib/api';
import { displayPath } from '@/lib/format';
import { visibleText } from '@/lib/mcp';
import type { AgentTypeView } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { SETTINGS_FOLDER_KEY } from '../app/route';
import { Button, Tag } from '../common';
import { AgentTypeDialog, AgentTypeText, type AgentTypeEdit } from './AgentTypeDialog';
import { AGENT_TYPES_CHANGED_KEY, EMPTY_FORM, formOf, usedInstead } from './agentTypeForm';
import { SettingsCard, Unsupported, saveSetting } from './SettingsCard';
import { LoadError, useDaemonList } from './useDaemonList';

/**
 * Settings › Agent types (docs/AGENT_TYPES.md): the specialists a chat hands work to. The user's
 * own first, then those of the open session's project (which wait for approval), then the built-in
 * ones. A row opens the type: a form for the user's and an approved project one, the text for the
 * others.
 */
export function AgentTypesSection() {
  const openCwd = useSession(useActiveSessionId())?.cwd ?? null;
  const [folder] = useUiValue<string | null>(SETTINGS_FOLDER_KEY, null);
  const cwd = folder ?? openCwd;
  const { data: result, error, reload: load } = useDaemonList(useCallback(() => listAgentTypes(cwd), [cwd]));
  const [edit, setEdit] = useState<AgentTypeEdit | null>(null);
  const changed = useCallback(async () => {
    await load();
    setUiValue(AGENT_TYPES_CHANGED_KEY, getUiValue(AGENT_TYPES_CHANGED_KEY, 0) + 1);
  }, [load]);

  if (result === null) {
    return (
      <SettingsCard>
        <Unsupported>The running daemon has no agent types yet. Restart it after updating codado.</Unsupported>
      </SettingsCard>
    );
  }
  const failed = error ? <LoadError what="the agent types" error={error} onRetry={load} /> : null;
  if (!result) return failed;
  const all = result.types;
  const of = (source: AgentTypeView['source']) => result.types.filter((t) => t.source === source);
  const open = (t: AgentTypeView) => setEdit({ type: t, form: formOf(t) });
  const project = of('project');
  return (
    <>
      {failed}
      <SettingsCard
        id="agent-types-yours"
        title="Your types"
        description={
          <>
            For every project. Each is a file in <span className="break-all selectable">{displayPath(result.user_dir)}</span>.
          </>
        }
        action={
          <span id="settings-row-agent-type-new" className="inline-flex rounded-md">
            <Button size="sm" onClick={() => setEdit({ type: null, form: EMPTY_FORM })}>
              <Plus size={14} aria-hidden />
              New agent type
            </Button>
          </span>
        }
      >
        <Types types={of('user')} all={all} onOpen={open} empty="None yet. Make one from scratch, or open a built-in type below and make your own copy." />
      </SettingsCard>
      {cwd && project.length ? (
        <SettingsCard id="agent-types-project" title="This project's types" description={`From ${displayPath(result.project_dir ?? cwd)}. None is used until you approve it, and a changed file asks again.`}>
          <ul className="m-0 flex list-none flex-col p-0">
            {project.map((t) => (
              <li key={t.path ?? t.name} className="border-t border-border-subtle">
                {t.state === 'pending' || t.state === 'denied' ? <Approval type={t} all={all} cwd={cwd} onChanged={changed} /> : <Row type={t} all={all} onOpen={() => open(t)} />}
              </li>
            ))}
          </ul>
        </SettingsCard>
      ) : null}
      <SettingsCard id="agent-types-built-in" title="Built in" description="A chat picks one by itself when it hands work to an agent. You can also ask for one by name.">
        <Types types={of('built_in')} all={all} onOpen={open} empty="" />
      </SettingsCard>
      {edit ? <AgentTypeDialog edit={edit} cwd={cwd} tools={result.tools} readTools={result.read_tools} onClose={() => setEdit(null)} onCopy={setEdit} onChanged={changed} /> : null}
    </>
  );
}

function Types({ types, all, empty, onOpen }: { types: readonly AgentTypeView[]; all: readonly AgentTypeView[]; empty: string; onOpen(t: AgentTypeView): void }) {
  if (!types.length) return <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">{empty}</p>;
  return (
    <ul className="m-0 flex list-none flex-col p-0">
      {types.map((t) => (
        <li key={t.path ?? t.name} className="border-t border-border-subtle">
          <Row type={t} all={all} onOpen={() => onOpen(t)} />
        </li>
      ))}
    </ul>
  );
}

function Row({ type: t, all, onOpen }: { type: AgentTypeView; all: readonly AgentTypeView[]; onOpen(): void }) {
  const broken = t.state === 'broken';
  const problem = visibleText(t.problem ?? '');
  return (
    <button
      type="button"
      data-agent-type={t.name}
      onClick={onOpen}
      className="flex w-full cursor-pointer items-center gap-3 border-0 bg-transparent px-4 py-2.5 text-left hover:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
    >
      <span className="min-w-0 flex-1">
        <b className="block text-sm font-semibold break-words text-fg">{visibleText(t.name)}</b>
        {t.description ? <span className="mt-px block text-xs break-words text-fg-3">{visibleText(t.description)}</span> : null}
        {problem ? <span className={`mt-px block text-xs break-words ${broken ? 'text-danger' : 'text-warn'}`}>{problem.charAt(0).toUpperCase() + problem.slice(1)}</span> : null}
      </span>
      {t.overridden ? <Tag tone="outline">{usedInstead(t.name, all)?.source === 'project' ? "Replaced by the project's" : 'Replaced by yours'}</Tag> : null}
      {broken ? <Tag tone="danger">Not used</Tag> : t.base === 'explore' ? <Tag tone="outline">Reads only</Tag> : null}
      <ChevronRight size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
    </button>
  );
}

/** A project's type the user has not approved: all it says, then Approve or Refuse. */
function Approval({ type: t, all, cwd, onChanged }: { type: AgentTypeView; all: readonly AgentTypeView[]; cwd: string; onChanged(): Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const now = usedInstead(t.name, all);
  const answer = async (allow: boolean) => {
    setBusy(true);
    await saveSetting(`the agent type ${t.name}`, () => trustAgentType(cwd, t.name, t.path ?? null, allow, t.fingerprint ?? null));
    // Also after a refusal to save: the file may have changed since it was shown.
    await onChanged();
    setBusy(false);
  };
  return (
    <div role="group" aria-label={`Agent type ${t.name}`} className="flex flex-col gap-2.5 px-4 py-3">
      <div className="flex items-center gap-3">
        <span className="min-w-0 flex-1">
          <b className="block text-sm font-semibold break-words text-fg">{t.name}</b>
          <span className="mt-px block text-xs break-words text-fg-3">{visibleText(t.description)}</span>
        </span>
        <Tag tone={t.state === 'denied' ? 'neutral' : 'warn'}>{t.state === 'denied' ? 'Refused' : 'Waits for you'}</Tag>
      </div>
      <AgentTypeText type={t} />
      {now ? (
        <p role="note" className="m-0 text-xs text-warn">
          {now.source === 'project'
            ? `Another file of this project is already used as ${t.name}: this one stays unused.`
            : `If you approve it, this project uses it instead of ${now.source === 'user' ? 'your own' : "codado's built-in"} ${t.name}.`}
        </p>
      ) : null}
      <div className="flex gap-2">
        <Button size="sm" variant="primary" icon={<Check size={13} strokeWidth={1.75} />} disabled={busy} onClick={() => void answer(true)}>
          Approve
        </Button>
        {t.state === 'pending' ? (
          <Button size="sm" variant="ghost" icon={<ShieldX size={13} strokeWidth={1.75} />} disabled={busy} onClick={() => void answer(false)}>
            Refuse
          </Button>
        ) : null}
      </div>
    </div>
  );
}
