import { memo, useState } from 'react';
import type { ToolCallPart } from '@/lib/protocol/types';
import { desktopShots } from '@/lib/tools';
import { Lightbox } from '../../common';
import { AttachmentThumb, fitBox } from '../AttachmentThumb';

/**
 * The screenshots a `desktop` call returned (the target app's windows, other apps greyed out), as
 * thumbnails above the call's text; a click opens them in the lightbox.
 */
export const DesktopShots = memo(function DesktopShots({ part }: { part: ToolCallPart }) {
  const [viewer, setViewer] = useState<number | null>(null);
  const shots = desktopShots(part);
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
