import { useMemo, useRef } from 'react';
import { useSessionList, useSessions, useWorkspaceInfo } from '@/lib/api';
import { baseName } from '@/lib/format';
import { setUiValue } from '@/lib/uiState';
import { Kbd } from '../common';
import { useStageWidthVar } from '../app/layout';
import { Composer, focusComposer } from '../composer/Composer';
import { draftKey } from '../composer/send';
import { HOME_COMPOSER, useComposerTarget } from '../composer/target';
import { useAwaySince } from './away';
import { ConnectModel, useNeedsProvider } from './ConnectModel';
import { Greeting } from './Greeting';
import { ProjectCards, recentProjects } from './ProjectCards';
import { RecentSessions } from './RecentSessions';
import { SinceYouLeft } from './SinceYouLeft';
import { Suggestions, suggestionsFor } from './Suggestions';

const HINTS: Array<[string, string]> = [
  ['Enter', 'send'],
  ['Shift+Enter', 'new line'],
  ['@', 'mention a file'],
  ['/', 'commands'],
];

/**
 * Home / empty state (DESIGN.md §6.20), shown for "New session" and on launch with nothing open:
 * since-you-left digest · serif greeting · on the first start, "connect a model" · Start in (project cards) · large composer (creates the
 * session on send) · one row of suggestions · the latest sessions of the project. The
 * column is centered from --stage-w exactly like the transcript.
 */
export function HomeView() {
  const ref = useRef<HTMLElement>(null);
  useStageWidthVar(ref);
  const target = useComposerTarget(null);
  const sessions = useSessions();
  const groups = useSessionList({});
  const away = useAwaySince();
  const needsProvider = useNeedsProvider();
  const cwd = target.cwd;
  const ws = useWorkspaceInfo(cwd);
  const projects = useMemo(() => recentProjects(sessions, cwd && !sessions.some((s) => s.cwd === cwd) ? cwd : null), [sessions, cwd]);
  const recent = useMemo(
    () =>
      groups
        .flatMap((g) => g.rows)
        .filter((r) => !cwd || r.session.cwd === cwd)
        .sort((a, b) => b.session.updated_at - a.session.updated_at)
        .slice(0, 3),
    [groups, cwd],
  );
  const suggestions = useMemo(() => suggestionsFor(ws, cwd ? baseName(cwd) : null), [ws, cwd]);

  return (
    <section ref={ref} aria-label="New session" className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto bg-canvas">
      <div className="col pt-8 pb-12">
        {away !== null ? <SinceYouLeft since={away} /> : null}
        <Greeting />
        {needsProvider ? <ConnectModel /> : null}
        <ProjectCards projects={projects} selected={cwd} />
        <Composer sessionId={null} variant="home" />
        <div className="flex h-7 items-center gap-4 overflow-hidden px-4 pt-2 text-2xs whitespace-nowrap text-fg-3">
          {HINTS.map(([k, label]) => (
            <span key={label} className="flex items-center gap-1.25">
              <Kbd keys={k} size="sm" />
              {label}
            </span>
          ))}
          <span className="flex-1" />
          <span>Drop files or paste images anywhere</span>
        </div>
        <Suggestions
          items={suggestions}
          onPick={(s) => {
            setUiValue(draftKey(HOME_COMPOSER), s.prompt);
            requestAnimationFrame(() => {
              focusComposer('home');
              const ta = document.querySelector<HTMLTextAreaElement>('[data-focus-zone="home-composer"] textarea');
              ta?.setSelectionRange(s.prompt.length, s.prompt.length);
            });
          }}
        />
        <RecentSessions rows={recent} cwd={cwd} />
      </div>
    </section>
  );
}
