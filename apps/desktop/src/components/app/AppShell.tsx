import { useActiveSessionId, useAppSettings, useSplitSessionId } from '@/lib/api';
import { HomeView } from '../empty/HomeView';
import { Header } from '../header/Header';
import { Inspector } from '../inspector/Inspector';
import { SettingsNav } from '../settings/SettingsNav';
import { SettingsPage } from '../settings/SettingsPage';
import { Rail } from '../sidebar/Rail';
import { Sidebar } from '../sidebar/Sidebar';
import { StatusBar } from '../statusbar/StatusBar';
import { ConnectionBanner } from './ConnectionBanner';
import { ErrorBoundary } from './ErrorBoundary';
import { useBreakpoint, useInspectorVisible } from './layout';
import { useActivePane, useMainView } from './route';
import { SidebarOverlay } from './SidebarOverlay';
import { SplitView } from './SplitView';
import { WindowControls } from './WindowControls';

/** A header that failed to render: still a title bar (drag region + caption buttons). */
function FallbackHeader() {
  return (
    <header className="ui-header drag-region relative flex h-(--header-h) min-w-0 shrink-0 items-center gap-3 border-b border-border-subtle bg-canvas pl-6">
      <span className="min-w-0 flex-1 truncate text-md leading-5 font-medium text-fg-2">codado</span>
      <WindowControls />
    </header>
  );
}

/**
 * The frame (DESIGN.md §3.1): sidebar (264) or rail (56) | main (header 56 + body) | inspector
 * (304, docked ≥ 1360 when toggled on, overlay sheet below), status bar (24) across the bottom.
 * Settings replace the sidebar with the settings nav and the main area with the settings page.
 */
export function AppShell() {
  const settings = useAppSettings();
  const bp = useBreakpoint();
  const view = useMainView();
  const activeId = useActiveSessionId();
  const splitId = useSplitSessionId();
  const pane = useActivePane();
  const inspector = useInspectorVisible();
  const rail = settings.sidebarCollapsed || bp === 'narrow';
  const showSession = view === 'session' && activeId !== null;
  const focused = showSession ? (splitId && pane === 'split' ? splitId : activeId) : null;

  return (
    <div className="relative grid h-full grid-cols-[auto_minmax(0,1fr)] grid-rows-[minmax(0,1fr)_var(--statusbar-h)] bg-app text-fg">
      {view === 'settings' ? <SettingsNav /> : rail ? <Rail /> : <Sidebar />}
      {view !== 'settings' && rail && bp === 'narrow' ? <SidebarOverlay /> : null}
      <main className="flex min-h-0 min-w-0 flex-col bg-canvas">
        {view === 'settings' ? (
          <SettingsPage />
        ) : (
          <>
            <ErrorBoundary name="header" resetKey={focused} fallback={() => <FallbackHeader />}>
              <Header sessionId={focused} />
            </ErrorBoundary>
            <ConnectionBanner />
            <div className="relative flex min-h-0 flex-1">
              {showSession ? <SplitView main={activeId} split={splitId} /> : <HomeView />}
              {focused && inspector.docked ? <Inspector sessionId={focused} mode="docked" /> : null}
              {focused && inspector.sheet ? <Inspector sessionId={focused} mode="sheet" /> : null}
            </div>
          </>
        )}
      </main>
      <StatusBar />
    </div>
  );
}
