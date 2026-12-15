/**
 * Rewinding the files the agent changed (docs/CHECKPOINTS_PLAN.md): which dialog is open, the
 * actions that open it (stopping a running turn first, like "Rewind to here"), and the notice after
 * applying (with Undo). The dialog itself is FileRewindDialog. Lane "transcript".
 */
import { useSyncExternalStore } from 'react';
import { getSessionMeta, type FileRewindTarget } from '@/lib/api';
import { relativeToCwd } from '@/lib/format';
import type { FileRewindRecord, MessageId, RewindFile, RewindFilesResult, SessionId } from '@/lib/protocol/types';
import type { TagTone } from '../common';
import { pushToast } from '../app/toastStore';
import { fillComposer, stopIfRunning } from './messageActions';

// ---- which dialog is open --------------------------------------------------------------------

export interface FileRewindRequest {
  sessionId: SessionId;
  target: FileRewindTarget;
  /** Also "Rewind to here": the message and everything after it leave the context. */
  conversation: boolean;
  allowSummaryReset: boolean;
  /** A new dialog per request (fresh preview and choices). */
  key: number;
}

let current: FileRewindRequest | null = null;
let seq = 0;
const listeners = new Set<() => void>();

function emit(): void {
  listeners.forEach((l) => l());
}

export function openFileRewind(sessionId: SessionId, target: FileRewindTarget, opts: { conversation?: boolean; allowSummaryReset?: boolean } = {}): void {
  current = { sessionId, target, conversation: !!opts.conversation && target.messageId !== undefined, allowSummaryReset: !!opts.allowSummaryReset, key: ++seq };
  emit();
}

/** Closes the dialog; with `key`, only that request's (an answer that comes late leaves a newer one open). */
export function closeFileRewind(key?: number): void {
  if (!current || (key !== undefined && current.key !== key)) return;
  current = null;
  emit();
}

export function useFileRewindRequest(): FileRewindRequest | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => current,
    () => current,
  );
}

function failed(title: string, e: unknown): void {
  pushToast({ kind: 'error', title, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
}

/** The message menu's entries: a running turn stops first (its queue goes back to the composer), then the preview opens. */
export async function startFileRewind(sid: SessionId, target: FileRewindTarget, opts: { conversation?: boolean; allowSummaryReset?: boolean } = {}): Promise<void> {
  try {
    await stopIfRunning(sid);
    openFileRewind(sid, target, opts);
  } catch (e) {
    failed("Couldn't stop the session", e);
  }
}

// ---- reading a preview -----------------------------------------------------------------------

/** What applying can do to a file: `ready` (on unless skipped), `conflict` (off unless overwritten), or nothing. */
export function fileChoice(f: RewindFile): 'ready' | 'conflict' | null {
  // An action or state a newer daemon added means nothing to do here.
  if (f.action !== 'restore' && f.action !== 'delete') return null;
  return f.state === 'ready' ? 'ready' : f.state === 'conflict' ? 'conflict' : null;
}

/** The short plain-language label of a file's state. */
export function fileNote(f: RewindFile): { label: string; tone: TagTone } {
  switch (f.state) {
    case 'ready':
      if (f.action === 'delete') return { label: 'will be deleted', tone: 'danger' };
      if (f.action === 'restore') return { label: 'will be restored', tone: 'accent' };
      return { label: 'nothing to do', tone: 'neutral' };
    case 'conflict':
      return { label: "changed since the agent's edit", tone: 'warn' };
    case 'unchanged':
      return { label: 'already as it was', tone: 'neutral' };
    case 'unavailable':
      return { label: "can't be rewound", tone: 'neutral' };
    default:
      return { label: 'nothing to do', tone: 'neutral' };
  }
}

const STATE_ORDER: Record<RewindFile['state'], number> = { ready: 0, conflict: 1, unchanged: 2, unavailable: 3, unknown: 4 };

/** Files to act on first, then the ones left as they are; the daemon's order within a state. */
export function sortedFiles(files: readonly RewindFile[]): RewindFile[] {
  return files.map((f, i) => ({ f, i })).sort((a, b) => STATE_ORDER[a.f.state] - STATE_ORDER[b.f.state] || a.i - b.i).map((x) => x.f);
}

/** What `rewind_files` gets for the user's choices: unchecked ready files are skipped, conflicts set to Overwrite are overwritten. */
export function choicesFor(files: readonly RewindFile[], unchecked: ReadonlySet<string>, overwrite: ReadonlySet<string>): { skip: string[]; overwrite: string[]; count: number } {
  const out = { skip: [] as string[], overwrite: [] as string[], count: 0 };
  for (const f of files) {
    const c = fileChoice(f);
    if (c === 'ready') {
      if (unchecked.has(f.path)) out.skip.push(f.path);
      else out.count++;
    } else if (c === 'conflict' && overwrite.has(f.path)) {
      out.overwrite.push(f.path);
      out.count++;
    }
  }
  return out;
}

export const plural = (n: number, one: string, many = `${one}s`): string => `${n.toLocaleString('en-US')} ${n === 1 ? one : many}`;

// ---- the undo entry --------------------------------------------------------------------------

/** The latest rewind back to before this message that is not undone yet (offers "Undo file rewind"). */
export function undoableRewind(records: readonly FileRewindRecord[], mid: MessageId): FileRewindRecord | null {
  return records.find((r) => r.message_id === mid && !r.undoes && r.undone_at == null) ?? null;
}

// ---- after applying --------------------------------------------------------------------------

export interface RewindReport {
  kind: 'info' | 'error';
  title: string;
  body: string;
}

/** The notice after a rewind: what changed, what was kept, and which files failed (with why). */
export function rewindReport(r: RewindFilesResult, opts: { undo: boolean; conversation: boolean; display(path: string): string }): RewindReport {
  const changed = r.restored.length + r.deleted.length;
  const counts = [r.restored.length ? `${r.restored.length} restored` : '', r.deleted.length ? `${r.deleted.length} deleted` : '', r.kept.length ? `${r.kept.length} kept as they are` : '']
    .filter(Boolean)
    .join(' · ');
  const failures = r.failed.map((f) => `${opts.display(f.path)} (${f.error})`).join(', ');
  const body = [counts, r.failed.length ? `Couldn't change ${failures}` : ''].filter(Boolean).join('. ');
  if (r.failed.length) return { kind: 'error', title: changed ? "Some files couldn't be rewound" : "Couldn't rewind the files", body };
  const title = opts.undo ? 'File rewind undone' : opts.conversation ? (changed ? 'Conversation and files rewound' : 'Conversation rewound') : changed ? 'Files rewound' : 'No file changed';
  return { kind: 'info', title, body: body || (opts.conversation ? 'No file needed a change.' : '') };
}

/** Shows the notice (Undo opens the undo's preview) and, with the conversation, puts the message back in the composer. */
export function reportRewind(sid: SessionId, r: RewindFilesResult, opts: { undo: boolean; conversation: boolean; displayOf?: ReadonlyMap<string, string> }): void {
  if (opts.conversation && r.discarded?.draft) fillComposer(sid, r.discarded.draft);
  const cwd = getSessionMeta(sid)?.cwd ?? '';
  const display = (p: string) => opts.displayOf?.get(p) ?? (cwd ? relativeToCwd(p, cwd) : p);
  const report = rewindReport(r, { ...opts, display });
  const rewindId = r.rewind_id;
  pushToast({
    kind: report.kind,
    key: `file-rewind:${sid}`,
    sessionId: sid,
    title: report.title,
    body: report.body || undefined,
    // The preview of the undo; nothing changes until it is applied (a running session refuses then).
    actions: rewindId ? [{ label: 'Undo', onClick: () => openFileRewind(sid, { rewindId }) }] : undefined,
    // Undo stays in the message menu after the notice goes; failures stay until dismissed.
    ttl: report.kind === 'error' ? undefined : 12_000,
  });
}
