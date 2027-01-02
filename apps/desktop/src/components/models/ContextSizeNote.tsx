import { Ruler } from 'lucide-react';
import { useState, type KeyboardEvent } from 'react';
import { updateConfig } from '@/lib/api';
import { formatContextWindow } from '@/lib/format';
import type { ModelInfo } from '@/lib/protocol/types';
import { Button, Input } from '../common';
import { pushToast } from '../app/toastStore';
import { parseContextSize } from './agentModels';

/**
 * For a model whose provider does not say how much it holds: that the size is assumed (or the
 * user's own), and a field to correct it. Too large a size overflows, too small a one compacts
 * early. Nothing shows for a model of known size.
 */
export function ContextSizeNote({ model, editing, onEdit }: { model: ModelInfo; editing: boolean; onEdit(on: boolean): void }) {
  const mine = model.context_source === 'user';
  const [text, setText] = useState(mine ? formatContextWindow(model.context_window) : '');
  const [saving, setSaving] = useState(false);
  if (!model.context_source) return null;
  const size = formatContextWindow(model.context_window);
  const tokens = parseContextSize(text);
  const save = async (value: number | null) => {
    setSaving(true);
    try {
      await updateConfig({ providers: { [model.provider]: { context_sizes: { [model.id]: value } } } });
      onEdit(false);
    } catch (e) {
      pushToast({ kind: 'error', title: "Couldn't change the context size", body: e instanceof Error ? e.message : String(e), ttl: 6000 });
    } finally {
      setSaving(false);
    }
  };
  const onKeyDown = (e: KeyboardEvent) => {
    // The list behind has its own Enter, arrows and Escape.
    e.stopPropagation();
    if (e.key === 'Enter' && tokens) void save(tokens);
    if (e.key === 'Escape') {
      e.preventDefault();
      onEdit(false);
    }
  };
  return (
    <div role="note" className="flex min-h-11 shrink-0 items-center gap-2.5 border-t border-border-subtle px-5 py-1.5 text-xs text-fg-2">
      <Ruler size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
      {!editing ? (
        <>
          <span className="min-w-0 flex-1">{mine ? `You set the context of ${model.display_name} to ${size}.` : `${model.display_name}: the provider doesn't say how much it holds, so codado assumes ${size}.`}</span>
          {mine ? (
            <Button size="sm" variant="ghost" disabled={saving} onClick={() => void save(null)}>
              Undo
            </Button>
          ) : null}
          <Button size="sm" onClick={() => onEdit(true)}>
            {mine ? 'Change' : 'Set size'}
          </Button>
        </>
      ) : (
        <>
          <span className="min-w-0 flex-1 truncate">Context of {model.display_name}, in tokens</span>
          <Input
            autoFocus
            data-own-escape
            aria-label="Context size in tokens"
            aria-invalid={text.trim() !== '' && !tokens}
            placeholder="256k or 1M"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={onKeyDown}
            boxClassName="h-7 w-32"
          />
          <Button size="sm" variant="ghost" onClick={() => onEdit(false)}>
            Cancel
          </Button>
          <Button size="sm" disabled={!tokens || saving} onClick={() => tokens && void save(tokens)}>
            Save
          </Button>
        </>
      )}
    </div>
  );
}
