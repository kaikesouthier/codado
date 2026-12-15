import { useEffect } from 'react';
import { AppShell } from './components/app/AppShell';
import { ErrorBoundary } from './components/app/ErrorBoundary';
import { DropZone } from './components/app/DropZone';
import { GlobalShortcuts } from './components/app/GlobalShortcuts';
import { LiveAnnouncer } from './components/app/LiveAnnouncer';
import { NotificationBridge } from './components/app/NotificationBridge';
import { ThemeController } from './components/app/ThemeController';
import { Toasts } from './components/app/Toasts';
import { UpdateNotice } from './components/app/UpdateNotice';
import { TooltipProvider } from './components/common';
import { WatchDialog } from './components/watch/WatchDialog';
import { installAwayTracker } from './components/empty/away';
import { ModelPicker } from './components/models/ModelPicker';
import { CommandPalette } from './components/palette/CommandPalette';
import { FileRewindHost } from './components/transcript/FileRewindDialog';

/**
 * Root composition (DESIGN.md §3): frame + global overlays. Owner: lane "ui".
 * Frame (AppShell): sidebar | header (title bar) / stage (transcript + dock) | inspector,
 * status bar across the bottom. Overlays: palette, model picker, toasts, drop zone, live region.
 */
export function App() {
  useEffect(() => installAwayTracker(), []);
  // A render error anywhere shows an error page with Reload instead of a blank window (UI-02).
  return (
    <ErrorBoundary name="app">
      <TooltipProvider>
        <ThemeController />
        <GlobalShortcuts />
        <NotificationBridge />
        <AppShell />
        <CommandPalette />
        <ModelPicker />
        <Toasts />
        <UpdateNotice />
        <WatchDialog />
        <FileRewindHost />
        <DropZone />
        <LiveAnnouncer />
      </TooltipProvider>
    </ErrorBoundary>
  );
}
