import { ChevronDown } from 'lucide-react';
import { useModels } from '@/lib/api';
import { modelLabel, splitModelRef } from '@/lib/format';
import type { ModelRef } from '@/lib/protocol/types';
import { ProviderTile, Tooltip, cx } from '../common';

/** Composer model button: provider tile + name + chevron → model picker (opens upward). */
export function ModelButton({ model, onOpen, compact }: { model: ModelRef | null; onOpen(): void; compact?: boolean }) {
  const models = useModels();
  const name = model ? modelLabel(models, model, { short: compact }) : 'Choose a model';
  return (
    <Tooltip content="Change model" shortcut="Ctrl M" side="top">
      <button
        type="button"
        aria-label={`Model: ${name} (Ctrl M)`}
        aria-haspopup="dialog"
        onClick={onOpen}
        className={cx(
          'inline-flex h-8 min-w-24 shrink items-center gap-1.5 rounded-md px-2 text-sm font-medium whitespace-nowrap text-fg-2 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg',
        )}
      >
        {model ? <ProviderTile provider={splitModelRef(model).provider} /> : null}
        <span className="truncate">{name}</span>
        <ChevronDown size={12} strokeWidth={2} className="shrink-0 text-faint" aria-hidden />
      </button>
    </Tooltip>
  );
}
