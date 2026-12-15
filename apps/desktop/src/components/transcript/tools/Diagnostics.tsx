import { CircleX, ShieldAlert, TriangleAlert } from 'lucide-react';
import { useState } from 'react';
import { updateConfigFrom, useConfig } from '@/lib/api';
import type { DiagnosticItem, DiagnosticsMetadata, EditMetadata, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf } from '@/lib/tools';
import { cx } from '../../common';

/**
 * `metadata.diagnostics` of a completed `edit` / `write`: what the language server said about the
 * changed file (docs/LSP_PLAN.md). `null` when no server ran.
 */
export function diagnosticsOf(part: ToolCallPart): DiagnosticsMetadata | null {
  if (part.name !== 'edit' && part.name !== 'write') return null;
  const d = metadataOf<EditMetadata>(part).diagnostics;
  return d && typeof d === 'object' && typeof d.status === 'string' ? d : null;
}

/** The errors the check found (0 while it has no result). */
export function diagnosticErrors(d: DiagnosticsMetadata | null): number {
  return d && (d.status === 'ok' || d.status === 'partial') && typeof d.errors === 'number' ? d.errors : 0;
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? '' : 's'}`;

/** "1 error", "2 errors and 1 warning", "no errors". */
export function diagnosticsSummary(d: DiagnosticsMetadata): string {
  const errors = d.errors ?? 0;
  const warnings = d.warnings ?? 0;
  if (!errors && !warnings) return 'no errors';
  if (!warnings) return plural(errors, 'error');
  if (!errors) return plural(warnings, 'warning');
  return `${plural(errors, 'error')} and ${plural(warnings, 'warning')}`;
}

/** Whether `dir` is `root` or a folder above it (case-insensitive on Windows paths). */
export function covers(dir: string, root: string): boolean {
  const win = /^[a-z]:[\\/]|^\\\\/i.test(root);
  const norm = (p: string) => {
    const s = p.replace(/[\\/]+$/, '').replace(/\\/g, '/');
    return win ? s.toLowerCase() : s;
  };
  const d = norm(dir);
  const r = norm(root);
  return !!d && (r === d || r.startsWith(`${d}/`));
}

/** Header badge of an edit card: the errors, when the server found some. */
export function DiagnosticsBadge({ d }: { d: DiagnosticsMetadata }) {
  const n = diagnosticErrors(d);
  if (!n) return null;
  return (
    <span className="tx-exit is-bad" title={`${d.server ?? 'The language server'}: ${diagnosticsSummary(d)}`}>
      {plural(n, 'error')}
    </span>
  );
}

function Item({ item, file }: { item: DiagnosticItem; file: string | undefined }) {
  const error = item.severity === 'error';
  const where = item.path && item.path !== file ? `${item.path}:${item.line}:${item.column}` : `${item.line}:${item.column}`;
  return (
    <li className={cx('tx-diag-item', error ? 'is-error' : 'is-warning')}>
      {error ? <CircleX size={12} strokeWidth={2} aria-label="error" /> : <TriangleAlert size={12} strokeWidth={2} aria-label="warning" />}
      <span className="tx-diag-where tnum">{where}</span>
      <span className="tx-diag-msg">
        {item.message}
        {item.code ? <span className="tx-diag-code"> {item.code}</span> : null}
      </span>
    </li>
  );
}

/** "Trust folder": adds the server's workspace to `[lsp] trusted_dirs`. */
function TrustButton({ root }: { root: string }) {
  const config = useConfig();
  const [state, setState] = useState<'idle' | 'saving' | 'failed'>('idle');
  const dirs = config?.lsp?.trusted_dirs;
  if (!dirs) return null;
  if (dirs.some((d) => covers(d, root))) return <span className="tx-diag-note">Trusted: the next edit gets checked.</span>;
  const trust = () => {
    setState('saving');
    // Added to the list as the daemon has it now (a folder added by hand meanwhile stays).
    updateConfigFrom((c) => {
      const current = c.lsp?.trusted_dirs ?? [];
      return current.some((d) => covers(d, root)) ? null : { lsp: { trusted_dirs: [...current, root] } };
    }).then(
      () => setState('idle'),
      () => setState('failed'),
    );
  };
  return (
    <button
      type="button"
      className="tx-ghost-btn"
      onClick={trust}
      disabled={state === 'saving'}
      title={`Let language servers run in ${root}: they run its code, and the agent's own edits there can make them run it`}
    >
      <ShieldAlert size={12} strokeWidth={1.75} aria-hidden />
      {state === 'failed' ? 'Trust failed, retry' : 'Trust folder'}
    </button>
  );
}

/** Under the diff of an edit card: the server's verdict, its errors and warnings. */
export function DiagnosticsPanel({ d }: { d: DiagnosticsMetadata }) {
  const server = d.server || 'The language server';
  const items = d.items ?? [];
  const others = (d.other_files ?? []).filter((f) => f.errors > 0);
  const elsewhere = others.length ? `; ${plural(others.reduce((n, f) => n + f.errors, 0), 'error')} in ${plural(others.length, 'other file')}` : '';
  let line: string;
  switch (d.status) {
    case 'ok':
      line = `${server}: ${diagnosticsSummary(d)}${elsewhere}`;
      break;
    case 'partial':
      line = `${server}: ${diagnosticsSummary(d)}${elsewhere} so far, still checking${d.detail ? ` (${d.detail})` : ''}`;
      break;
    case 'loading':
      line = d.detail
        ? `${server} is still loading the project (${d.detail}): no results for this edit yet`
        : `${server} sent no results for this edit in time`;
      break;
    case 'untrusted':
      // No `root`: codado offers no folder to trust (the home folder, one above it, a drive root).
      line = d.root
        ? `${server} can check this file once you trust ${d.root}. It runs the project's code (build scripts, proc macros, the project's own TypeScript), and once the folder is trusted the agent's own edits there can make it run that code, in every mode.`
        : `${server} can't check this file: ${d.detail ?? 'its folder cannot be trusted'}.`;
      break;
    case 'unavailable':
      line = `${server} isn't working${d.detail ? `: ${d.detail}` : ''}`;
      break;
    default:
      return null;
  }
  return (
    <div className="tx-diag" role="group" aria-label="Language server diagnostics">
      <div className="tx-diag-head">
        <span className={cx('tx-diag-line', (diagnosticErrors(d) > 0 || !!elsewhere) && 'is-bad')}>{line}</span>
        {d.status === 'untrusted' && d.root ? <TrustButton root={d.root} /> : null}
      </div>
      {items.length ? (
        <ul className="tx-diag-list selectable">
          {items.map((item, i) => (
            <Item key={`${item.path}:${item.line}:${item.column}:${i}`} item={item} file={d.path} />
          ))}
        </ul>
      ) : null}
      {d.truncated ? <div className="tx-diag-note">Only the first {items.length} are listed.</div> : null}
    </div>
  );
}
