import { AppWindow, Share2 } from 'lucide-react';
import type { ReactNode } from 'react';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { Tag, Tooltip, cx } from '../common';
import { pushToast } from '../app/toastStore';

/**
 * Settings card (DESIGN.md §6.19): radius 14 on the canvas. It has a header (title, one-line
 * description, optional action on the right) only when its page has more than one card; a page's
 * only card starts with its rows, because the page title already names it.
 */
export function SettingsCard({ id, title, description, action, children, className }: { id?: string; title?: string; description?: ReactNode; action?: ReactNode; children: ReactNode; className?: string }) {
  const headed = !!title;
  return (
    <section
      id={id ? `settings-${id}` : undefined}
      aria-labelledby={headed && id ? `settings-${id}-title` : undefined}
      className={cx('ui-card overflow-hidden rounded-xl border border-border-subtle bg-canvas', !headed && '[&>*:first-child]:border-t-0', className)}
    >
      {headed ? (
        <header className="flex items-start gap-3 px-4 pt-3.5 pb-3">
          <div className="min-w-0 flex-1">
            <h2 id={id ? `settings-${id}-title` : undefined} className="m-0 text-md leading-[1.3] font-semibold text-fg">
              {title}
            </h2>
            {description ? <p className="m-0 mt-0.5 text-xs text-fg-3">{description}</p> : null}
          </div>
          {action}
        </header>
      ) : null}
      {children}
    </section>
  );
}

/**
 * One labelled row (reference `.set-row`): label + one-line help on the left, control on the
 * right. `row` names it for search results and deep links (`#settings-row-<row>`).
 */
export function SetRow({ row, label, help, children, column, htmlFor, className }: { row?: string; label: ReactNode; help?: ReactNode; children?: ReactNode; column?: boolean; htmlFor?: string; className?: string }) {
  return (
    <div
      id={row ? `settings-row-${row}` : undefined}
      data-settings-row={row}
      className={cx('flex min-h-14 gap-4 border-t border-border-subtle px-4 py-3', column ? 'flex-col items-stretch gap-2.5' : 'items-center', className)}
    >
      <div className="min-w-0 flex-1">
        {htmlFor ? (
          <label htmlFor={htmlFor} className="block text-sm font-semibold text-fg">
            {label}
          </label>
        ) : (
          <b className="block text-sm font-semibold text-fg">{label}</b>
        )}
        {help ? <span className="mt-px block text-xs text-fg-3">{help}</span> : null}
      </div>
      {children}
    </div>
  );
}

export type SettingsScope = 'shared' | 'app';

const SCOPE: Record<SettingsScope, { label: string; tip: string; icon: ReactNode }> = {
  shared: {
    label: 'Every client',
    tip: 'Saved by the daemon in config.toml. The desktop app, the TUI and the CLI all use it.',
    icon: <Share2 size={12} strokeWidth={1.75} aria-hidden />,
  },
  app: {
    label: 'This app only',
    tip: 'Saved on this computer. Other codado clients are not affected.',
    icon: <AppWindow size={12} strokeWidth={1.75} aria-hidden />,
  },
};

/** "Every client" / "This app only": where a page's settings are saved (tooltip says it in full). */
export function ScopeTag({ scope }: { scope: SettingsScope }) {
  const s = SCOPE[scope];
  return (
    <Tooltip content={s.tip}>
      <span tabIndex={0} aria-label={`${s.label}: ${s.tip}`} className="inline-flex rounded-xs focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus">
        <Tag tone="outline">
          {s.icon}
          {s.label}
        </Tag>
      </span>
    </Tooltip>
  );
}

/** Page head: h1 (the nav label) with the scope tag on its line, and one purpose line. */
export function PageHead({ title, purpose, scope, headingRef }: { title: string; purpose: ReactNode; scope?: SettingsScope; headingRef?: React.Ref<HTMLHeadingElement> }) {
  return (
    <div className="mb-5">
      <div className="flex items-center justify-between gap-4">
        <h1 ref={headingRef} tabIndex={-1} className="m-0 font-display text-xl leading-[1.2] font-semibold text-fg outline-none">
          {title}
        </h1>
        {scope ? <ScopeTag scope={scope} /> : null}
      </div>
      <p className="m-0 mt-1 text-sm text-fg-3">{purpose}</p>
    </div>
  );
}

export type SaveState = 'idle' | 'saving' | 'saved' | 'error';
const SAVE_KEY = 'app:settings-save';
let pending = 0;

/** "All changes saved" indicator state. */
export function useSaveState(): SaveState {
  return useUiValue<SaveState>(SAVE_KEY, 'idle')[0];
}

/**
 * Run a settings write (autosave): shows "Saving…" → "All changes saved", or a toast on failure.
 * With `onError` the failure's message goes there instead of a toast (an editor that shows it inline).
 */
export async function saveSetting<T>(what: string, run: () => Promise<T>, onError?: (message: string) => void): Promise<T | null> {
  pending++;
  setUiValue<SaveState>(SAVE_KEY, 'saving');
  try {
    const r = await run();
    if (--pending === 0) setUiValue<SaveState>(SAVE_KEY, 'saved');
    return r;
  } catch (e) {
    pending--;
    setUiValue<SaveState>(SAVE_KEY, 'error');
    const message = e instanceof Error ? e.message : String(e);
    if (onError) onError(message);
    else pushToast({ kind: 'error', title: `Couldn't save ${what}`, body: message, ttl: 8000 });
    return null;
  }
}

/** Notice for controls the connected daemon doesn't support yet. */
export function Unsupported({ children }: { children: ReactNode }) {
  return <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">{children}</p>;
}
