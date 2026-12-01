import { ImageIcon } from 'lucide-react';
import { useAttachmentUrl } from '@/lib/api';
import type { AttachmentMeta } from '@/lib/protocol/types';
import { cx } from '../common';

export interface AttachmentThumbProps {
  attachment: AttachmentMeta;
  /** Box size; reserved before decode so the row never re-measures (frontend-perf pitfall 8). */
  width?: number;
  height?: number;
  onOpen?(): void;
  /** Filename chip in the corner (default true). */
  caption?: boolean;
  className?: string;
}

/** Fit an image attachment into a max box, keeping its aspect ratio (from AttachmentKind). */
export function fitBox(a: AttachmentMeta, maxW: number, maxH: number): { width: number; height: number } {
  const w = a.kind.type === 'image' && a.kind.width > 0 ? a.kind.width : 16;
  const h = a.kind.type === 'image' && a.kind.height > 0 ? a.kind.height : 9;
  const scale = Math.min(maxW / w, maxH / h, 1);
  return { width: Math.max(48, Math.round(w * scale)), height: Math.max(32, Math.round(h * scale)) };
}

/**
 * Image thumbnail (DESIGN.md §6.7: 184 × 115 with a filename caption chip; §6.8: tool images up
 * to 320 px). Shown from a blob URL the UI creates (never a remote URL), decoded async at display
 * size; click opens the lightbox. Lane "transcript".
 */
export function AttachmentThumb({ attachment, width = 184, height = 115, onOpen, caption = true, className }: AttachmentThumbProps) {
  const url = useAttachmentUrl(attachment);
  const dims = attachment.kind.type === 'image' ? `, ${attachment.kind.width} by ${attachment.kind.height}` : '';
  return (
    <button
      type="button"
      onClick={onOpen}
      aria-label={`Open image ${attachment.name}${dims}`}
      title={attachment.name}
      className={cx('tx-thumb', className)}
      style={{ width, height }}
    >
      {url ? (
        <img src={url} alt="" decoding="async" loading="lazy" draggable={false} />
      ) : (
        <span className="tx-thumb-ph" aria-hidden>
          <ImageIcon size={18} strokeWidth={1.5} />
        </span>
      )}
      {caption ? <span className="tx-thumb-cap">{attachment.name}</span> : null}
    </button>
  );
}
