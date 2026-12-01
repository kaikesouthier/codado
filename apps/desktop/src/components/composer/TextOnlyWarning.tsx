import { ImageOff } from 'lucide-react';
import { useModels } from '@/lib/api';
import { modelRefOf } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef } from '@/lib/protocol/types';
import { Button } from '../common';
import { nearestVisionModel } from '../models/catalog';
import { effortFor } from './target';

/**
 * Warn-soft row when an image chip exists and the selected model has `supports_images = false`:
 * "<model> can't see images. The screenshot will be sent as a text placeholder." + "Switch to
 * <nearest vision model>" (DESIGN.md §6.14).
 */
export function TextOnlyWarning({ model, effort, imageCount, onSwitch }: { model: ModelInfo | undefined; effort: Effort; imageCount: number; onSwitch(ref: ModelRef, effort: Effort): void }) {
  const models = useModels();
  if (!imageCount || !model || model.supports_images) return null;
  const alt = nearestVisionModel(models, model);
  return (
    <div role="status" className="mx-1 mb-2 flex items-center gap-2 rounded-md border border-warn-border bg-warn-soft py-1.5 pr-1.5 pl-2.5 text-xs text-warn">
      <ImageOff size={14} strokeWidth={1.75} aria-hidden className="shrink-0" />
      <span className="min-w-0 flex-1">
        <b className="font-semibold">{model.display_name}</b> can't see images. {imageCount === 1 ? 'The screenshot' : `The ${imageCount} images`} will be sent as a text placeholder.
      </span>
      {alt ? (
        <Button size="sm" variant="secondary" onClick={() => onSwitch(modelRefOf(alt), effortFor(alt, effort))}>
          Switch to {alt.display_name}
        </Button>
      ) : null}
    </div>
  );
}
