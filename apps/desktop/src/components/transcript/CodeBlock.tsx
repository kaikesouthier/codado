import { memo, useEffect, useMemo, useState } from 'react';
import { getCachedHighlight, highlight, normalizeLang, type HighlightLines, type HighlightToken } from '@/lib/highlight';
import { RunButton } from '../terminal/RunButton';
import { runnable } from '../terminal/runnable';
import { useTranscript } from './context';
import { CopyButton } from './CopyButton';

export interface CodeBlockProps {
  lang: string;
  /** Fence info after the language (often a file path). */
  meta?: string;
  code: string;
  /** Closed fence (or final): highlight in the worker. Open: plain mono, same metrics. */
  closed: boolean;
}

/**
 * Highlighted lines for closed code (Shiki tokens from the worker, cached by lang + code); null
 * while streaming or before the worker answers. Tokens carry CSS-variable colors (both themes).
 */
export function useHighlight(code: string, lang: string, enabled: boolean): HighlightLines | null {
  const l = normalizeLang(lang);
  const [lines, setLines] = useState<HighlightLines | null>(() => (enabled ? getCachedHighlight(code, l) ?? null : null));
  useEffect(() => {
    if (!enabled || l === 'text') return setLines(null);
    const cached = getCachedHighlight(code, l);
    if (cached) return setLines(cached);
    setLines(null);
    const job = highlight(code, l);
    let alive = true;
    job.promise.then((r) => alive && setLines(r)).catch(() => {});
    return () => {
      alive = false;
      job.cancel();
    };
  }, [code, l, enabled]);
  return lines;
}

export function TokenSpans({ tokens }: { tokens: readonly HighlightToken[] }) {
  return (
    <>
      {tokens.map((t, j) =>
        t.color || t.italic || t.bold ? (
          <span key={j} style={{ color: t.color, fontStyle: t.italic ? 'italic' : undefined, fontWeight: t.bold ? 700 : undefined }}>
            {t.content}
          </span>
        ) : (
          t.content
        ),
      )}
    </>
  );
}

/**
 * Code block (DESIGN.md §6.8): sunken, radius 10, 34 px head (language · file path · Copy), body
 * 12.5/1.6 mono with horizontal scroll (never wraps), Shiki tokens once the fence is closed and
 * plain mono with identical metrics while streaming (no height change on swap). Lane "transcript".
 */
export const CodeBlock = memo(function CodeBlock({ lang, meta, code, closed }: CodeBlockProps) {
  const lines = useHighlight(code, lang, closed);
  const label = lang || 'text';
  const { sessionId } = useTranscript();
  const run = useMemo(() => (closed && sessionId ? runnable(lang, meta, code) : null), [closed, sessionId, lang, meta, code]);
  return (
    <div className="tx-codeblock">
      <div className="tx-codeblock-head">
        <span className="tx-codeblock-lang">{label}</span>
        {meta ? (
          <>
            <span aria-hidden className="text-faint">
              ·
            </span>
            <span className="tx-codeblock-path" title={meta}>
              {meta}
            </span>
          </>
        ) : null}
        <span className="ml-auto flex flex-none items-center">
          {run && sessionId ? <RunButton sessionId={sessionId} run={run} /> : null}
          <CopyButton text={code} label="Copy code" />
        </span>
      </div>
      <pre className="tx-codeblock-body">
        <code>
          {lines
            ? lines.map((line, i) => (
                <span key={i}>
                  <TokenSpans tokens={line} />
                  {i < lines.length - 1 ? '\n' : null}
                </span>
              ))
            : code}
        </code>
      </pre>
    </div>
  );
});
