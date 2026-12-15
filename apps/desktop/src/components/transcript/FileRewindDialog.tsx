import { Bot, ChevronRight, SquareTerminal, TriangleAlert } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { previewFileRewind, rewindFiles } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import type { FileRewindPreview, RewindFile, SessionId } from '@/lib/protocol/types';
import { Button, Modal, Segmented, Spinner, Tag, cx } from '../common';
import { pushToast } from '../app/toastStore';
import { choicesFor, closeFileRewind, fileChoice, fileNote, plural, reportRewind, sortedFiles, useFileRewindRequest, type FileRewindRequest } from './fileRewind';
import { UNSUPPORTED } from './messageActions';
import { Diffstat } from './tools/Diffstat';
import { DiffView } from './tools/DiffView';

/** The file-rewind preview of the request that is open (one per app; see `openFileRewind`). */
export function FileRewindHost() {
  const req = useFileRewindRequest();
  return req ? <FileRewindDialog key={req.key} request={req} /> : null;
}

function failed(title: string, e: unknown): void {
  pushToast({ kind: 'error', title, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
}

/** "14 B now → 18 B after", "2 KB now → deleted": for files without a diff (binary, very large). */
export function sizesText(f: RewindFile): string {
  const now = f.size_now == null ? 'not there now' : `${formatBytes(f.size_now)} now`;
  const after = f.size_after == null ? (f.action === 'delete' ? 'deleted' : 'not there after') : `${formatBytes(f.size_after)} after`;
  return `${f.binary ? 'Binary file' : 'No diff to show'}: ${now} → ${after}.`;
}

/**
 * The preview of a file rewind (docs/CHECKPOINTS_PLAN.md): every file with its state, a diff each
 * (from what is on disk now to what the rewind writes), a checkbox per ready file and Keep /
 * Overwrite per conflict, the commands that are not covered; then Rewind. Nothing changes before
 * that. Lane "transcript".
 */
export function FileRewindDialog({ request }: { request: FileRewindRequest }) {
  const { sessionId, target, conversation, allowSummaryReset } = request;
  const undo = target.rewindId !== undefined;
  const [preview, setPreview] = useState<FileRewindPreview | null>(null);
  /** Ready files the user unchecked (`skip`). */
  const [unchecked, setUnchecked] = useState<ReadonlySet<string>>(() => new Set());
  /** Conflicts the user chose to overwrite. */
  const [overwrite, setOverwrite] = useState<ReadonlySet<string>>(() => new Set());
  const [opened, setOpened] = useState<ReadonlySet<string>>(() => new Set());
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    previewFileRewind(sessionId, target).then(
      (p) => {
        if (!live) return;
        if (p) return setPreview(p);
        pushToast({ kind: 'info', title: "Can't rewind files here", body: UNSUPPORTED, ttl: 6000 });
        closeFileRewind(request.key);
      },
      (e) => {
        if (!live) return;
        failed("Couldn't check the files", e);
        closeFileRewind(request.key);
      },
    );
    return () => {
      live = false;
    };
    // One preview per request (the dialog is keyed by it).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const files = useMemo(() => (preview ? sortedFiles(preview.files) : []), [preview]);
  const actionable = files.some((f) => fileChoice(f) !== null);
  const choices = choicesFor(files, unchecked, overwrite);
  const nothing = !!preview && !actionable && !conversation;

  const toggle = (set: ReadonlySet<string>, path: string, on: boolean): Set<string> => {
    const next = new Set(set);
    if (on) next.add(path);
    else next.delete(path);
    return next;
  };

  const apply = async () => {
    if (!preview || busy) return;
    setBusy(true);
    try {
      const r = await rewindFiles(sessionId, target, { skip: choices.skip, overwrite: choices.overwrite, conversation, allowSummaryReset });
      closeFileRewind(request.key);
      if (!r) return void pushToast({ kind: 'info', title: "Can't rewind files here", body: UNSUPPORTED, ttl: 6000 });
      reportRewind(sessionId, r, { undo, conversation, displayOf: new Map(preview.files.map((f) => [f.path, f.display])) });
    } catch (e) {
      // `invalid` (the session or an agent runs): the daemon's words; the choices stay for a retry.
      failed("Couldn't rewind the files", e);
      setBusy(false);
    }
  };

  const title = undo ? 'Undo file rewind' : conversation ? 'Rewind conversation and files' : 'Rewind files to here';
  const intro = undo
    ? 'The files that rewind changed go back to how they were just before it.'
    : conversation
      ? 'The files go back to how they were before this message, and the message and everything after it leave the context. The message comes back to the composer.'
      : 'The files the agent changed from this message on go back to how they were before it. The conversation stays.';
  const applyLabel = undo
    ? `Put back ${plural(choices.count, 'file')}`
    : conversation
      ? choices.count
        ? `Rewind conversation and ${plural(choices.count, 'file')}`
        : 'Rewind conversation'
      : `Rewind ${plural(choices.count, 'file')}`;

  return (
    <Modal
      open
      onOpenChange={(o) => !o && closeFileRewind()}
      title={title}
      className="top-[8vh] left-1/2 flex max-h-[84vh] w-[min(720px,calc(100vw-32px))] -translate-x-1/2 flex-col pb-4"
    >
      <p className="m-0 px-4 pt-1.5 text-xs leading-normal text-fg-3">{intro}</p>
      <div className="mt-3 min-h-0 flex-1 overflow-y-auto px-4" data-testid="file-rewind-body">
        {!preview ? (
          <div className="flex items-center gap-2 py-6 text-sm text-fg-3">
            <Spinner decorative />
            Checking the files…
          </div>
        ) : (
          <>
            {!files.length ? (
              <p className="m-0 py-4 text-sm text-fg-2">{undo ? 'That rewind changed no files.' : 'The agent changed no files from this message on.'}</p>
            ) : !actionable ? (
              <p className="m-0 pb-2 text-sm text-fg-2">
                {conversation ? 'No file needs a change: only the conversation goes back.' : "Nothing to rewind: every file is already as it was, or can't be rewound."}
              </p>
            ) : null}
            {preview.agents > 0 ? (
              <p className="m-0 flex items-center gap-1.5 pb-2 text-xs text-fg-3">
                <Bot size={13} strokeWidth={1.75} aria-hidden />
                Includes the changes of {plural(preview.agents, 'agent')}.
              </p>
            ) : null}
            {files.length ? (
              <ul aria-label="Files" className="m-0 list-none p-0">
                {files.map((f) => (
                  <FileRow
                    key={f.path}
                    file={f}
                    uiKey={`rewind:${request.key}`}
                    checked={!unchecked.has(f.path)}
                    onChecked={(on) => setUnchecked((s) => toggle(s, f.path, !on))}
                    overwrite={overwrite.has(f.path)}
                    onOverwrite={(on) => setOverwrite((s) => toggle(s, f.path, on))}
                    open={opened.has(f.path)}
                    onOpen={(on) => setOpened((s) => toggle(s, f.path, on))}
                  />
                ))}
              </ul>
            ) : null}
            {preview.truncated ? <p className="m-0 pt-2 text-xs text-fg-3">More files changed than are listed here; applying rewinds them too (conflicts among them are kept).</p> : null}
            {preview.command_count > 0 ? <Commands preview={preview} sessionId={sessionId} /> : null}
          </>
        )}
      </div>
      <div className="flex justify-end gap-2 px-4 pt-4">
        {nothing ? (
          <Button variant="primary" autoFocus onClick={() => closeFileRewind()}>
            Close
          </Button>
        ) : (
          <>
            <Button variant="ghost" onClick={() => closeFileRewind()}>
              Cancel
            </Button>
            <Button variant="primary" disabled={!preview || busy || (choices.count === 0 && !conversation)} onClick={() => void apply()}>
              {applyLabel}
            </Button>
          </>
        )}
      </div>
    </Modal>
  );
}

interface FileRowProps {
  file: RewindFile;
  uiKey: string;
  checked: boolean;
  onChecked(on: boolean): void;
  overwrite: boolean;
  onOverwrite(on: boolean): void;
  open: boolean;
  onOpen(on: boolean): void;
}

function FileRow({ file: f, uiKey, checked, onChecked, overwrite, onOverwrite, open, onOpen }: FileRowProps) {
  const choice = fileChoice(f);
  const note = fileNote(f);
  const off = (choice === 'ready' && !checked) || (choice === 'conflict' && !overwrite);
  const name = (
    <span className={cx('truncate font-mono text-code-sm', choice && !off ? 'text-fg' : 'text-fg-2')} title={f.path}>
      {f.display || f.path}
    </span>
  );
  return (
    <li className="border-b border-border-subtle py-2 last:border-b-0" data-state={f.state}>
      <div className="flex min-h-6 items-center gap-2">
        {choice === 'ready' ? (
          <input type="checkbox" className="size-3.5 shrink-0 accent-accent" checked={checked} onChange={(e) => onChecked(e.target.checked)} aria-label={`Rewind ${f.display}`} />
        ) : (
          <span className="w-3.5 shrink-0" aria-hidden />
        )}
        {choice ? (
          <button type="button" className="flex min-w-0 flex-1 items-center gap-1 text-left" aria-expanded={open} title={open ? 'Hide the changes' : 'Show the changes'} onClick={() => onOpen(!open)}>
            <ChevronRight size={12} strokeWidth={2} aria-hidden className={cx('shrink-0 text-fg-3 transition-transform duration-(--dur-fast)', open && 'rotate-90')} />
            {name}
          </button>
        ) : (
          <span className="flex min-w-0 flex-1 items-center pl-4">{name}</span>
        )}
        {choice && !f.binary && (f.added || f.removed) ? <Diffstat added={f.added} removed={f.removed} /> : null}
        <Tag tone={note.tone}>{note.label}</Tag>
      </div>
      {choice === 'conflict' ? (
        <div className="mt-1.5 pl-9.5">
          <Segmented<'keep' | 'overwrite'>
            label={`What to do with ${f.display}`}
            value={overwrite ? 'overwrite' : 'keep'}
            onChange={(v) => onOverwrite(v === 'overwrite')}
            items={[
              { value: 'keep', label: 'Keep my version' },
              { value: 'overwrite', label: 'Overwrite' },
            ]}
          />
        </div>
      ) : null}
      {choice && f.changed_between ? (
        <p className="m-0 mt-1 flex items-start gap-1.5 pl-9.5 text-xs text-warn">
          <TriangleAlert size={12} strokeWidth={2} aria-hidden className="mt-0.5 shrink-0" />
          Someone else also changed it between the agent's edits; rewinding undoes that too.
        </p>
      ) : null}
      {f.state === 'unavailable' || f.state === 'unknown' ? (f.reason ? <p className="m-0 mt-0.5 pl-9.5 text-xs text-fg-3">{f.reason}</p> : null) : null}
      {choice && open ? (
        <div className="mt-2 ml-9.5 overflow-hidden rounded-md border border-border-subtle">
          {f.diff && !f.binary ? <DiffView diff={f.diff} path={f.display} uiKey={`${uiKey}:${f.path}`} /> : <p className="m-0 px-3 py-2 text-xs text-fg-3">{sizesText(f)}</p>}
        </div>
      ) : null}
    </li>
  );
}

function Commands({ preview, sessionId }: { preview: FileRewindPreview; sessionId: SessionId }) {
  const more = preview.command_count - preview.commands.length;
  return (
    <div className="mt-3 rounded-md bg-sunken-2 px-3 py-2.5" data-testid="file-rewind-commands">
      <p className="m-0 flex items-start gap-1.5 text-xs text-fg-2">
        <SquareTerminal size={13} strokeWidth={1.75} aria-hidden className="mt-px shrink-0 text-fg-3" />
        {plural(preview.command_count, 'command')} ran in this range; files they changed are not rewound.
      </p>
      {preview.commands.length ? (
        <ul aria-label="Commands not rewound" className="m-0 mt-1.5 list-none space-y-0.5 p-0 pl-5">
          {preview.commands.map((c, i) => (
            <li key={i} className="flex min-w-0 items-center gap-2">
              <code className="truncate font-mono text-code-sm text-fg-2" title={c.command}>
                {c.command}
              </code>
              {c.session_id && c.session_id !== sessionId ? <Tag>agent</Tag> : null}
            </li>
          ))}
          {more > 0 ? <li className="text-xs text-fg-3">and {plural(more, 'more', 'more')}</li> : null}
        </ul>
      ) : null}
    </div>
  );
}
