import { ImageOff, Star } from 'lucide-react';
import { memo } from 'react';
import { formatContextWindow, formatPrice } from '@/lib/format';
import type { ModelInfo } from '@/lib/protocol/types';
import { Tag, cx } from '../common';
import type { PriceColumn } from './catalog';

export const PICKER_COLS = 'grid-cols-[minmax(0,1fr)_64px_64px_68px_64px_148px]';

export interface ModelRowProps {
  id: string;
  model: ModelInfo;
  current: boolean;
  selected: boolean;
  /** Text-only model while an image is attached (still selectable, stays ≥ 4.5:1). */
  dim: boolean;
  pinned: boolean;
  best: Record<PriceColumn, number | null>;
  onHover(): void;
  onPick(): void;
  onTogglePin(): void;
}

function Price({ v, best, dim }: { v: number | undefined; best: number | null; dim: boolean }) {
  const isBest = v !== undefined && best !== null && v === best && !dim;
  return <span className={cx('text-right', isBest ? 'font-semibold text-ok' : dim ? 'text-fg-3' : 'text-fg')}>{formatPrice(v)}</span>;
}

/**
 * Model row (DESIGN.md §6.15, 46 px): name (semibold) + route id (mono, text-3) · context · prices
 * (cheapest selectable value per column in --ok semibold) · capability text badges; "Current" tag;
 * highlighted row = accent-soft + accent border. Text-only rows while an image is attached: name in
 * text-2 medium, prices text-3, badges dashed, plus "Can't see the attached image".
 */
export const ModelRow = memo(function ModelRow({ id, model: m, current, selected, dim, pinned, best, onHover, onPick, onTogglePin }: ModelRowProps) {
  return (
    <div
      id={id}
      role="option"
      aria-selected={selected}
      aria-label={`${m.display_name}${current ? ', current' : ''}${dim ? ", can't see the attached image" : ''}`}
      onMouseMove={selected ? undefined : onHover}
      onClick={onPick}
      className={cx(
        'group/row tnum relative grid min-h-11.5 items-center gap-x-2 rounded-md px-2 py-1.25 text-sm',
        PICKER_COLS,
        selected ? 'bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent-border)]' : 'hover:bg-hover',
      )}
    >
      <span className="min-w-0">
        <span className={cx('flex items-center gap-2', dim ? 'font-medium text-fg-2' : 'font-semibold text-fg')}>
          <span className="truncate">{m.display_name}</span>
          {/* On the highlighted row (accent-soft too) the tag keeps an outline so it still reads as a tag. */}
          {current ? (
            <Tag tone="accent" className={selected ? 'shadow-[inset_0_0_0_1px_var(--accent-border)]' : undefined}>
              Current
            </Tag>
          ) : null}
          <button
            type="button"
            aria-label={pinned ? `Unpin ${m.display_name}` : `Pin ${m.display_name}`}
            aria-pressed={pinned}
            onClick={(e) => {
              e.stopPropagation();
              onTogglePin();
            }}
            className={cx(
              'grid size-6 shrink-0 place-items-center rounded-sm text-fg-3 transition-opacity duration-(--dur-fast) hover:bg-hover hover:text-fg',
              pinned ? 'opacity-100' : 'opacity-0 group-hover/row:opacity-100 focus-visible:opacity-100',
            )}
          >
            <Star size={12} strokeWidth={1.75} fill={pinned ? 'currentColor' : 'none'} aria-hidden />
          </button>
        </span>
        <span className="block truncate font-mono text-code-sm leading-[1.4] text-fg-3">
          {m.provider}/{m.id}
        </span>
      </span>
      <span className={cx('text-right', dim ? 'text-fg-3' : 'text-fg')}>{formatContextWindow(m.context_window)}</span>
      <Price v={m.pricing?.input_per_mtok} best={best.input} dim={dim} />
      <Price v={m.pricing?.cache_hit_per_mtok} best={best.cached} dim={dim} />
      <Price v={m.pricing?.output_per_mtok} best={best.output} dim={dim} />
      <span className="flex flex-wrap justify-end gap-1">
        {m.supports_images ? <Tag tone={dim ? 'dashed' : 'neutral'}>Vision</Tag> : <Tag tone={dim ? 'dashed' : 'outline'}>Text only</Tag>}
        {m.supports_reasoning ? <Tag tone={dim ? 'dashed' : 'neutral'}>Reasoning</Tag> : null}
      </span>
      {dim ? (
        <span className="col-span-full mt-px flex items-center gap-1.25 text-2xs text-fg-3">
          <ImageOff size={11} strokeWidth={1.75} aria-hidden />
          Can't see the attached image
        </span>
      ) : null}
    </div>
  );
});
