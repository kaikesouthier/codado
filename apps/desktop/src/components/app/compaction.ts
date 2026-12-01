/**
 * Starting a compaction from any surface (composer `/compact`, inspector, palette). The progress
 * lives in the store per session (`useCompacting`), so every surface of that session shows it and
 * a second request joins the first. The daemon announces the result itself (a `notice`: inline in
 * the session, or a toast for a session that is not on screen), so success adds no toast here;
 * failures do, once. Lane "ui".
 */
import { compactSession, COMPACT_TIMEOUT_MS } from '@/lib/api';
import { formatDuration } from '@/lib/format';
import type { SessionId } from '@/lib/protocol/types';
import { pushToast } from './toastStore';

/** What a failed compaction says (a timeout or a drop may still finish on the daemon). */
export function compactErrorText(e: unknown): string {
  const code = typeof e === 'object' && e && 'code' in e ? String((e as { code: unknown }).code) : '';
  if (code === 'timeout') return `No answer from the daemon after ${formatDuration(COMPACT_TIMEOUT_MS)}. It may still finish; its notice then appears in the session.`;
  if (code === 'connection_lost') return 'The daemon connection dropped during the compaction. It may still finish; its notice then appears in the session.';
  return e instanceof Error ? e.message : String(e);
}

export function startCompaction(sid: SessionId, focus?: string | null): void {
  void compactSession(sid, focus).then(
    (r) => {
      if (r === null) pushToast({ kind: 'info', key: `compact:${sid}`, title: 'Compaction is not available', body: 'This daemon does not support /compact yet.', ttl: 4000 });
    },
    (e: unknown) => pushToast({ kind: 'error', key: `compact:${sid}`, sessionId: sid, title: "Couldn't compact the session", body: compactErrorText(e), ttl: 8000 }),
  );
}
