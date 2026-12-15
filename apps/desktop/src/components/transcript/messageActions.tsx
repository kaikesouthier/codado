/**
 * Forks, rewind and removing messages (docs/FORKS_PLAN.md), for every surface that offers them:
 * the message toolbar, the turn footer, `/fork`, `/rewind`, the palette and the sidebar. Failures
 * say so in a toast. Lane "transcript".
 */
import { useState, type ReactNode } from 'react';
import { abort, discardMessages, eraseMessages, forkSession, getMessages, getSessionMeta, loadSession, restoreAttachmentMetas, restoreMessages, sendMessage } from '@/lib/api';
import { isRunningStatus } from '@/lib/derive';
import { compactionFromMeta } from '@/lib/protocol/schemas';
import type { AttachmentId, Message, MessageDraft, MessageId, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { ConfirmDialog } from '../common/ConfirmDialog';
import { openSession } from '../app/route';
import { pushToast } from '../app/toastStore';

export const UNSUPPORTED = 'The running daemon does not support this yet. Restart it to update.';

function failed(title: string, e: unknown): void {
  pushToast({ kind: 'error', title, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
}

function focusMessageBox(): void {
  requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')?.focus());
}

/** Puts a message back into a session's composer, without overwriting what is being typed. */
export function fillComposer(sid: SessionId, draft: MessageDraft): void {
  const key = `draft:${sid}`;
  if (!getUiValue<string>(key, '').trim()) setUiValue(key, draft.text);
  restoreAttachmentMetas(sid, draft.attachments);
  focusMessageBox();
}

/** A running turn stops first, and what was queued goes back to the composer. */
export async function stopIfRunning(sid: SessionId): Promise<void> {
  const session = getSessionMeta(sid);
  if (!session || !isRunningStatus(session.status)) return;
  const returned = await abort(sid);
  const text = returned
    .map((q) => q.text.trim())
    .filter(Boolean)
    .join('\n\n');
  if (!text) return;
  const key = `draft:${sid}`;
  const current = getUiValue<string>(key, '');
  setUiValue(key, current.trim() ? `${current.trimEnd()}\n\n${text}` : text);
}

/** Fork at a message and open the fork; with `before`, the message waits in the fork's composer. */
export async function forkToComposer(sid: SessionId, mid: MessageId, position: 'before' | 'after'): Promise<void> {
  try {
    const r = await forkSession(sid, mid, position);
    if (!r) return void pushToast({ kind: 'info', title: "Can't fork here", body: UNSUPPORTED, ttl: 6000 });
    if (r.draft) fillComposer(r.session.id, r.draft);
    openSession(r.session.id);
    focusMessageBox();
  } catch (e) {
    failed("Couldn't fork", e);
  }
}

/** Fork at a message and send a different one there; this session stays as it is. */
export async function forkAndSend(sid: SessionId, mid: MessageId, text: string, attachments: readonly AttachmentId[]): Promise<boolean> {
  try {
    const r = await forkSession(sid, mid, 'before');
    if (!r) {
      pushToast({ kind: 'info', title: "Can't fork here", body: UNSUPPORTED, ttl: 6000 });
      return false;
    }
    openSession(r.session.id);
    await sendMessage(r.session.id, text, attachments);
    return true;
  } catch (e) {
    failed("Couldn't send it in a fork", e);
    return false;
  }
}

/** Fork the whole chat as it is now. */
export async function forkWholeSession(sid: SessionId): Promise<void> {
  try {
    await loadSession(sid);
    const last = [...getMessages(sid)].reverse().find((m) => !m.discarded && (m.role === 'user' || m.finish !== null));
    if (!last) return void pushToast({ kind: 'info', title: 'Nothing to fork yet', ttl: 2500 });
    await forkToComposer(sid, last.id, 'after');
  } catch (e) {
    failed("Couldn't fork", e);
  }
}

/** This message and everything after it leave the context; the text returns to the composer, or `send` goes out at once. */
export async function rewindTo(
  sid: SessionId,
  mid: MessageId,
  opts: { allowSummaryReset?: boolean; send?: { text: string; attachments: readonly AttachmentId[] } } = {},
): Promise<boolean> {
  try {
    await stopIfRunning(sid);
    const r = await discardMessages(sid, mid, 'from_here', !!opts.allowSummaryReset);
    if (!r) {
      pushToast({ kind: 'info', title: "Can't rewind here", body: UNSUPPORTED, ttl: 6000 });
      return false;
    }
    if (opts.send) await sendMessage(sid, opts.send.text, opts.send.attachments);
    else if (r.draft) fillComposer(sid, r.draft);
    return true;
  } catch (e) {
    failed("Couldn't rewind", e);
    return false;
  }
}

/** The last thing the user asked leaves the context and comes back to the composer (`/rewind`). */
export async function rewindLastTurn(sid: SessionId): Promise<void> {
  try {
    await loadSession(sid);
    const last = [...getMessages(sid)].reverse().find((m) => m.role === 'user' && m.origin === 'user' && !m.discarded);
    if (!last) return void pushToast({ kind: 'info', title: 'Nothing to rewind', ttl: 2500 });
    await rewindTo(sid, last.id, { allowSummaryReset: true });
  } catch (e) {
    failed("Couldn't rewind", e);
  }
}

/** The whole turn of a message leaves the context; the turns after it stay. */
export async function removeTurn(sid: SessionId, mid: MessageId, allowSummaryReset = false): Promise<void> {
  try {
    await stopIfRunning(sid);
    const r = await discardMessages(sid, mid, 'turn', allowSummaryReset);
    if (!r) pushToast({ kind: 'info', title: "Can't remove this", body: UNSUPPORTED, ttl: 6000 });
  } catch (e) {
    failed("Couldn't remove it from the context", e);
  }
}

/** The model's part of a turn leaves the context; the user's message stays (docs/FORKS_PLAN.md). */
export async function removeAnswer(sid: SessionId, mid: MessageId, allowSummaryReset = false): Promise<void> {
  try {
    await stopIfRunning(sid);
    const r = await discardMessages(sid, mid, 'answer', allowSummaryReset);
    if (!r) pushToast({ kind: 'info', title: "Can't remove this", body: UNSUPPORTED, ttl: 6000 });
  } catch (e) {
    failed("Couldn't remove the answer from the context", e);
  }
}

export async function restoreRemoved(sid: SessionId, mids: readonly MessageId[], allowSummaryReset = false): Promise<void> {
  try {
    await restoreMessages(sid, mids, allowSummaryReset);
  } catch (e) {
    failed("Couldn't restore it", e);
  }
}

export async function eraseRemoved(sid: SessionId, mids: readonly MessageId[]): Promise<void> {
  try {
    await eraseMessages(sid, mids);
  } catch (e) {
    failed("Couldn't delete it", e);
  }
}

/** Whether changing the message at `seq` would contradict the session's compaction summary. */
export function touchesSummary(sid: SessionId, seq: number): boolean {
  const c = compactionFromMeta(getSessionMeta(sid)?.meta);
  return !!c && seq < c.first_kept_seq;
}

/**
 * A change inside the summarized part of a chat needs the user's word first: the summary goes, and
 * the next send pays for a new one. `guard` runs at once when the summary is not touched.
 */
export function useSummaryGuard(sid: SessionId): { guard(seq: number, run: (allowSummaryReset: boolean) => void): void; dialog: ReactNode } {
  const [pending, setPending] = useState<((allow: boolean) => void) | null>(null);
  const guard = (seq: number, run: (allow: boolean) => void) => {
    if (touchesSummary(sid, seq)) setPending(() => run);
    else run(false);
  };
  const dialog = pending ? (
    <ConfirmDialog
      open
      onOpenChange={(open) => {
        if (!open) setPending(null);
      }}
      title="This part of the chat was summarized"
      body="To change it, the summary goes and the original messages become the context again. Your next message then writes a new summary, if they don't fit. Restoring later doesn't bring this summary back."
      confirmLabel="Continue"
      onConfirm={() => pending(true)}
    />
  ) : null;
  return { guard, dialog };
}

/** The files the given messages changed with `edit` and `write`. */
export function filesChangedIn(messages: readonly Message[]): string[] {
  const files = new Set<string>();
  for (const m of messages) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call' || p.state !== 'completed' || (p.name !== 'edit' && p.name !== 'write')) continue;
      try {
        const input = JSON.parse(p.input) as { path?: unknown; file_path?: unknown };
        const path = input.path ?? input.file_path;
        if (typeof path === 'string' && path.trim()) files.add(path.trim());
      } catch {
        /* an input cut off while streaming names no file */
      }
    }
  }
  return [...files];
}
