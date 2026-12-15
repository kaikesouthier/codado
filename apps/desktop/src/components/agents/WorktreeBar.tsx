import { Check, FileDiff, GitBranch, GitMerge, Trash2, TriangleAlert } from 'lucide-react';
import { useEffect, useState } from 'react';
import { agentWorktreeDiff, resolveAgentWorktree, useAgent, useFeature } from '@/lib/api';
import { patchFiles, worktreeNote, worktreeStateLabel } from '@/lib/agents';
import type { AgentWorktree, AgentWorktreeDiff, ResolveWorktreeResult, SessionId, WorktreeAction } from '@/lib/protocol/types';
import { Button, ConfirmDialog, Modal, Spinner, Tag, cx, type TagTone } from '../common';
import { pushToast } from '../app/toastStore';
import { Diffstat } from '../transcript/tools/Diffstat';
import { DiffView } from '../transcript/tools/DiffView';
import { useAgentState } from './agentUi';

const TONE: Record<AgentWorktree['state'], TagTone> = {
  active: 'accent',
  merged: 'ok',
  kept: 'outline',
  discarded: 'dashed',
  unknown: 'neutral',
};

const DONE: Record<WorktreeAction, string> = { merge: 'Merged', keep: 'Kept', discard: 'Discarded' };

/**
 * The agent's git worktree (docs/AGENT_WORKTREES_PLAN.md), under the agent banner: its branch,
 * what became of it, whether it has the lead's uncommitted changes, and Changes / Merge / Keep /
 * Discard. Merge and Discard wait for the agent to finish; Discard asks first. A conflict or a
 * blocked merge is shown here with its files: nothing was changed.
 */
export function WorktreeBar({ sessionId }: { sessionId: SessionId }) {
  const agent = useAgent(sessionId);
  const { session, state } = useAgentState(sessionId);
  const supported = useFeature('resolve_agent_worktree') !== false;
  const [busy, setBusy] = useState<WorktreeAction | null>(null);
  const [result, setResult] = useState<ResolveWorktreeResult | { error: string } | null>(null);
  const [diffOpen, setDiffOpen] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const wt = agent?.worktree ?? null;
  // A result belongs to the worktree's state it changed: a new state from elsewhere clears it.
  useEffect(() => setResult(null), [wt?.state, sessionId]);
  if (!session || !wt) return null;
  const running = state === 'running' || state === 'needs_you';
  const open = wt.state === 'active' || wt.state === 'kept';
  const note = worktreeNote(wt);
  const resolve = async (action: WorktreeAction) => {
    setBusy(action);
    try {
      const r = await resolveAgentWorktree(sessionId, action);
      if (!r) return;
      setResult(r);
      if (r.outcome !== 'conflict' && r.outcome !== 'blocked' && r.outcome !== 'unknown') {
        pushToast({ kind: 'finished', title: `${DONE[action]}: ${wt.branch}`, body: r.message, sessionId, ttl: 5000 });
      }
    } catch (e) {
      setResult({ error: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(null);
    }
  };
  const waitTitle = running ? 'Wait for the agent to finish (or stop it) first' : undefined;
  return (
    <>
      <div
        role="region"
        aria-label={`Git worktree of this agent: branch ${wt.branch}, ${worktreeStateLabel(wt.state)}`}
        data-worktree-bar
        className="flex min-h-8.5 shrink-0 flex-wrap items-center gap-x-2 gap-y-1 border-b border-border-subtle bg-app py-1 pr-2 pl-6 text-xs text-fg-3"
      >
        <GitBranch size={14} strokeWidth={1.75} className="shrink-0" aria-hidden />
        <span className="min-w-0 truncate font-mono text-code-sm text-fg-2" title={wt.path}>
          {wt.branch}
        </span>
        <Tag tone={TONE[wt.state]}>{worktreeStateLabel(wt.state)}</Tag>
        {note ? (
          <span data-worktree-note className={cx('flex min-w-0 items-center gap-1', note.warn && 'text-warn')}>
            {note.warn ? <TriangleAlert size={12} strokeWidth={2} className="shrink-0" aria-hidden /> : null}
            <span className="min-w-0 truncate" title={note.text}>
              {note.text}
            </span>
          </span>
        ) : null}
        <span className="flex-1" />
        {supported && wt.state !== 'merged' && wt.state !== 'discarded' ? (
          <span className="flex shrink-0 items-center gap-1.5">
            <Button size="sm" variant="ghost" icon={<FileDiff size={12} />} onClick={() => setDiffOpen(true)}>
              Changes
            </Button>
            {open ? (
              <Button size="sm" variant="primary" icon={busy === 'merge' ? <Spinner size={12} decorative /> : <GitMerge size={12} />} disabled={running || !!busy} title={waitTitle} onClick={() => void resolve('merge')}>
                Merge
              </Button>
            ) : null}
            {wt.state === 'active' ? (
              <Button size="sm" icon={<Check size={12} />} disabled={!!busy} title="Keep the branch for later: deleting the agent then keeps it" onClick={() => void resolve('keep')}>
                Keep
              </Button>
            ) : null}
            {open ? (
              <Button size="sm" variant="danger" icon={<Trash2 size={12} />} disabled={running || !!busy} title={waitTitle} onClick={() => setConfirmDiscard(true)}>
                Discard
              </Button>
            ) : null}
          </span>
        ) : null}
      </div>
      {result ? <ResolveNote result={result} /> : null}
      {diffOpen ? <WorktreeDiffDialog sessionId={sessionId} branch={wt.branch} onClose={() => setDiffOpen(false)} /> : null}
      <ConfirmDialog
        open={confirmDiscard}
        onOpenChange={setConfirmDiscard}
        title="Discard the agent's work?"
        body={
          <>
            This deletes the worktree <span className="font-mono text-code-sm break-all">{wt.path}</span> and the branch{' '}
            <span className="font-mono text-code-sm">{wt.branch}</span>. The agent's changes are lost.
          </>
        }
        confirmLabel="Discard"
        destructive
        onConfirm={() => void resolve('discard')}
      />
    </>
  );
}

function ResolveNote({ result }: { result: ResolveWorktreeResult | { error: string } }) {
  if ('error' in result) {
    return (
      <div role="alert" data-worktree-result="error" className="shrink-0 border-b border-border-subtle bg-danger-soft px-6 py-1.5 text-xs text-danger">
        {result.error}
      </div>
    );
  }
  const problem = result.outcome === 'conflict' || result.outcome === 'blocked';
  return (
    <div
      role="status"
      data-worktree-result={result.outcome}
      className={cx('shrink-0 border-b border-border-subtle px-6 py-1.5 text-xs', problem ? 'bg-warn-soft text-warn' : 'bg-app text-fg-3')}
    >
      <span>{result.message}</span>
      {result.conflicts.length ? (
        <ul aria-label={result.outcome === 'conflict' ? 'Conflicting files' : 'Files in the way'} className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 font-mono text-code-sm">
          {result.conflicts.map((f) => (
            <li key={f}>{f}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

/** The agent's changes in its worktree: files, then each file's diff. */
export function WorktreeDiffDialog({ sessionId, branch, onClose }: { sessionId: SessionId; branch: string; onClose(): void }) {
  const [diff, setDiff] = useState<AgentWorktreeDiff | null | 'loading' | { error: string }>('loading');
  useEffect(() => {
    let live = true;
    agentWorktreeDiff(sessionId).then(
      (d) => live && setDiff(d),
      (e: unknown) => live && setDiff({ error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, [sessionId]);
  let body;
  if (diff === 'loading') {
    body = (
      <div className="flex items-center gap-2 px-4 py-6 text-sm text-fg-3">
        <Spinner size={14} decorative /> Reading the agent's changes…
      </div>
    );
  } else if (diff === null) {
    body = <div className="px-4 py-6 text-sm text-fg-3">This daemon cannot show worktree changes.</div>;
  } else if ('error' in diff) {
    body = (
      <div role="alert" className="px-4 py-6 text-sm text-danger">
        {diff.error}
      </div>
    );
  } else {
    const files = patchFiles(diff.patch);
    const added = diff.files.reduce((n, f) => n + f.additions, 0);
    const removed = diff.files.reduce((n, f) => n + f.deletions, 0);
    body = (
      <div className="flex min-h-0 flex-col gap-3 overflow-y-auto px-4 pb-4">
        <p data-diff-summary className="text-xs text-fg-3">
          {diff.files.length ? `${diff.files.length} file${diff.files.length === 1 ? '' : 's'} changed` : 'No changes'} · {diff.commits} commit{diff.commits === 1 ? '' : 's'}
          {diff.uncommitted ? ` · ${diff.uncommitted} uncommitted` : ''}
          {diff.files.length ? (
            <>
              {' '}
              · <Diffstat added={added} removed={removed} />
            </>
          ) : null}
        </p>
        {diff.files.length ? (
          <ul aria-label="Changed files" className="flex flex-col gap-0.5 font-mono text-code-sm">
            {diff.files.map((f) => (
              <li key={f.path} className="flex items-center gap-2">
                <span className="w-16 shrink-0 font-sans text-xs text-fg-3">{f.status}</span>
                <span className="min-w-0 flex-1 truncate text-fg-2">{f.path}</span>
                {f.binary ? <span className="text-xs text-fg-3">binary</span> : <Diffstat added={f.additions} removed={f.deletions} />}
              </li>
            ))}
          </ul>
        ) : null}
        {files.map((f) => (
          <section key={f.path} aria-label={`Diff of ${f.path}`} className="flex flex-col gap-1">
            <h3 className="font-mono text-code-sm font-semibold text-fg-2">{f.path}</h3>
            {f.binary ? <p className="text-xs text-fg-3">Binary file changed.</p> : <DiffView diff={f.diff} path={f.path} uiKey={`worktree:${sessionId}:${f.path}`} previewLines={60} />}
          </section>
        ))}
        {diff.truncated ? <p className="text-xs text-warn">The diff is long and was shortened; the full changes are on the branch.</p> : null}
      </div>
    );
  }
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`Changes on ${branch}`} className="top-[8vh] left-1/2 flex max-h-[84vh] w-[min(960px,calc(100vw-32px))] -translate-x-1/2 flex-col">
      <div className="flex min-h-0 flex-col pt-2">{body}</div>
    </Modal>
  );
}
