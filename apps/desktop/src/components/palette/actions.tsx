/**
 * Command palette actions (DESIGN.md §6.18 "Actions": icon, label, shortcut). Each action says when
 * it applies; the palette filters them by the query. Lane "ui".
 */
import {
  Archive,
  BellOff,
  Bot,
  Columns2,
  Copy,
  Cpu,
  Download,
  FilePlus2,
  FolderOpen,
  Gauge,
  GitFork,
  Globe,
  KeyRound,
  Moon,
  PanelLeft,
  Palette,
  PanelRight,
  Pencil,
  RotateCw,
  Rows3,
  Settings,
  Shield,
  Square,
  Sun,
  Undo2,
  Zap,
  type LucideIcon,
  SquareTerminal,
} from 'lucide-react';
import { isAgentSession } from '@/lib/agents';
import { setAppSettings, setUnread, type SessionCounts } from '@/lib/api';
import type { AppSettings } from '@/lib/bridge';
import type { Session } from '@/lib/protocol/types';
import { setUiValue } from '@/lib/uiState';
import { copyLastAssistantMessage, cycleEffort, jumpToNextNeedsYou, jumpToNextUnread, newSessionInCurrentProject, newSessionInFolder, requestStop, toggleSplit } from '../app/GlobalShortcuts';
import { toggleInspector } from '../app/layout';
import { toggleBrowserPane } from '../browser/paneState';
import { toggleCanvasPane } from '../canvas/canvasState';
import { toggleTerminalPanel } from '../terminal/terminalState';
import { store } from '@/lib/store/store';
import { MODE_MENU_KEY, openModelPicker, openSettings, RENAME_KEY } from '../app/route';
import { startCompaction } from '../app/compaction';
import { agentModelsSupported } from '../models/agentModels';
import { forkWholeSession, rewindLastTurn } from '../transcript/messageActions';
import { pushToast } from '../app/toastStore';
import { exportTranscript } from '../composer/exportTranscript';

export interface PaletteAction {
  id: string;
  label: string;
  /** Extra words the query may match ("theme", "dark"). */
  keywords?: string;
  icon: LucideIcon;
  shortcut?: string;
  run(): void;
}

export interface ActionContext {
  session: Session | null;
  running: boolean;
  settings: AppSettings;
  counts: SessionCounts;
  unreadIds: readonly string[];
  /** `useFeature('compact_session')`: false hides "Compact session context". */
  compactSupported?: boolean;
  /** The session is compacting (`useCompacting`): the action is not offered twice. */
  compacting?: boolean;
}

export function paletteActions(ctx: ActionContext): PaletteAction[] {
  const s = ctx.session;
  const out: PaletteAction[] = [
    { id: 'new', label: 'New session', keywords: 'start create', icon: FilePlus2, shortcut: 'Ctrl+N', run: newSessionInCurrentProject },
    { id: 'new-folder', label: 'New session in a folder…', keywords: 'open project directory', icon: FolderOpen, shortcut: 'Ctrl+Shift+N', run: () => void newSessionInFolder() },
  ];
  if (ctx.counts.needsYou) out.push({ id: 'next-needs', label: 'Jump to next session that needs you', keywords: 'approval permission', icon: Zap, shortcut: 'Ctrl+J', run: () => void jumpToNextNeedsYou() });
  if (ctx.counts.unread) out.push({ id: 'next-unread', label: 'Jump to next unread session', icon: Zap, shortcut: 'Ctrl+Shift+J', run: () => void jumpToNextUnread() });
  if (s) {
    out.push(
      { id: 'model', label: 'Change model…', keywords: 'provider llm', icon: Cpu, shortcut: 'Ctrl+M', run: () => openModelPicker('composer', 'session') },
      ...(agentModelsSupported(store.config) && !isAgentSession(s) ? [{ id: 'agent-models', label: 'Models for agents…', keywords: 'subagent task llm', icon: Bot, run: () => openModelPicker('composer', 'session', true) }] : []),
      { id: 'effort', label: 'Cycle reasoning effort', keywords: 'thinking', icon: Gauge, shortcut: 'Ctrl+E', run: () => cycleEffort(s.id) },
      { id: 'mode', label: 'Change permission mode…', keywords: 'auto ask read-only accept edits', icon: Shield, shortcut: 'Ctrl+Shift+M', run: () => setUiValue(MODE_MENU_KEY, true) },
      { id: 'rename', label: 'Rename session', keywords: 'title', icon: Pencil, shortcut: 'F2', run: () => setUiValue(RENAME_KEY, s.id) },
    );
    if (ctx.running) out.push({ id: 'stop', label: 'Stop the turn', keywords: 'abort cancel', icon: Square, shortcut: 'Esc', run: () => void requestStop(s.id, { force: true }) });
    if (!ctx.running && !ctx.compacting && ctx.compactSupported !== false && s.message_count > 0) {
      out.push({ id: 'fork', label: 'Fork session', keywords: 'branch copy new context', icon: GitFork, run: () => void forkWholeSession(s.id) });
      out.push({ id: 'rewind', label: 'Rewind last message', keywords: 'undo take back remove context edit', icon: Undo2, run: () => void rewindLastTurn(s.id) });
      out.push({ id: 'compact', label: 'Compact session context', keywords: 'summarize checkpoint tokens overflow context', icon: Archive, run: () => startCompaction(s.id) });
    }
    out.push(
      { id: 'copy-last', label: 'Copy last reply', keywords: 'assistant message clipboard', icon: Copy, shortcut: 'Ctrl+Shift+C', run: () => void copyLastAssistantMessage(s.id) },
      {
        id: 'export',
        label: 'Export transcript as Markdown',
        keywords: 'save download',
        icon: Download,
        run: () => {
          if (!exportTranscript(s)) pushToast({ kind: 'info', title: 'Nothing to export yet', ttl: 2500 });
        },
      },
      { id: 'split', label: 'Toggle split view', keywords: 'pane side by side', icon: Columns2, shortcut: 'Ctrl+\\', run: toggleSplit },
      { id: 'inspector', label: 'Toggle inspector', keywords: 'context plan files jobs panel', icon: PanelRight, shortcut: 'Ctrl+I', run: () => toggleInspector(ctx.settings.inspectorOpen) },
    );
    if (store.features.terminal_open !== false) {
      out.push({ id: 'terminal', label: 'Toggle terminal', keywords: 'shell console command line powershell bash prompt', icon: SquareTerminal, shortcut: 'Ctrl+`', run: () => toggleTerminalPanel(s.id) });
    }
    out.push({ id: 'canvas-pane', label: 'Toggle canvas', keywords: 'design page poster logo preview picture art', icon: Palette, shortcut: 'Ctrl+Shift+D', run: () => toggleCanvasPane() });
    if (ctx.settings.browserPane !== 'window') {
      out.push({ id: 'browser-pane', label: 'Toggle browser pane', keywords: 'web page browsing agent pop out', icon: Globe, shortcut: 'Ctrl+Shift+B', run: () => toggleBrowserPane() });
    }
  }
  if (ctx.unreadIds.length) {
    out.push({ id: 'read-all', label: 'Mark every session as read', keywords: 'unread clear', icon: BellOff, run: () => ctx.unreadIds.forEach((id) => setUnread(id, false)) });
  }
  out.push(
    { id: 'sidebar', label: ctx.settings.sidebarCollapsed ? 'Expand the sidebar' : 'Collapse the sidebar to the rail', keywords: 'rail', icon: PanelLeft, shortcut: 'Ctrl+B', run: () => void setAppSettings({ sidebarCollapsed: !ctx.settings.sidebarCollapsed }) },
    ctx.settings.theme === 'light'
      ? { id: 'theme', label: 'Switch to the dark theme (Ink)', keywords: 'appearance theme dark mode', icon: Moon, run: () => void setAppSettings({ theme: 'dark' }) }
      : { id: 'theme', label: 'Switch to the light theme (Paper)', keywords: 'appearance theme light mode', icon: Sun, run: () => void setAppSettings({ theme: 'light' }) },
    {
      id: 'density',
      label: ctx.settings.density === 'compact' ? 'Use comfortable density' : 'Use compact density',
      keywords: 'appearance spacing',
      icon: Rows3,
      run: () => void setAppSettings({ density: ctx.settings.density === 'compact' ? 'comfortable' : 'compact' }),
    },
    { id: 'providers', label: 'Providers and API keys', keywords: 'settings key deepseek openrouter glm z.ai', icon: KeyRound, run: () => openSettings('providers') },
    { id: 'session-defaults', label: 'Session defaults', keywords: 'settings default model effort permission mode', icon: Cpu, run: () => openSettings('defaults') },
    // Opens the row (it says what a restart does and on which version); never restarts from here.
    { id: 'restart-daemon', label: 'Restart the daemon…', keywords: 'settings daemon restart upgrade update version', icon: RotateCw, run: () => openSettings('daemon', 'restart') },
    { id: 'settings', label: 'Settings', keywords: 'preferences config', icon: Settings, shortcut: 'Ctrl+,', run: () => openSettings() },
  );
  return out;
}
