import { Check, Folder, FolderOpen, GitBranch, Server } from 'lucide-react';
import { useWorkspaceInfo } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { baseName, sshHost } from '@/lib/format';
import type { WorkspaceInfo } from '@/lib/protocol/types';
import { setUiValue } from '@/lib/uiState';
import { Button, Tooltip, cx } from '../common';
import { HOME_CWD_KEY } from '../app/route';
import { SshChip, workspacePath } from '../header/Header';

/** Distinct workspaces, most recent first (Home's "Start in"). */
export function recentProjects(sessions: ReadonlyArray<{ cwd: string; updated_at: number }>, extra: string | null, limit = 3): string[] {
  const out: string[] = [];
  const sorted = [...sessions].sort((a, b) => b.updated_at - a.updated_at);
  if (extra) out.push(extra);
  for (const s of sorted) if (!out.includes(s.cwd)) out.push(s.cwd);
  // Keep the selected folder visible even when it is not among the most recent ones.
  return out.slice(0, limit);
}

/**
 * Start in (DESIGN.md §6.20): project cards (3 columns; name, path mono truncated from the left,
 * branch + dirty state "· 3 changed" in warn or "· clean" in ok, SSH chip for remote) + "Open
 * folder…" and "SSH host…". The dirty state shows only when the daemon actually counted it
 * (`dirty_known`: the folder is in `[git] trusted_dirs`); otherwise just the branch. The selected
 * card is accent-soft with a check.
 */
/**
 * "· 3 changed" (warn) / "· clean" (ok), or nothing when the daemon did not count changed files
 * (`dirty_known` false: the folder is not in `[git] trusted_dirs`, so `dirty_count` 0 means unknown).
 */
export function dirtyState(ws: Pick<WorkspaceInfo, 'dirty_count' | 'dirty_known'> | null | undefined): { text: string; tone: 'warn' | 'ok' } | null {
  if (!ws?.dirty_known) return null;
  return ws.dirty_count ? { text: `· ${ws.dirty_count} changed`, tone: 'warn' } : { text: '· clean', tone: 'ok' };
}

export function ProjectCards({ projects, selected }: { projects: readonly string[]; selected: string | null }) {
  const pick = async () => {
    const dir = await getBridge().pickFolder({ title: 'Start a session in…' });
    if (dir) setUiValue(HOME_CWD_KEY, dir);
  };
  return (
    <div>
      <div className="mb-2.5 flex items-center gap-2 text-xs text-fg-3">
        <span>Start in</span>
        <span className="flex-1" />
        <Button size="sm" variant="ghost" icon={<FolderOpen size={14} strokeWidth={1.75} aria-hidden />} onClick={() => void pick()}>
          Open folder…
        </Button>
        <Tooltip content="Remote workspaces arrive in a later version">
          <span>
            <Button size="sm" variant="ghost" disabled icon={<Server size={14} strokeWidth={1.75} aria-hidden />}>
              SSH host…
            </Button>
          </span>
        </Tooltip>
      </div>
      {projects.length ? (
        <div role="radiogroup" aria-label="Project" className="mb-4 grid grid-cols-3 gap-2">
          {projects.map((c) => (
            <ProjectCard key={c} cwd={c} selected={c === selected} />
          ))}
        </div>
      ) : (
        <button
          type="button"
          onClick={() => void pick()}
          className="mb-4 flex h-16 w-full items-center justify-center gap-2 rounded-lg border border-dashed border-border-strong text-sm text-fg-3 hover:bg-hover hover:text-fg-2"
        >
          <FolderOpen size={16} strokeWidth={1.75} aria-hidden />
          Choose a folder to work in
        </button>
      )}
    </div>
  );
}

function ProjectCard({ cwd, selected }: { cwd: string; selected: boolean }) {
  const ws = useWorkspaceInfo(cwd);
  const dirty = dirtyState(ws);
  const host = sshHost(cwd);
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={() => setUiValue(HOME_CWD_KEY, cwd)}
      title={cwd}
      className={cx(
        'relative grid min-w-0 gap-0.75 rounded-lg border px-3 py-2.5 text-left transition-colors duration-(--dur-fast)',
        selected ? 'border-accent-border bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent-border)]' : 'border-border-subtle bg-canvas hover:border-border hover:bg-hover',
      )}
    >
      <span className="flex min-w-0 items-center gap-2 text-sm font-semibold text-fg">
        {host ? <Server size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden /> : <Folder size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />}
        <span className="truncate">{baseName(cwd) || cwd}</span>
        {host ? <SshChip host={host} /> : null}
        {selected ? <Check size={14} strokeWidth={2} className="ml-auto shrink-0 text-accent-text" aria-hidden /> : null}
      </span>
      <span className="ui-ltrunc font-mono text-code-sm leading-[1.4] text-fg-3">
        <bdi>{workspacePath(cwd)}</bdi>
      </span>
      <span className="flex min-w-0 items-center gap-1.25 text-xs whitespace-nowrap text-fg-3">
        {ws?.branch ? (
          <>
            <GitBranch size={12} strokeWidth={1.75} className="shrink-0" aria-hidden />
            <code className="truncate text-code-sm text-fg-2">{ws.branch}</code>
            {dirty ? <span className={dirty.tone === 'warn' ? 'text-warn' : 'text-ok'}>{dirty.text}</span> : null}
          </>
        ) : ws && !ws.is_git ? (
          <span>not a git repository</span>
        ) : (
          <span>&nbsp;</span>
        )}
      </span>
    </button>
  );
}
