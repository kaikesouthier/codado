import { FileArchive, FileCode, FileJson, FileText, type LucideIcon } from 'lucide-react';
import { formatBytes } from '@/lib/format';
import { own } from '@/lib/own';
import type { AttachmentMeta } from '@/lib/protocol/types';

const KIND_LABEL: Record<string, string> = {
  JSON: 'JSON',
  TS: 'TypeScript',
  TSX: 'TypeScript',
  JS: 'JavaScript',
  RS: 'Rust',
  PY: 'Python',
  MD: 'Markdown',
  TXT: 'Text',
  LOG: 'Log',
  TOML: 'TOML',
  YAML: 'YAML',
  YML: 'YAML',
  CSV: 'CSV',
  PDF: 'PDF',
  ZIP: 'Archive',
};

export function fileTypeLabel(a: Pick<AttachmentMeta, 'name' | 'mime'>): string {
  const ext = a.name.includes('.') ? a.name.slice(a.name.lastIndexOf('.') + 1).toUpperCase() : '';
  if (ext) return own(KIND_LABEL, ext) ?? ext;
  if (a.mime.startsWith('text/')) return 'Text';
  return a.mime.split('/').pop()?.toUpperCase() || 'File';
}

function iconFor(a: AttachmentMeta): LucideIcon {
  const n = a.name.toLowerCase();
  if (n.endsWith('.json')) return FileJson;
  if (/\.(zip|tar|gz|tgz|7z)$/.test(n)) return FileArchive;
  if (/\.(ts|tsx|js|jsx|rs|py|go|c|cpp|h|java|kt|swift|rb|php|cs|sh|ps1|toml|ya?ml)$/.test(n)) return FileCode;
  return FileText;
}

/** File attachment chip: type tile, name, "JSON · 1.8 MB" (DESIGN.md §6.7). Lane "transcript". */
export function FileChip({ attachment }: { attachment: AttachmentMeta }) {
  const Icon = iconFor(attachment);
  return (
    <div className="tx-file-chip" title={attachment.source_path ?? attachment.name}>
      <span className="tx-file-icon" aria-hidden>
        <Icon size={16} strokeWidth={1.75} />
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="tx-file-name">{attachment.name}</span>
        <span className="tx-file-meta tnum">
          {fileTypeLabel(attachment)} · {formatBytes(attachment.size)}
        </span>
      </span>
    </div>
  );
}
