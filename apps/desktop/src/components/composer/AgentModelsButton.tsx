import { Bot } from 'lucide-react';
import type { ModelRef } from '@/lib/protocol/types';
import { Tooltip } from '../common';
import { useModelNames } from '../models/agentModels';

/** Beside the chat's model, only while its agents have a list of models: how many; opens the list. */
export function AgentModelsButton({ list, onOpen }: { list: readonly ModelRef[]; onOpen(): void }) {
  const names = useModelNames(list);
  if (!list.length) return null;
  return (
    <Tooltip content={`Agents may use ${names}`} side="top">
      <button
        type="button"
        aria-label={`Models for agents: ${names}`}
        aria-haspopup="dialog"
        onClick={onOpen}
        className="tnum inline-flex h-8 shrink-0 items-center gap-1 rounded-md px-1.5 text-sm text-fg-3 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg"
      >
        <Bot size={15} strokeWidth={1.75} aria-hidden />
        {list.length}
      </button>
    </Tooltip>
  );
}
