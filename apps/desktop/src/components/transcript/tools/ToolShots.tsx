import { memo, useState } from 'react';
import type { ToolCallPart } from '@/lib/protocol/types';
import { toolShots } from '@/lib/tools';
import { Lightbox } from '../../common';
import { AttachmentThumb, fitBox } from '../AttachmentThumb';

/**
 * The screenshots a `desktop` call (the target app's windows, other apps greyed out) or a
 * `browser` call (the page) returned, as thumbnails above the call's text; a click opens them in
 * the lightbox.
 */
export const ToolShots = memo(function ToolShots({ part }: { part: ToolCallPart }) {
  const [viewer, setViewer] = useState<number | null>(null);
  const shots = toolShots(part);
  if (shots.length === 0) return null;
  return (
    <div className="tx-preview is-image flex flex-wrap gap-2">
      {shots.map((img, i) => {
        const box = fitBox(img, 320, 200);
        return <AttachmentThumb key={img.id} attachment={img} width={box.width} height={box.height} onOpen={() => setViewer(i)} />;
      })}
      {viewer != null ? <Lightbox images={shots} index={viewer} onIndexChange={setViewer} onClose={() => setViewer(null)} /> : null}
    </div>
  );
});
