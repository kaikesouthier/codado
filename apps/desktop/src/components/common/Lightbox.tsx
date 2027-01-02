import { ChevronLeft, ChevronRight, Copy, Download, ExternalLink, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useAttachmentUrl } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { formatBytes } from '@/lib/format';
import { resourceSource } from '@/lib/mcp';
import type { AttachmentMeta } from '@/lib/protocol/types';
import { Button } from './Button';
import { IconButton } from './IconButton';
import { Modal } from './Modal';

export interface LightboxProps {
  /** Images of the message; ←/→ move between them. */
  images?: readonly AttachmentMeta[];
  index?: number;
  onIndexChange?(index: number): void;
  onClose(): void;
  /** Direct URL (blob: or data:) when viewing a markdown/direct image. */
  src?: string | null;
  /** Custom title when using direct src. */
  title?: string | null;
  /** Absolute local path for the "Open" button when using direct src (never a relative path). */
  sourcePath?: string | null;
  /** File name Save suggests for a direct src (with its extension); defaults to the title. */
  downloadName?: string | null;
}

/**
 * Full-size image viewer on --scrim-strong (DESIGN.md §6.24): image centered (max 90 % × 85 %),
 * name · dimensions · Copy · Save · Open, ←/→ between the message's images, Esc closes. The full blob
 * loads on demand through `useAttachmentUrl` (blob URL, never a daemon URL).
 */
export function Lightbox({ images = [], index = 0, onIndexChange, onClose, src, title, sourcePath, downloadName }: LightboxProps) {
  const img = images[index];
  const attUrl = useAttachmentUrl(img ?? null);
  const url = src ?? attUrl;
  const [copied, setCopied] = useState(false);
  const many = images.length > 1;

  useEffect(() => setCopied(false), [index, src]);

  const go = (d: number) => {
    if (!many || !onIndexChange) return;
    onIndexChange((index + d + images.length) % images.length);
  };

  const copy = async () => {
    if (!url) return;
    try {
      // Re-encode through a canvas (fetch(blob:) is outside the CSP's connect-src).
      const png = await toPng(url);
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': png })]);
      setCopied(true);
    } catch (e) {
      console.warn('[codado] copy image failed', e);
    }
  };

  const displayName = title ?? img?.name ?? 'Image';
  // A picture from an MCP server has an address there, not a file here.
  const openTarget = sourcePath ?? (resourceSource(img?.source_path) ? null : img?.source_path);

  const save = () => {
    if (!url) return;
    const a = document.createElement('a');
    a.href = url;
    a.download = (src ? downloadName : null) || img?.name || displayName || 'image.png';
    a.click();
  };

  const dims = img?.kind.type === 'image' && img.kind.width ? `${img.kind.width}×${img.kind.height}` : null;

  return (
    <Modal
      open={!!url || !!img}
      onOpenChange={(o) => !o && onClose()}
      title={displayName}
      hideTitle
      strongScrim
      className="inset-0 flex flex-col items-center justify-center rounded-none border-0 bg-transparent shadow-none"
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') go(-1);
        else if (e.key === 'ArrowRight') go(1);
      }}
    >
      <div className="relative flex min-h-0 w-full flex-1 items-center justify-center" onClick={(e) => e.target === e.currentTarget && onClose()}>
        {url ? <img src={url} alt={displayName} decoding="async" className="max-h-[85vh] max-w-[90vw] rounded-md object-contain shadow-pop" /> : null}
        {many ? (
          <>
            <IconButton label="Previous image" className="absolute left-6 bg-raised text-fg" onClick={() => go(-1)}>
              <ChevronLeft size={18} strokeWidth={1.75} />
            </IconButton>
            <IconButton label="Next image" className="absolute right-6 bg-raised text-fg" onClick={() => go(1)}>
              <ChevronRight size={18} strokeWidth={1.75} />
            </IconButton>
          </>
        ) : null}
      </div>
      <div className="mb-6 flex items-center gap-3 rounded-xl border border-border bg-raised py-1.5 pr-1.5 pl-4 text-xs text-fg-3 shadow-pop">
        <span className="max-w-80 truncate font-semibold text-fg">{displayName}</span>
        <span className="tnum">
          {[dims, img ? formatBytes(img.size) : null, many ? `${index + 1} of ${images.length}` : null].filter(Boolean).join(' · ')}
        </span>
        <span className="h-4 w-px bg-border-subtle" aria-hidden />
        <Button size="sm" variant="ghost" icon={<Copy size={13} />} onClick={() => void copy()} disabled={!url}>
          {copied ? 'Copied' : 'Copy'}
        </Button>
        <Button size="sm" variant="ghost" icon={<Download size={13} />} onClick={save} disabled={!url}>
          Save
        </Button>
        {openTarget ? (
          <Button size="sm" variant="ghost" icon={<ExternalLink size={13} />} onClick={() => void getBridge().openPath(openTarget)}>
            Open
          </Button>
        ) : null}
        <IconButton label="Close (Esc)" size={28} onClick={onClose}>
          <X size={15} strokeWidth={1.75} />
        </IconButton>
      </div>
    </Modal>
  );
}

async function toPng(url: string): Promise<Blob> {
  const el = new Image();
  el.src = url;
  await el.decode();
  const canvas = document.createElement('canvas');
  canvas.width = el.naturalWidth;
  canvas.height = el.naturalHeight;
  canvas.getContext('2d')?.drawImage(el, 0, 0);
  return new Promise((resolve, reject) => canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('png encode failed'))), 'image/png'));
}
