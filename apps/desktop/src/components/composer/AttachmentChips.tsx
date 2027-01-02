import { CircleAlert, FileText, File as FileIcon, RotateCw, X } from 'lucide-react';
import { memo } from 'react';
import type { AttachmentDraft } from '@/lib/api';
import { formatBytes, formatTokens } from '@/lib/format';
import { own } from '@/lib/own';
import { cx } from '../common';

const LANG: Record<string, string> = {
  ts: 'TypeScript',
  tsx: 'TypeScript',
  js: 'JavaScript',
  jsx: 'JavaScript',
  mjs: 'JavaScript',
  cjs: 'JavaScript',
  rs: 'Rust',
  py: 'Python',
  go: 'Go',
  rb: 'Ruby',
  java: 'Java',
  kt: 'Kotlin',
  swift: 'Swift',
  c: 'C',
  h: 'C',
  cpp: 'C++',
  cc: 'C++',
  hpp: 'C++',
  cs: 'C#',
  php: 'PHP',
  json: 'JSON',
  jsonc: 'JSON',
  yaml: 'YAML',
  yml: 'YAML',
  toml: 'TOML',
  md: 'Markdown',
  markdown: 'Markdown',
  txt: 'Text',
  log: 'Log',
  csv: 'CSV',
  tsv: 'TSV',
  html: 'HTML',
  css: 'CSS',
  scss: 'SCSS',
  sql: 'SQL',
  sh: 'Shell',
  bash: 'Shell',
  ps1: 'PowerShell',
  xml: 'XML',
  svg: 'SVG',
  pdf: 'PDF',
  zip: 'ZIP',
  diff: 'Diff',
  patch: 'Diff',
  lock: 'Lockfile',
};

function extOf(name: string): string {
  const i = name.lastIndexOf('.');
  return i > 0 ? name.slice(i + 1).toLowerCase() : '';
}

/** "TypeScript · 3.1 KB · ≈800 tok", "1280×720 · ≈970 tok", "PDF · 1.8 MB". */
export function chipMeta(d: AttachmentDraft): string {
  if (d.status === 'error') return d.error ?? 'Upload failed';
  if (d.resource) return `${d.resource.server} · read when you send`;
  const tok = d.tokens > 0 ? `≈${formatTokens(d.tokens)} tok` : null;
  if (d.kind === 'image') return [d.width && d.height ? `${d.width}×${d.height}` : formatBytes(d.size), tok].filter(Boolean).join(' · ');
  const ext = extOf(d.name);
  const type = own(LANG, ext) ?? (ext ? ext.toUpperCase() : d.kind === 'text' ? 'Text' : 'File');
  return [type, formatBytes(d.size), tok].filter(Boolean).join(' · ');
}

export interface AttachmentChipsProps {
  drafts: readonly AttachmentDraft[];
  onRemove(localId: string): void;
  onRetry(localId: string): void;
}

/**
 * Attachment chips (DESIGN.md §6.14), 40 px: image (32 px thumbnail, name, "1280×720 · ≈970 tok"),
 * file (type tile, name, "TypeScript · 3.1 KB · ≈800 tok"), remove (24 px). Uploading shows a 2 px
 * bar along the chip's bottom; a failure turns the chip danger-soft with Retry.
 */
export function AttachmentChips({ drafts, onRemove, onRetry }: AttachmentChipsProps) {
  if (!drafts.length) return null;
  return (
    <ul aria-label="Attachments" className="flex flex-wrap gap-2 px-1 pb-2">
      {drafts.map((d) => (
        <Chip key={d.localId} draft={d} onRemove={onRemove} onRetry={onRetry} />
      ))}
    </ul>
  );
}

const Chip = memo(function Chip({ draft: d, onRemove, onRetry }: { draft: AttachmentDraft; onRemove(id: string): void; onRetry(id: string): void }) {
  const failed = d.status === 'error';
  const canRetry = failed && !d.error?.startsWith('Too large');
  const ext = extOf(d.name);
  return (
    <li
      data-status={d.status}
      title={d.resource?.uri}
      className={cx(
        'relative flex h-10 max-w-80 items-center gap-2 overflow-hidden rounded-lg border pr-1 pl-1 text-xs',
        failed ? 'border-danger-border bg-danger-soft' : 'border-border-subtle bg-sunken',
      )}
    >
      {d.kind === 'image' && d.previewUrl ? (
        <span className="relative size-8 shrink-0 overflow-hidden rounded-sm border border-border-subtle bg-raised">
          <img src={d.previewUrl} alt="" decoding="async" className="size-full object-cover" draggable={false} />
        </span>
      ) : (
        <span aria-hidden className={cx('grid size-8 shrink-0 place-items-center rounded-sm', failed ? 'text-danger' : 'bg-raised text-fg-3')}>
          {failed ? (
            <CircleAlert size={16} strokeWidth={1.75} />
          ) : d.kind === 'text' && ext && ext.length <= 4 ? (
            <span className="font-mono text-[10px] leading-none font-semibold uppercase">{ext}</span>
          ) : d.kind === 'text' ? (
            <FileText size={16} strokeWidth={1.75} />
          ) : (
            <FileIcon size={16} strokeWidth={1.75} />
          )}
        </span>
      )}
      <span className="flex min-w-0 flex-col">
        <span className={cx('truncate leading-[1.25] font-semibold', failed ? 'text-danger' : 'text-fg')}>{d.name}</span>
        <span className={cx('tnum truncate text-2xs leading-[1.3]', failed ? 'text-danger' : 'text-fg-3')}>{chipMeta(d)}</span>
      </span>
      {canRetry ? (
        <button
          type="button"
          aria-label={`Retry uploading ${d.name}`}
          onClick={() => onRetry(d.localId)}
          className="ml-1 inline-flex h-6 shrink-0 items-center gap-1 rounded-sm px-1.5 text-xs font-semibold text-danger hover:bg-hover"
        >
          <RotateCw size={12} strokeWidth={2} aria-hidden />
          Retry
        </button>
      ) : null}
      <button
        type="button"
        aria-label={`Remove ${d.name}`}
        onClick={() => onRemove(d.localId)}
        className="grid size-6 shrink-0 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
      >
        <X size={14} strokeWidth={1.75} aria-hidden />
      </button>
      {d.status === 'uploading' ? (
        <span role="progressbar" aria-label={`Uploading ${d.name}`} className="absolute inset-x-0 bottom-0 h-0.5 overflow-hidden">
          <span className="ui-upload-bar block h-full w-1/3 bg-accent-text" />
        </span>
      ) : null}
    </li>
  );
});
