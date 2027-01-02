import { useActiveSessionId, useAppSettings, useSplitSessionId } from '@/lib/api';
import { BrowserPane } from '../browser/BrowserPane';
import { Button } from '../common';
import { toggleBrowserPane, useBrowserAutoOpen, useBrowserPaneOpen } from '../browser/paneState';
import { CanvasPane } from '../canvas/CanvasPane';
import { toggleCanvasPane, useCanvasAutoOpen, useCanvasPaneOpen } from '../canvas/canvasState';
import { HomeView } from '../empty/HomeView';
import { Header } from '../header/Header';
import { Inspector } from '../inspector/Inspector';
import { SettingsNav } from '../settings/SettingsNav';
import { SettingsPage } from '../settings/SettingsPage';
import { Rail } from '../sidebar/Rail';
import { Sidebar } from '../sidebar/Sidebar';
import { TerminalPanel } from '../terminal/TerminalPanel';
import { useTerminalPanelOpen } from '../terminal/terminalState';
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
  // The browser pane (Settings › Browser › "Show the browser": In the app) follows the focused session.
  const browserOpen = useBrowserPaneOpen();
  useBrowserAutoOpen(focused);
  // What the agent designs (Ctrl+Shift+D), in the same place as the browser.
  const canvasOpen = useCanvasPaneOpen();
  useCanvasAutoOpen(focused);
  // The user's terminals (Ctrl+`), under the focused session's conversation.
  const terminalOpen = useTerminalPanelOpen();
  const showBrowser = !!focused && browserOpen && settings.browserPane !== 'window';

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
              <div className="flex min-h-0 min-w-0 flex-1 flex-col">
                {showSession ? <SplitView main={activeId} split={splitId} /> : <HomeView />}
                {focused && terminalOpen ? <TerminalPanel sessionId={focused} /> : null}
              </div>
              {showBrowser ? (
                <ErrorBoundary
                  name="browser"
                  resetKey={focused}
                  fallback={(_e, reset) => (
                    <aside aria-label="Browser" className="flex w-80 shrink-0 flex-col items-center justify-center gap-3 border-l border-border-subtle bg-app p-6 text-center text-sm text-fg-2">
                      The browser pane stopped working.
                      <span className="flex gap-2">
                        <Button size="sm" onClick={reset}>
                          Try again
                        </Button>
                        <Button size="sm" variant="ghost" onClick={() => toggleBrowserPane(false)}>
                          Close
                        </Button>
                      </span>
                    </aside>
                  )}
                >
                  <BrowserPane sessionId={focused} reserve={inspector.docked ? 400 + 304 : 400} onClose={() => toggleBrowserPane(false)} />
                </ErrorBoundary>
              ) : null}
              {focused && canvasOpen && !showBrowser ? (
                <ErrorBoundary
                  name="canvas"
                  resetKey={focused}
                  fallback={(_e, reset) => (
                    <aside aria-label="Canvas" className="flex w-80 shrink-0 flex-col items-center justify-center gap-3 border-l border-border-subtle bg-app p-6 text-center text-sm text-fg-2">
                      The canvas stopped working.
                      <span className="flex gap-2">
                        <Button size="sm" onClick={reset}>
                          Try again
                        </Button>
                        <Button size="sm" variant="ghost" onClick={() => toggleCanvasPane(false)}>
                          Close
                        </Button>
                      </span>
                    </aside>
                  )}
                >
                  <CanvasPane key={focused} sessionId={focused} reserve={inspector.docked ? 400 + 304 : 400} onClose={() => toggleCanvasPane(false)} />
                </ErrorBoundary>
              ) : null}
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
