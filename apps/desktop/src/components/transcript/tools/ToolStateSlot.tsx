import {
  Ban,
  Bot,
  BotMessageSquare,
  BotOff,
  Braces,
  Brush,
  CircleAlert,
  CircleStop,
  Compass,
  FileText,
  Files,
  Earth,
  FolderTree,
  GitBranch,
  GitMerge,
  Globe,
  Hourglass,
  ImageIcon,
  ListTodo,
  ListTree,
  MessageCircleQuestion,
  PencilLine,
  Search,
  Send,
  StickyNote,
  ShieldAlert,
  SquareTerminal,
  Trash2,
  FilePlus2,
  TerminalSquare,
  type LucideIcon,
} from 'lucide-react';
import { useConfig, useNow } from '@/lib/api';
import { own } from '@/lib/own';
import type { ToolCallPart, ToolState } from '@/lib/protocol/types';
import { toolDurationMs, toolTimeoutMs } from '@/lib/tools';
import { Spinner } from '../../common';

const ICONS: Record<string, LucideIcon> = {
  read: FileText,
  grep: Search,
  glob: Files,
  list: FolderTree,
  webfetch: Globe,
  todo: ListTodo,
  job_output: TerminalSquare,
  edit: PencilLine,
  write: FilePlus2,
  shell: SquareTerminal,
  job_kill: CircleStop,
  task: Bot,
  web_search: Earth,
  file_outline: ListTree,
  find_symbol: Braces,
  git: GitBranch,
  ask_user: MessageCircleQuestion,
  agent_read: BotMessageSquare,
  agent_send: Send,
  agent_wait: Hourglass,
  agent_stop: BotOff,
  agent_manage: Brush,
  agent_delete: Trash2,
  browser: Compass,
  agent_merge: GitMerge,
  agent_board: StickyNote,
};

export function toolIcon(name: string, image = false): LucideIcon {
  if (image) return ImageIcon;
  return own(ICONS, name) ?? SquareTerminal;
}

function RunningToolSpinner({ part }: { part: ToolCallPart }) {
  const now = useNow(1000);
  const config = useConfig();
  const elapsed = toolDurationMs(part, now);
  const timeout = toolTimeoutMs(part, config?.limits.shell_timeout_ms, config?.limits.shell_max_timeout_ms);
  const progress = elapsed != null && timeout != null && timeout > 0 ? elapsed / timeout : null;
  return <Spinner size={12} label="Running" progress={progress} />;
}

/**
 * Left state slot (16 px): quiet success shows the tool icon in text-3; every other state replaces
 * it with a glyph so scanning the left edge finds what is not done (DESIGN.md §6.10). When `part`
 * is provided for a running tool with a timeout (e.g. `shell` or `webfetch`), the spinner ring
 * dynamically fills with elapsed / timeout progress.
 */
export function ToolStateSlot({ name, state, image = false, part }: { name: string; state: ToolState; image?: boolean; part?: ToolCallPart }) {
  const box = 'tx-slot';
  switch (state) {
    case 'running':
      return <span className={box}>{part ? <RunningToolSpinner part={part} /> : <Spinner size={12} label="Running" />}</span>;
    case 'streaming':
      return (
        <span className={box}>
          <Spinner size={12} label="Writing input" />
        </span>
      );
    case 'pending':
      return (
        <span className={box}>
          <Spinner size={12} label="Queued" className="opacity-50" />
        </span>
      );
    case 'awaiting_permission':
      return name === 'ask_user' ? (
        <span className={box} role="img" aria-label="Waiting for your answer">
          <MessageCircleQuestion size={14} strokeWidth={1.75} className="text-warn" />
        </span>
      ) : (
        <span className={box} role="img" aria-label="Needs approval">
          <ShieldAlert size={14} strokeWidth={1.75} className="text-warn" />
        </span>
      );
    case 'error':
      return (
        <span className={box} role="img" aria-label="Error">
          <CircleAlert size={14} strokeWidth={2} className="text-st-error" />
        </span>
      );
    case 'denied':
      return (
        <span className={box} role="img" aria-label="Denied">
          <Ban size={14} strokeWidth={1.75} className="text-fg-3" />
        </span>
      );
    case 'aborted':
      return (
        <span className={box} role="img" aria-label="Stopped">
          <CircleStop size={14} strokeWidth={1.75} className="text-fg-3" />
        </span>
      );
    default: {
      const Icon = toolIcon(name, image);
      return (
        <span className={box} aria-hidden>
          <Icon size={14} strokeWidth={1.75} className="text-fg-3" />
        </span>
      );
    }
  }
}
