import { Check, ChevronRight, X } from 'lucide-react';
import { useState, type FormEvent, type ReactNode } from 'react';
import { deleteAgentType, saveAgentType, useModels } from '@/lib/api';
import { modelLabel } from '@/lib/format';
import { visibleText } from '@/lib/mcp';
import type { AgentType, AgentTypeView, Effort } from '@/lib/protocol/types';
import { Button, ConfirmDialog, Input, Modal, Segmented, cx } from '../common';
import { MAX_DESCRIPTION, MAX_INSTRUCTIONS, factsOf, formOf, hasMore, typeOf, type AgentTypeForm } from './agentTypeForm';
import { saveSetting } from './SettingsCard';

export interface AgentTypeEdit {
  /** The type that is open; null for a new one. */
  type: AgentTypeView | null;
  form: AgentTypeForm;
}

/** Everything a type says, to read: its facts, then how it works. */
export function AgentTypeText({ type: t }: { type: AgentType }) {
  return (
    <div className="flex flex-col gap-2.5 rounded-md border border-border-subtle bg-sunken px-3 py-2.5 text-xs text-fg-2 selectable">
      <dl className="m-0 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
        {factsOf(t).map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="text-fg-3">{k}</dt>
            <dd className="m-0 break-words">{visibleText(v)}</dd>
          </div>
        ))}
      </dl>
      {t.instructions ? <p className="m-0 max-h-72 overflow-y-auto border-t border-border-subtle pt-2.5 leading-[1.55] break-words whitespace-pre-wrap">{visibleText(t.instructions)}</p> : null}
    </div>
  );
}

const SHELL = 'top-[7vh] left-1/2 flex max-h-[86vh] w-150 max-w-[calc(100vw-32px)] -translate-x-1/2 flex-col';

export function AgentTypeDialog({ edit, cwd, tools, readTools, onClose, onCopy, onChanged }: { edit: AgentTypeEdit; cwd: string | null; tools: readonly string[]; readTools: readonly string[]; onClose(): void; onCopy(e: AgentTypeEdit): void; onChanged(): Promise<void> }) {
  const t = edit.type;
  if (t?.source === 'built_in') {
    const plain = !t.instructions && !t.result?.length;
    return (
      <Modal open onOpenChange={(open) => !open && onClose()} title={t.name} className={cx(SHELL, 'pb-4')}>
        <div className="flex min-h-0 flex-col gap-3 overflow-y-auto px-4 pt-1">
          <p className="m-0 text-sm text-fg-2">{visibleText(t.description)}</p>
          <AgentTypeText type={t} />
          <div className="mt-1 flex items-center gap-2">
            <p className="m-0 min-w-0 flex-1 text-xs text-fg-3">{plain ? 'Agents of this kind get only the task itself.' : 'Your own type with the same name is used instead of this one.'}</p>
            {plain ? null : <Button onClick={() => onCopy({ type: null, form: formOf(t) })}>Make my own copy</Button>}
            <Button variant="primary" onClick={onClose}>
              Close
            </Button>
          </div>
        </div>
      </Modal>
    );
  }
  return <FormDialog key={t?.path ?? 'new'} edit={edit} cwd={cwd} tools={tools} readTools={readTools} onClose={onClose} onChanged={onChanged} />;
}

function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <span aria-hidden className="flex items-baseline gap-2 text-xs font-medium text-fg-2">
        {label}
        {hint ? <span className="font-normal text-fg-3">{hint}</span> : null}
      </span>
      {children}
    </div>
  );
}

const EFFORTS: ReadonlyArray<{ value: Effort | 'chat'; label: string }> = [
  { value: 'chat', label: "The chat's" },
  { value: 'off', label: 'Off' },
  { value: 'low', label: 'Low' },
  { value: 'high', label: 'High' },
  { value: 'max', label: 'Max' },
];

function FormDialog({ edit, cwd, tools, readTools, onClose, onChanged }: { edit: AgentTypeEdit; cwd: string | null; tools: readonly string[]; readTools: readonly string[]; onClose(): void; onChanged(): Promise<void> }) {
  const was = edit.type;
  const [form, setForm] = useState(edit.form);
  const [where, setWhere] = useState<'user' | 'project'>(was?.source === 'project' ? 'project' : 'user');
  const [more, setMore] = useState(hasMore(edit.form));
  const [leaving, setLeaving] = useState(false);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const models = useModels();
  const set = (patch: Partial<AgentTypeForm>) => setForm((f) => ({ ...f, ...patch }));
  // Esc or a click outside must not throw away what was written.
  const leave = () => (JSON.stringify(form) === JSON.stringify(edit.form) ? onClose() : setLeaving(true));
  const project = where === 'project' ? cwd : null;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const r = typeOf(form, was ?? undefined);
    if ('error' in r) {
      setMore(true);
      setError(r.error);
      return;
    }
    setError('');
    setBusy(true);
    const saved = await saveSetting('the agent type', () => saveAgentType(project, was?.name ?? null, was?.path ?? null, r.type), setError);
    setBusy(false);
    if (!saved) return;
    await onChanged();
    onClose();
  };
  const remove = async () => {
    if (!was || (await saveSetting('the agent type', async () => (await deleteAgentType(project, was.name, was.path ?? null), true), setError)) === null) return;
    await onChanged();
    onClose();
  };
  const offered = [...new Set([...(form.base === 'explore' ? readTools : tools), ...form.tools])];
  const addable = models.filter((m) => !form.models.includes(`${m.provider}/${m.id}`));
  return (
    <>
      <Modal open onOpenChange={(open) => !open && leave()} title={was ? `Edit ${was.name}` : 'New agent type'} className={SHELL}>
        <form onSubmit={(e) => void submit(e)} className="flex min-h-0 flex-1 flex-col">
          <div className="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto border-t border-border-subtle px-4 pt-3.5 pb-4">
            {was?.state === 'broken' ? (
              <p role="note" className="m-0 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-xs text-fg-2">
                The file has a mistake: {visibleText(was.problem ?? '')}. Saving here writes it anew.
              </p>
            ) : null}
            <div className="grid grid-cols-[minmax(0,1fr)_auto] items-end gap-3">
              <Field label="Name">
                <Input autoFocus={!was} aria-label="Name" value={form.name} maxLength={32} placeholder="tone-checker" spellCheck={false} onChange={(e) => set({ name: e.target.value })} />
              </Field>
              {was || !cwd ? null : (
                <Segmented<'user' | 'project'>
                  label="Use it in"
                  items={[
                    { value: 'user', label: 'Every project' },
                    { value: 'project', label: 'This project' },
                  ]}
                  value={where}
                  onChange={setWhere}
                />
              )}
            </div>
            <Field label="When to use it" hint="The chat chooses by this line.">
              <Input aria-label="When to use it" value={form.description} maxLength={MAX_DESCRIPTION} placeholder="Checks that texts sound friendly and clear" onChange={(e) => set({ description: e.target.value })} />
            </Field>
            <Field label="How it works" hint="What it pays attention to, in your own words.">
              <textarea
                aria-label="How it works"
                value={form.instructions}
                rows={8}
                maxLength={MAX_INSTRUCTIONS}
                onChange={(e) => set({ instructions: e.target.value })}
                className="w-full resize-y rounded-md border border-border bg-sunken px-2.5 py-2 text-sm leading-normal text-fg focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
              />
            </Field>
            <Field label="Its report must have" hint="Names of the parts, with commas. Optional.">
              <Input aria-label="Its report must have" value={form.result} placeholder="verdict, findings" onChange={(e) => set({ result: e.target.value })} />
            </Field>
            <Field label="It may">
              <Segmented<'general' | 'explore'>
                label="It may"
                className="self-start"
                items={[
                  { value: 'general', label: 'Change files and run commands' },
                  { value: 'explore', label: 'Only read' },
                ]}
                value={form.base}
                onChange={(base) => set({ base, tools: base === 'explore' ? form.tools.filter((t) => readTools.includes(t) || t.startsWith('mcp')) : form.tools })}
              />
            </Field>
            <button type="button" aria-expanded={more} onClick={() => setMore((v) => !v)} className="inline-flex items-center gap-1 self-start text-xs font-medium text-fg-2 hover:text-fg">
              <ChevronRight size={12} strokeWidth={1.75} className={cx('transition-transform', more && 'rotate-90')} aria-hidden />
              More choices
            </button>
            {more ? (
              <>
                <Field label="Models" hint="The first one that can be used. None: the chat decides.">
                  <div className="flex flex-wrap items-center gap-1.5">
                    {form.models.map((m) => (
                      <span key={m} title={m} className="inline-flex h-6.5 items-center gap-1 rounded-md border border-border-subtle bg-sunken pr-0.5 pl-2 text-xs text-fg">
                        {modelLabel(models, m)}
                        <button type="button" aria-label={`Remove ${modelLabel(models, m)}`} onClick={() => set({ models: form.models.filter((x) => x !== m) })} className="grid size-5 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg">
                          <X size={12} strokeWidth={2} aria-hidden />
                        </button>
                      </span>
                    ))}
                    <select aria-label="Add a model" value="" onChange={(e) => e.target.value && set({ models: [...form.models, e.target.value] })} className="h-7 max-w-56 rounded-md border border-border bg-sunken px-2 text-xs text-fg-2">
                      <option value="">Add a model…</option>
                      {addable.map((m) => (
                        <option key={`${m.provider}/${m.id}`} value={`${m.provider}/${m.id}`}>
                          {m.display_name || m.id} ({m.provider})
                        </option>
                      ))}
                    </select>
                  </div>
                </Field>
                <div className="grid grid-cols-[auto_minmax(0,1fr)] gap-4">
                  <Field label="Effort">
                    <Segmented label="Effort" items={EFFORTS} value={form.effort} onChange={(effort) => set({ effort })} />
                  </Field>
                  <Field label="Model that holds at least">
                    <Input aria-label="Model that holds at least" value={form.context} placeholder="any size, or 256k" onChange={(e) => set({ context: e.target.value })} />
                  </Field>
                </div>
                <Field label="Tools" hint={form.tools.length ? 'Only the marked ones.' : 'All of them. Mark some to keep only those.'}>
                  <div role="group" aria-label="Tools" className="flex flex-wrap gap-1.5">
                    {offered.map((name) => {
                      const on = form.tools.includes(name);
                      return (
                        <button
                          key={name}
                          type="button"
                          aria-pressed={on}
                          onClick={() => set({ tools: on ? form.tools.filter((t) => t !== name) : [...form.tools, name] })}
                          className={cx('inline-flex h-6 items-center gap-1 rounded-sm border px-1.75 font-mono text-code-sm', on ? 'border-accent-border bg-accent-soft text-accent-text' : 'border-border text-fg-2 hover:bg-hover hover:text-fg')}
                        >
                          {on ? <Check size={11} strokeWidth={2.25} aria-hidden /> : null}
                          {name}
                        </button>
                      );
                    })}
                  </div>
                </Field>
                <Field label="Warn after" hint="Nothing stops it: the chat is told.">
                  <div className="grid grid-cols-3 gap-2">
                    {(
                      [
                        ['steps', 'steps'],
                        ['usd', 'dollars'],
                        ['minutes', 'minutes'],
                      ] as const
                    ).map(([key, unit]) => (
                      <div key={key} className="flex min-w-0 items-center gap-1.5 text-xs text-fg-3">
                        <Input aria-label={`Warn after ${unit}`} inputMode="decimal" value={form[key]} placeholder="–" boxClassName="min-w-0 flex-1" onChange={(e) => set({ [key]: e.target.value })} />
                        {unit}
                      </div>
                    ))}
                  </div>
                </Field>
                {form.base === 'general' ? (
                  <Field label="Its own copy of the code" hint="A git worktree, merged when you or the chat says so.">
                    <Segmented<AgentTypeForm['worktree']>
                      label="Its own copy of the code"
                      className="self-start"
                      items={[
                        { value: 'chat', label: 'As the chat is set' },
                        { value: 'yes', label: 'Yes' },
                        { value: 'no', label: 'No' },
                      ]}
                      value={form.worktree}
                      onChange={(worktree) => set({ worktree })}
                    />
                  </Field>
                ) : null}
              </>
            ) : null}
          </div>
          <div className="flex shrink-0 items-center gap-2 border-t border-border-subtle px-4 py-3">
            {was ? (
              <Button variant="danger" onClick={() => setConfirm(true)}>
                Delete
              </Button>
            ) : null}
            <p role={error ? 'alert' : undefined} className="m-0 min-w-0 flex-1 text-xs break-words text-danger">
              {error}
            </p>
            <Button onClick={onClose}>Cancel</Button>
            <Button type="submit" variant="primary" disabled={!form.name.trim() || !form.description.trim() || busy}>
              Save
            </Button>
          </div>
        </form>
      </Modal>
      <ConfirmDialog open={confirm} onOpenChange={setConfirm} title={`Delete ${was?.name ?? ''}?`} body="Its file is deleted. Agents that already run keep working as they started." confirmLabel="Delete agent type" destructive onConfirm={() => void remove()} />
      <ConfirmDialog open={leaving} onOpenChange={setLeaving} title="Discard your changes?" body="What you wrote here is not saved yet." confirmLabel="Discard" cancelLabel="Keep editing" destructive onConfirm={onClose} />
    </>
  );
}
