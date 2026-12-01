import { X } from 'lucide-react';
import { useEffect, useRef, type ReactNode } from 'react';
import { useChangedFiles, useJobs } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { useUiValue } from '@/lib/uiState';
import { IconButton, Segmented, cx } from '../common';
import { closeInspectorSheet } from '../app/layout';
import { INSPECTOR_TAB_KEY, type InspectorTab } from '../app/route';
import { AllowRulesSection } from './AllowRulesSection';
import { ChangedFilesSection, FilesTab } from './ChangedFilesSection';
import { ContextSection } from './ContextSection';
import { JobsSection, JobsTab } from './JobsSection';
import { PlanSection } from './PlanSection';
import { WatchSection } from './WatchSection';

export interface InspectorProps {
  sessionId: SessionId;
  /** `docked` (≥ 1360, toggled on) or `sheet` (overlay from the right below 1360; Esc / outside click closes). */
  mode?: 'docked' | 'sheet';
}

/**
 * Inspector (DESIGN.md §6.16): 304 px, --bg-app, tabs Overview · Files N · Jobs N. Overview =
 * context breakdown, plan, watch, changed files, background jobs, allow rules. It follows the focused pane.
 */
export function Inspector({ sessionId, mode = 'docked' }: InspectorProps) {
  const [tab, setTab] = useUiValue<InspectorTab>(INSPECTOR_TAB_KEY, 'overview');
  const files = useChangedFiles(sessionId);
  const jobs = useJobs(sessionId);
  const ref = useRef<HTMLElement>(null);
  const sheet = mode === 'sheet';

  useEffect(() => {
    if (!sheet) return;
    // Non-modal sheet (no scrim, no trap), but focus that was inside it returns to where it came
    // from when it closes, instead of falling to <body>.
    const restore = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const node = ref.current;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.defaultPrevented && !document.querySelector('[role="dialog"],[role="menu"]')) {
        e.preventDefault();
        closeInspectorSheet();
      }
    };
    const onDown = (e: PointerEvent) => {
      const t = e.target as Element | null;
      if (!ref.current || !t || ref.current.contains(t)) return;
      // The header's inspector toggle and portalled popovers handle themselves.
      if (t.closest('[aria-label="Inspector"],[data-radix-popper-content-wrapper],[role="dialog"]')) return;
      closeInspectorSheet();
    };
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown, true);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown, true);
      const a = document.activeElement;
      const lost = !a || a === document.body || (node?.contains(a) ?? false);
      if (lost && restore?.isConnected && !node?.contains(restore)) restore.focus({ preventScroll: true });
    };
  }, [sheet]);

  return (
    <aside
      ref={ref}
      aria-label="Session inspector"
      data-focus-zone="inspector"
      data-sheet={sheet ? 'inspector' : undefined}
      className={cx(
        'flex w-(--inspector-w) min-h-0 shrink-0 flex-col border-l border-border-subtle bg-app',
        sheet && 'ui-sheet absolute inset-y-0 right-0 z-(--z-sheet) shadow-pop',
      )}
    >
      <div className="flex shrink-0 items-center gap-1 border-b border-border-subtle px-3 py-2">
        <Segmented<InspectorTab>
          role="tabs"
          label="Inspector sections"
          value={tab}
          onChange={setTab}
          fill
          className="flex-1"
          items={[
            { value: 'overview', label: 'Overview' },
            { value: 'files', label: 'Files', count: files.length },
            { value: 'jobs', label: 'Jobs', count: jobs.filter((j) => j.status === 'running').length },
          ]}
        />
        {sheet ? (
          <IconButton label="Close inspector" shortcut="Esc" size={24} onClick={closeInspectorSheet}>
            <X size={14} strokeWidth={1.75} />
          </IconButton>
        ) : null}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-4 pb-6">
        {tab === 'overview' ? (
          <>
            <ContextSection sessionId={sessionId} />
            <PlanSection sessionId={sessionId} />
            <WatchSection sessionId={sessionId} />
            <ChangedFilesSection sessionId={sessionId} />
            <JobsSection sessionId={sessionId} />
            <AllowRulesSection sessionId={sessionId} />
          </>
        ) : tab === 'files' ? (
          <FilesTab sessionId={sessionId} />
        ) : (
          <JobsTab sessionId={sessionId} />
        )}
      </div>
    </aside>
  );
}

/** Section frame (reference `.insp-sec` / `.insp-h`): 12 px semibold heading, icon text-3, count right. */
export function InspectorSection({ icon, title, count, children, action }: { icon: ReactNode; title: string; count?: ReactNode; children: ReactNode; action?: ReactNode }) {
  return (
    <section className="ui-insp-sec">
      <h3 className="mb-3 flex items-center gap-2 text-xs font-semibold text-fg-2">
        <span className="flex text-fg-3" aria-hidden>
          {icon}
        </span>
        {title}
        {action}
        <span className="tnum ml-auto font-medium text-fg-3">{count}</span>
      </h3>
      {children}
    </section>
  );
}

/** Small "nothing here" text for the Files/Jobs tabs. */
export function InspectorEmpty({ children }: { children: ReactNode }) {
  return <p className="m-0 py-6 text-center text-xs text-fg-3">{children}</p>;
}
