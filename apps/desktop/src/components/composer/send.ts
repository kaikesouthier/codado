/**
 * Sending from a composer (lane "ui"). The data lane's `sendComposer` waits for the composer's
 * uploads, sends the text with the uploaded attachments and clears the chips only when the send
 * succeeded; while the daemon is unreachable the message waits in the client's outbox and shows in
 * the queued tab as "offline" (DESIGN.md §6.23).
 */
import { attachmentDrafts, createSession, sendComposer, setAgentOptions } from '@/lib/api';
import type { Delivery, Effort, ModelRef, PermissionMode, PermissionRequest, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue } from '@/lib/uiState';
import { store } from '@/lib/store/store';
import { openSession } from '../app/route';
import { pushToast } from '../app/toastStore';
import { homeAgentModels } from '../models/agentModels';
import { HOME_COMPOSER } from './target';

export const draftKey = (composerKey: string) => `draft:${composerKey}`;

/**
 * The session's request that the composer and its keys act on: the oldest pending one (Enter in an
 * empty composer goes to the oldest in-session card, permissionKeys `primaryTarget`). The composer
 * and the hint row both read it, so the hints never show approval keys while Enter answers a
 * question, or the reverse.
 */
export function activeRequest(perms: readonly PermissionRequest[]): PermissionRequest | null {
  let best: PermissionRequest | null = null;
  for (const r of perms) if (!best || r.created_at < best.created_at) best = r;
  return best;
}

/**
 * The question (`ask_user`) the composer answers: the session's active request when it is one,
 * else null (an older approval comes first; its keys are the live ones until it is settled).
 */
export function pendingQuestion(perms: readonly PermissionRequest[]): PermissionRequest | null {
  const r = activeRequest(perms);
  return r?.tool === 'ask_user' ? r : null;
}

/** Tells what of an attached resource did not fit (the message itself says it too). */
export function showNotes(notes: readonly string[] | undefined): void {
  if (notes?.length) pushToast({ kind: 'info', title: 'Not everything is attached', body: notes.join('\n'), ttl: 10_000 });
}

/** Send the draft of a session composer. Clears the text first (restored on failure). */
export async function sendFromComposer(sessionId: SessionId, text: string, delivery: Delivery, keepTools = false): Promise<void> {
  setUiValue(draftKey(sessionId), '');
  try {
    showNotes((await sendComposer(sessionId, text, { delivery, keepTools })).notes);
  } catch (e) {
    const cur = getUiValue<string>(draftKey(sessionId), '');
    setUiValue(draftKey(sessionId), cur ? `${text}\n\n${cur}` : text);
    throw e;
  }
}

export interface NewSessionRequest {
  cwd: string;
  model: ModelRef | null;
  effort: Effort;
  mode: PermissionMode;
  text: string;
}

/** Home: create the session (it opens), then send the first message with the Home chips. */
export async function startSession(req: NewSessionRequest): Promise<SessionId> {
  const s = await createSession({ cwd: req.cwd, model: req.model ?? undefined, effort: req.effort, permissionMode: req.mode });
  const agentModels = homeAgentModels(store.config);
  // Before the first message, so the first turn knows them. Without them the chat still works.
  if (agentModels) await setAgentOptions(s.id, { models: agentModels }).catch((e: unknown) => console.warn('[codado] set the models for agents failed', e));
  // Leave Home: `createSession` makes the session active, but a Home reached through "New session"
  // (route 'home') would otherwise stay on screen while the turn runs out of sight.
  openSession(s.id);
  setUiValue(draftKey(HOME_COMPOSER), '');
  try {
    showNotes((await sendComposer(s.id, req.text, { draftKey: HOME_COMPOSER })).notes);
  } catch (e) {
    // The session exists and is open: keep the text and its chips in its own composer so nothing is lost.
    setUiValue(draftKey(s.id), req.text);
    attachmentDrafts.move(HOME_COMPOSER, s.id);
    throw e;
  }
  return s.id;
}
