import { ChevronRight } from 'lucide-react';
import type { ProviderStatus } from '@/lib/protocol/types';
import { ProviderTile, cx } from '../common';
import { providerHealth } from './catalog';

/** Hostname of a provider base URL, plus "coding plan" for z.ai's coding endpoint. */
export function providerHost(baseUrl: string | null | undefined): string | null {
  if (!baseUrl) return null;
  try {
    const u = new URL(baseUrl);
    return `${u.hostname}${/\/coding\//.test(u.pathname) ? ' · coding plan' : ''}`;
  } catch {
    return baseUrl;
  }
}

/**
 * Provider group header (DESIGN.md §6.15): tile · name · host (mono) · health on the right
 * ("● Connected · 142 ms", amber "Rate limited · resets in 4m", red "Key rejected (401) · 4 models
 * hidden · Fix key", "Not configured · 5 models hidden · Add key"). `action` is set when the group
 * is collapsed to this header (its models cannot run).
 */
export function ProviderGroup({
  provider,
  label,
  host,
  status,
  now,
  hiddenCount,
  action = null,
  onFixKey,
}: {
  provider: string;
  label: string;
  host: string | null;
  status: ProviderStatus | null;
  now: number;
  hiddenCount: number;
  action?: 'fix' | 'add' | null;
  onFixKey(): void;
}) {
  const h = providerHealth(status, now);
  const act = action ?? (h.tone === 'danger' && hiddenCount ? 'fix' : null);
  return (
    <div role="presentation" className="mt-1 flex h-8.5 items-center gap-2 px-2 text-xs whitespace-nowrap text-fg-3">
      <ProviderTile provider={provider} />
      <b className="text-sm font-semibold text-fg">{label}</b>
      {host ? <span className="truncate font-mono text-code-sm leading-none">{host}</span> : null}
      <span className={cx('ml-auto inline-flex items-center gap-1.5', h.tone === 'warn' && 'text-warn', h.tone === 'danger' && 'text-danger')}>
        <span aria-hidden className={cx('size-1.5 rounded-full', h.tone === 'ok' ? 'bg-ok' : h.tone === 'warn' ? 'bg-st-attn' : h.tone === 'danger' ? 'bg-st-error' : 'bg-st-idle')} />
        {h.text}
        {act && hiddenCount ? ` · ${hiddenCount} ${hiddenCount === 1 ? 'model' : 'models'} hidden` : null}
        {act || h.tone === 'danger' ? (
          <>
            {' · '}
            <button type="button" onClick={onFixKey} className="-mr-1.5 inline-flex h-6 items-center rounded-sm px-1.5 font-semibold text-accent-text underline underline-offset-2 hover:bg-hover">
              {act === 'add' ? 'Add key' : 'Fix key'}
            </button>
          </>
        ) : null}
      </span>
    </div>
  );
}

/** "2 more: GLM-5.2, GLM-4.7" (expands the folded rows). */
export function FoldedRow({ names, onExpand }: { names: string[]; onExpand(): void }) {
  return (
    <button type="button" onClick={onExpand} className="flex min-h-8.5 w-full items-center gap-2 rounded-md px-2 text-left text-xs text-fg-3 hover:bg-hover hover:text-fg-2">
      <ChevronRight size={12} strokeWidth={2} aria-hidden />
      {names.length} more: {names.join(', ')}
    </button>
  );
}
