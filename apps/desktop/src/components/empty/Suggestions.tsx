import { Bug, Compass, FlaskConical, GitBranch, GitCompare, Info, RefreshCw, type LucideIcon } from 'lucide-react';
import type { WorkspaceInfo } from '@/lib/protocol/types';

export interface Suggestion {
  id: string;
  icon: LucideIcon;
  title: string;
  description: string;
  /** What the composer gets when picked. */
  prompt: string;
  /** "from git status", "from CI"… (concrete suggestions only). */
  source?: string;
}

/** 2 × 2 suggestions (DESIGN.md §6.20): concrete ones from git status first, then generic ones. Pure. */
export function suggestionsFor(ws: WorkspaceInfo | null, project: string | null): Suggestion[] {
  const out: Suggestion[] = [];
  if (ws?.is_git && ws.branch && ws.dirty_count > 0 && !/^(main|master|trunk|develop)$/.test(ws.branch)) {
    out.push({
      id: 'finish',
      icon: GitBranch,
      title: `Finish ${ws.branch}`,
      description: `${ws.dirty_count} uncommitted ${ws.dirty_count === 1 ? 'file' : 'files'}. Review, run the tests and write the commit message.`,
      prompt: `Finish the work on ${ws.branch}: review the ${ws.dirty_count} uncommitted ${ws.dirty_count === 1 ? 'file' : 'files'}, run the tests, fix what fails and write the commit message.`,
      source: 'from git status',
    });
  }
  if (ws?.is_git && ws.behind > 0) {
    out.push({
      id: 'behind',
      icon: RefreshCw,
      title: 'Catch up with the remote',
      description: `${ws.branch ?? 'This branch'} is ${ws.behind} ${ws.behind === 1 ? 'commit' : 'commits'} behind. Summarize what changed upstream and whether it affects my work.`,
      prompt: `This branch is ${ws.behind} commits behind its remote. Summarize what changed upstream and tell me whether it conflicts with my local work.`,
      source: 'from git status',
    });
  }
  if (ws?.is_git && ws.dirty_count > 0) {
    out.push({ id: 'review', icon: GitCompare, title: 'Review my changes', description: 'Read the uncommitted diff and flag anything risky before I commit.', prompt: 'Read the uncommitted diff and flag anything risky before I commit.' });
  }
  out.push(
    { id: 'explain', icon: Compass, title: 'Explain how something works', description: `Walk me through the architecture of ${project ?? 'this project'} and where to start reading.`, prompt: `Walk me through the architecture of ${project ?? 'this project'}: the main modules, how they talk to each other, and where to start reading.` },
    { id: 'tests', icon: FlaskConical, title: 'Run the tests and fix failures', description: 'Find the test command, run it, and fix whatever fails.', prompt: 'Find how this project runs its tests, run them, and fix whatever fails. Explain each fix.' },
    { id: 'bug', icon: Bug, title: 'Hunt down a bug', description: 'Describe the symptom; the agent reproduces it, finds the cause and proposes a fix.', prompt: 'I have a bug: ' },
  );
  return out.slice(0, 4);
}

/** Suggestions (2 × 2): picking one fills the composer (it never sends by itself). */
export function Suggestions({ items, onPick }: { items: readonly Suggestion[]; onPick(s: Suggestion): void }) {
  if (!items.length) return null;
  return (
    <div className="mt-6 grid grid-cols-2 gap-2">
      {items.map((s) => {
        const Icon = s.icon;
        return (
          <button
            key={s.id}
            type="button"
            onClick={() => onPick(s)}
            className="grid grid-cols-[32px_minmax(0,1fr)] items-start gap-3 rounded-lg border border-border-subtle p-3 text-left transition-colors duration-(--dur-fast) hover:border-border hover:bg-hover"
          >
            <span className="grid size-8 place-items-center rounded-md bg-sunken-2 text-fg-2">
              <Icon size={16} strokeWidth={1.75} aria-hidden />
            </span>
            <span className="min-w-0">
              <span className="block text-sm font-semibold text-fg">{s.title}</span>
              <span className="mt-0.5 block text-xs leading-[1.45] text-fg-3">{s.description}</span>
              {s.source ? (
                <span className="mt-1.25 flex items-center gap-1 text-2xs text-fg-3">
                  <Info size={11} strokeWidth={1.75} aria-hidden />
                  {s.source}
                </span>
              ) : null}
            </span>
          </button>
        );
      })}
    </div>
  );
}
