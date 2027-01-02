import { Check, Star } from 'lucide-react';
import { memo } from 'react';
import { formatContextWindow, formatPrice } from '@/lib/format';
import type { ModelInfo, ModelRef } from '@/lib/protocol/types';
import { Tag, cx } from '../common';

/** Star · model · context · prices. */
export const PICKER_COLS = 'grid-cols-[24px_minmax(0,1fr)_64px_112px]';

export interface ModelRowProps {
  id: string;
  model: ModelInfo;
  /** Provider name on the second line, where the list mixes providers; null inside one provider. */
  providerLabel: string | null;
  current: boolean;
  selected: boolean;
  /** Why the row is dimmed (text-only with an image attached, provider without a key); null = not. */
  note: string | null;
  pinned: boolean;
  /** In the list of models for agents: chosen or not (a check box takes the star's place); null = picking one model. */
  checked: boolean | null;
  /** Correct the size of a model whose provider does not tell it. */
  onSize(ref: ModelRef): void;
  onHover(ref: ModelRef): void;
  onPick(ref: ModelRef): void;
  onTogglePin(ref: ModelRef): void;
}

/**
 * Model row (DESIGN.md §6.15, 54 px): star · name with the "Current" tag over provider (or model
 * id) and capabilities · context · input / output price. Highlighted = accent-soft + accent border.
 * Dimmed rows stay readable (≥ 4.5:1) and give their reason on the second line.
 */
export const ModelRow = memo(function ModelRow({ id, model: m, providerLabel, current, selected, note, pinned, checked, onSize, onHover, onPick, onTogglePin }: ModelRowProps) {
  const ref: ModelRef = `${m.provider}/${m.id}`;
  const what = [m.supports_images ? 'Vision' : 'Text only', m.supports_reasoning ? 'Reasoning' : null].filter(Boolean).join(' · ');
  const from = providerLabel ?? (m.id !== m.display_name ? m.id : null);
  return (
    <div
      id={id}
      data-ref={ref}
      role="option"
      aria-selected={selected}
      aria-checked={checked ?? undefined}
      aria-label={`${m.display_name}${current ? ', current' : ''}${note ? `, ${note.charAt(0).toLowerCase()}${note.slice(1)}` : ''}`}
      title={ref}
      onMouseMove={selected ? undefined : () => onHover(ref)}
      onClick={() => onPick(ref)}
      className={cx(
        'group/row tnum grid min-h-13.5 cursor-default items-center gap-x-3 rounded-lg px-3 py-2 text-sm',
        PICKER_COLS,
        selected && 'bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent-border)]',
      )}
    >
      {checked !== null ? (
        <span
          aria-hidden
          className={cx('grid size-4 place-items-center justify-self-center rounded-xs border', checked ? 'border-accent bg-accent text-on-accent' : 'border-border-strong bg-raised')}
        >
          {checked ? <Check size={12} strokeWidth={3} /> : null}
        </span>
      ) : (
      <button
        type="button"
        aria-label={pinned ? `Remove ${m.display_name} from favourites` : `Add ${m.display_name} to favourites`}
        aria-pressed={pinned}
        onClick={(e) => {
          e.stopPropagation();
          onTogglePin(ref);
        }}
        className={cx(
          'grid size-6 place-items-center rounded-sm transition-opacity duration-(--dur-fast) hover:bg-hover hover:text-fg focus-visible:opacity-100',
          pinned ? 'text-accent-text' : 'text-fg-3',
          pinned || selected ? 'opacity-100' : 'opacity-0 group-hover/row:opacity-100',
        )}
      >
        <Star size={14} strokeWidth={1.75} fill={pinned ? 'currentColor' : 'none'} aria-hidden />
      </button>
      )}
      <span className="min-w-0">
        <span className={cx('flex items-center gap-2', note ? 'font-medium text-fg-2' : 'font-semibold text-fg')}>
          <span className="truncate">{m.display_name}</span>
          {/* On the highlighted row (accent-soft too) the tag keeps an outline so it still reads as a tag. */}
          {current ? (
            <Tag tone="accent" className={selected ? 'shadow-[inset_0_0_0_1px_var(--accent-border)]' : undefined}>
              Current
            </Tag>
          ) : null}
        </span>
        <span className="mt-0.5 block truncate text-xs text-fg-3">{note ?? (from ? `${from} · ${what}` : what)}</span>
      </span>
      {m.context_source ? (
        <button
          type="button"
          aria-label={`Context of ${m.display_name}: ${m.context_source === 'user' ? 'set by you' : 'assumed'}, ${formatContextWindow(m.context_window)}. Change`}
          title={m.context_source === 'user' ? 'You set this size' : "Assumed: the provider doesn't say"}
          onClick={(e) => {
            e.stopPropagation();
            onSize(ref);
          }}
          className="-mr-1.5 justify-self-end rounded-sm px-1.5 py-1 text-right text-fg-3 underline decoration-dotted underline-offset-3 hover:bg-hover hover:text-fg"
        >
          {m.context_source === 'assumed' ? '≈' : ''}
          {formatContextWindow(m.context_window)}
        </button>
      ) : (
        <span className={cx('text-right', note ? 'text-fg-3' : 'text-fg-2')}>{formatContextWindow(m.context_window)}</span>
      )}
      <span className={cx('text-right whitespace-nowrap', note ? 'text-fg-3' : 'text-fg-2')}>{m.pricing ? `${formatPrice(m.pricing.input_per_mtok)} / ${formatPrice(m.pricing.output_per_mtok)}` : '—'}</span>
    </div>
  );
});
