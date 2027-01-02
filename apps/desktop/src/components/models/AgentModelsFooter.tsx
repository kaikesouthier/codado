import { X } from 'lucide-react';
import { useModels, useModelsLoaded } from '@/lib/api';
import { modelLabel, splitModelRef } from '@/lib/format';
import type { ModelRef } from '@/lib/protocol/types';
import { Button, Kbd, ProviderTile, cx } from '../common';
import { isGone } from './agentModels';

/** Footer of the picker's "For agents" side: the chosen models, and what an empty list means. */
export function AgentModelsFooter({ list, onRemove, onClear, onDefault, onDone, empty, showKeys }: { list: readonly ModelRef[]; onRemove(ref: ModelRef): void; onClear(): void; onDefault: (() => void) | null; onDone(): void; empty: string; showKeys: boolean }) {
  const models = useModels();
  const loaded = useModelsLoaded();
  return (
    <div className="shrink-0 border-t border-border-subtle">
      <div className="flex min-h-15 items-center gap-3 px-5 py-2.5">
        {list.length ? (
          <ul aria-label="Chosen for agents" className="m-0 flex max-h-20 min-w-0 flex-1 list-none flex-wrap gap-1.5 overflow-y-auto p-0">
            {list.map((ref) => {
              const gone = isGone(models, loaded, ref);
              const name = modelLabel(models, ref);
              return (
                <li
                  key={ref}
                  title={gone ? `${ref} is not available now: an agent sent to it uses the chat's model` : ref}
                  className="flex h-6.5 max-w-56 items-center gap-1.5 rounded-md border border-border-subtle bg-sunken pr-0.5 pl-1.5 text-xs"
                >
                  <ProviderTile provider={splitModelRef(ref).provider} />
                  <span className={cx('truncate', gone ? 'text-fg-3 line-through' : 'text-fg')}>{name}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${name}`}
                    onClick={() => onRemove(ref)}
                    className="grid size-5 shrink-0 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
                  >
                    <X size={12} strokeWidth={2} aria-hidden />
                  </button>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="m-0 min-w-0 flex-1 text-xs text-fg-3">{empty}</p>
        )}
        {list.length ? (
          <Button size="sm" variant="ghost" onClick={onClear}>
            Clear
          </Button>
        ) : null}
        {onDefault ? (
          <Button size="sm" variant="ghost" onClick={onDefault}>
            Use for new chats
          </Button>
        ) : null}
        <Button size="sm" onClick={onDone}>
          Done
        </Button>
      </div>
      {showKeys ? (
        <div className="flex h-9 items-center gap-4 overflow-hidden border-t border-border-subtle px-5 text-2xs whitespace-nowrap text-fg-3">
          <span className="flex items-center gap-1.25">
            <Kbd keys="Up" size="sm" />
            <Kbd keys="Down" size="sm" /> model
          </span>
          <span className="flex items-center gap-1.25">
            <Kbd keys="Enter" size="sm" /> add or remove
          </span>
        </div>
      ) : null}
    </div>
  );
}
