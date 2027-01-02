import { Plus } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react';
import { deleteMemory, listMemories, saveMemory, updateConfig, useConfig, useFeature } from '@/lib/api';
import type { MemoryKind, MemoryNote } from '@/lib/protocol/types';
import { Button, ConfirmDialog, Input, Modal, Segmented, Switch, Tag } from '../common';
import { SetRow, SettingsCard, Unsupported, saveSetting } from './SettingsCard';

/**
 * Settings › Memory: the notes sessions keep for later ones (the `memory` tool,
 * docs/MEMORY_PLAN.md). Codado saves them by itself; here the user reads, corrects, deletes and
 * adds them. One card for the switch, one for the notes about the user, one per project.
 */

const KINDS: ReadonlyArray<{ value: MemoryKind; label: string }> = [
  { value: 'decision', label: 'Decision' },
  { value: 'preference', label: 'Preference' },
  { value: 'lesson', label: 'Lesson' },
  { value: 'reference', label: 'Reference' },
];
const KIND_LABEL = Object.fromEntries(KINDS.map((k) => [k.value, k.label])) as Record<MemoryKind, string>;

interface Draft {
  project: string | null;
  /** The note's name as stored; empty for a new one (it gets one from its first line). */
  name: string;
  description: string;
  kind: MemoryKind;
  text: string;
}

const folderName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** A new note's name, from what it says; never one that is taken, which would replace that note. */
export function noteName(description: string, taken: readonly string[]): string {
  const base =
    description
      .toLowerCase()
      .replace(/[^\p{L}\p{N}]+/gu, '-')
      .split('-')
      .filter(Boolean)
      .slice(0, 6)
      .join('-')
      .slice(0, 50)
      .replace(/-+$/, '') || 'note';
  let name = base;
  for (let i = 2; taken.includes(name); i++) name = `${base}-${i}`;
  return name;
}

export function MemorySection() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  const [notes, setNotes] = useState<MemoryNote[] | null | undefined>(undefined);
  const [draft, setDraft] = useState<Draft | null>(null);
  const load = useCallback(async () => {
    try {
      setNotes((await listMemories())?.notes ?? null);
    } catch {
      setNotes(null);
    }
  }, []);
  useEffect(() => void load(), [load]);

  const projects = useMemo(() => {
    const by = new Map<string, MemoryNote[]>();
    for (const n of notes ?? []) if (n.project) by.set(n.project, [...(by.get(n.project) ?? []), n]);
    return [...by].sort(([a], [b]) => folderName(a).localeCompare(folderName(b)));
  }, [notes]);

  if (notes === null) {
    return (
      <SettingsCard>
        <Unsupported>The running daemon has no memory yet. Restart it after updating codado.</Unsupported>
      </SettingsCard>
    );
  }
  const mine = (notes ?? []).filter((n) => !n.project);
  const enabled = config?.memory?.enabled ?? true;
  const edit = (n: MemoryNote) => setDraft({ project: n.project ?? null, name: n.name, description: n.description, kind: n.kind, text: n.text });
  return (
    <>
      <SettingsCard id="memory">
        <SetRow
          row="memory-enabled"
          label="Memory"
          help="Sessions save notes as they work, without asking, and start with the list of earlier ones. Passwords and keys are refused. Off: nothing is saved or read, and the notes below stay."
        >
          <Switch label="Memory" checked={enabled} disabled={!canWrite} onChange={(v) => void saveSetting('memory', () => updateConfig({ memory: { enabled: v } }))} />
        </SetRow>
        <SetRow row="memory-add" label="Add a note" help="Something every session should know, in any project.">
          <Button size="sm" onClick={() => setDraft({ project: null, name: '', description: '', kind: 'preference', text: '' })}>
            <Plus size={14} aria-hidden />
            Add a note
          </Button>
        </SetRow>
      </SettingsCard>
      {notes ? (
        <>
          <SettingsCard id="memory-user" title="About you" description="Seen by sessions in every project.">
            <Notes notes={mine} onEdit={edit} empty="Nothing yet. When you correct codado or say how you like things, it writes it down here." />
          </SettingsCard>
          {projects.map(([project, list], i) => (
            <SettingsCard key={project} id={`memory-project-${i}`} title={folderName(project)} description={project}>
              <Notes notes={list} onEdit={edit} empty="" />
            </SettingsCard>
          ))}
        </>
      ) : null}
      {draft ? <NoteDialog draft={draft} taken={(notes ?? []).filter((n) => (n.project ?? null) === draft.project).map((n) => n.name)} onClose={() => setDraft(null)} onChanged={load} /> : null}
    </>
  );
}

function Notes({ notes, empty, onEdit }: { notes: MemoryNote[]; empty: string; onEdit: (n: MemoryNote) => void }) {
  if (!notes.length) return <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">{empty}</p>;
  return (
    <ul className="m-0 flex list-none flex-col p-0">
      {notes.map((n) => (
        <li key={n.name} className="border-t border-border-subtle">
          <button
            type="button"
            onClick={() => onEdit(n)}
            className="flex w-full cursor-pointer items-center gap-3 border-0 bg-transparent px-4 py-2.5 text-left hover:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
          >
            <span className="min-w-0 flex-1">
              <b className="block text-sm font-semibold break-words text-fg">{n.description}</b>
              {n.text && n.text !== n.description ? <span className="mt-px line-clamp-2 block text-xs break-words text-fg-3">{n.text}</span> : null}
            </span>
            <Tag tone="outline">{KIND_LABEL[n.kind]}</Tag>
          </button>
        </li>
      ))}
    </ul>
  );
}

function NoteDialog({ draft, taken, onClose, onChanged }: { draft: Draft; taken: string[]; onClose: () => void; onChanged: () => Promise<void> }) {
  const [note, setNote] = useState(draft);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const fresh = !draft.name;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const description = note.description.trim();
    if (!description || busy) return;
    setBusy(true);
    const saved = await saveSetting('the note', () => saveMemory({ ...note, description, text: note.text.trim() || description, name: note.name || noteName(description, taken) }), setError);
    setBusy(false);
    if (!saved) return;
    await onChanged();
    onClose();
  };
  const remove = async () => {
    if ((await saveSetting('the note', async () => (await deleteMemory(draft.project, draft.name), true), setError)) === null) return;
    await onChanged();
    onClose();
  };
  return (
    <>
      <Modal open onOpenChange={(open) => !open && onClose()} title={fresh ? 'Add a note' : 'Edit note'} className="top-[12vh] left-1/2 w-130 max-w-[calc(100vw-32px)] -translate-x-1/2 pb-4">
        <form onSubmit={(e) => void submit(e)} className="flex flex-col gap-3 px-4 pt-1">
          <p className="m-0 text-xs text-fg-3">{draft.project ? `About ${folderName(draft.project)}` : 'About you, in every project'}</p>
          <div className="flex flex-col gap-1 text-xs font-medium text-fg-2">
            <span aria-hidden>In one line</span>
            <Input autoFocus aria-label="In one line" value={note.description} maxLength={200} placeholder="Always ask before deploying" onChange={(e) => setNote({ ...note, description: e.target.value })} />
          </div>
          <label className="flex flex-col gap-1 text-xs font-medium text-fg-2">
            Details (why, and when it applies)
            <textarea
              value={note.text}
              rows={7}
              maxLength={6000}
              onChange={(e) => setNote({ ...note, text: e.target.value })}
              className="w-full resize-y rounded-md border border-border bg-canvas px-2.5 py-2 text-sm leading-normal font-normal text-fg focus-visible:outline-2 focus-visible:outline-focus"
            />
          </label>
          <Segmented label="Kind" items={[...KINDS]} value={note.kind} onChange={(kind) => setNote({ ...note, kind })} />
          {error ? (
            <p role="alert" className="m-0 text-xs text-danger">
              {error}
            </p>
          ) : null}
          <div className="mt-1 flex items-center gap-2">
            {fresh ? null : (
              <Button variant="danger" onClick={() => setConfirm(true)}>
                Delete
              </Button>
            )}
            <span className="flex-1" />
            <Button onClick={onClose}>Cancel</Button>
            <Button type="submit" variant="primary" disabled={!note.description.trim() || busy}>
              Save
            </Button>
          </div>
        </form>
      </Modal>
      <ConfirmDialog open={confirm} onOpenChange={setConfirm} title="Delete this note?" body="Sessions no longer see it. This cannot be undone." confirmLabel="Delete note" destructive onConfirm={() => void remove()} />
    </>
  );
}
