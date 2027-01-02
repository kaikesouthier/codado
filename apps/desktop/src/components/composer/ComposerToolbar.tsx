import { AtSign, ChevronDown, Paperclip, Sparkles, SquareSlash } from 'lucide-react';
import { useRef, type ReactNode } from 'react';
import { formatTokens } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef, PermissionMode } from '@/lib/protocol/types';
import { Tooltip, cx, useNarrow } from '../common';
import { MODE_LABEL, ModeMenu, modeIcon } from '../header/ModeMenu';
import { EffortSegment } from './EffortSegment';
import { AgentModelsButton } from './AgentModelsButton';
import { ModelButton } from './ModelButton';

export interface ComposerToolbarProps {
  model: ModelRef | null;
  modelInfo: ModelInfo | undefined;
  effort: Effort;
  tokens: number;
  /** The permission-mode button next to Send. */
  mode: { value: PermissionMode; menuKey: string; onChange(m: PermissionMode): void };
  showMention: boolean;
  onAttach(): void;
  onMention(): void;
  onCommands(): void;
  /** There is a draft to improve: shows the Optimize button. */
  onOptimize?(): void;
  onModel(): void;
  /** The models this chat's agents may use; empty: no list, and no button. */
  agentModels: readonly ModelRef[];
  onAgentModels(): void;
  onEffort(e: Effort): void;
  actions: ReactNode;
  /** Pixels the actions take beyond the Send button (Stop, Queue). */
  actionsExtra?: number;
}

function ToolButton({ label, shortcut, onClick, children }: { label: string; shortcut: string; onClick(): void; children: ReactNode }) {
  return (
    <Tooltip content={label} shortcut={shortcut} side="top">
      <button
        type="button"
        aria-label={`${label} (${shortcut})`}
        onClick={onClick}
        className="inline-flex size-8 shrink-0 items-center justify-center rounded-md text-fg-3 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg"
      >
        {children}
      </button>
    </Tooltip>
  );
}

/** attach · @ · / · spacer · model button · effort segment · ≈tokens · mode · actions (DESIGN.md §6.14). */
export function ComposerToolbar({ model, modelInfo, effort, tokens, mode, showMention, onAttach, onMention, onCommands, onOptimize, onModel, agentModels, onAgentModels, onEffort, actions, actionsExtra = 0 }: ComposerToolbarProps) {
  const ref = useRef<HTMLDivElement>(null);
  // Split panes and small windows: the model name drops its provider prefix ("V4.1 Flash", like
  // the header's compression step 4) instead of ellipsizing, the effort is one button
  // with a menu, and the mode is its icon.
  const extra = actionsExtra + (agentModels.length ? 40 : 0);
  const compact = useNarrow(ref, 600 + extra);
  // Narrower still: what the keyboard does as well (@, /) and the estimate go, then the Optimize
  // and agents' models buttons (Ctrl Shift O; the model picker). The model's name stays readable.
  const tight = useNarrow(ref, 470 + extra);
  const tiny = useNarrow(ref, 360 + extra);
  return (
    <div ref={ref} className="flex min-w-0 items-center gap-0.5">
      <ToolButton label="Attach files" shortcut="Ctrl U" onClick={onAttach}>
        <Paperclip size={16} strokeWidth={1.75} aria-hidden />
      </ToolButton>
      {showMention && !tight ? (
        <ToolButton label="Mention a file" shortcut="@" onClick={onMention}>
          <AtSign size={16} strokeWidth={1.75} aria-hidden />
        </ToolButton>
      ) : null}
      {tight ? null : (
        <ToolButton label="Commands" shortcut="/" onClick={onCommands}>
          <SquareSlash size={16} strokeWidth={1.75} aria-hidden />
        </ToolButton>
      )}
      {onOptimize && !tiny ? (
        <ToolButton label="Optimize prompt" shortcut="Ctrl Shift O" onClick={onOptimize}>
          <Sparkles size={16} strokeWidth={1.75} aria-hidden />
        </ToolButton>
      ) : null}
      <span className="min-w-2 flex-1" />
      <ModelButton model={model} onOpen={onModel} compact={compact} />
      {tiny ? null : <AgentModelsButton list={agentModels} onOpen={onAgentModels} />}
      <EffortSegment model={modelInfo} value={effort} onChange={onEffort} compact={compact} className="mx-1 shrink-0" />
      {tokens > 0 && !tight ? <span className="tnum shrink-0 px-2 text-xs whitespace-nowrap text-fg-3">≈{formatTokens(tokens)}</span> : null}
      <ModeMenu
        mode={mode.value}
        menuKey={mode.menuKey}
        onChange={mode.onChange}
        side="top"
        trigger={
          <button
            type="button"
            aria-label={`Permission mode: ${MODE_LABEL[mode.value]} (Ctrl Shift M)`}
            title={compact ? MODE_LABEL[mode.value] : undefined}
            className={cx(
              'mr-1 inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md px-2 text-sm whitespace-nowrap transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg aria-expanded:bg-hover',
              mode.value === 'auto' ? 'text-warn' : 'text-fg-3',
            )}
          >
            {modeIcon(mode.value)}
            {compact ? null : MODE_LABEL[mode.value]}
            <ChevronDown size={12} strokeWidth={2} className="text-faint" aria-hidden />
          </button>
        }
      />
      {actions}
    </div>
  );
}
