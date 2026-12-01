import type { ReactNode } from 'react';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { cx } from '../common';
import { pushToast } from '../app/toastStore';
import type { SettingsSection } from '../app/route';

/**
 * Settings card (DESIGN.md §6.19): radius 14, header with icon tile, title, one-line description
 * and an optional action; rows below separated by hairlines. `id` makes the nav scroll to it.
 */
export function SettingsCard({ id, title, description, icon, action, children, className }: { id: SettingsSection; title: string; description?: ReactNode; icon?: ReactNode; action?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section id={`settings-${id}`} data-settings-card={id} aria-labelledby={`settings-${id}-title`} className={cx('ui-card scroll-mt-6 overflow-hidden rounded-xl border border-border-subtle bg-canvas', className)}>
      <header className="flex items-start gap-3 px-4 pt-4 pb-3">
        {icon ? <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-2">{icon}</span> : null}
        <div className="min-w-0 flex-1">
          <h2 id={`settings-${id}-title`} className="m-0 text-md leading-[1.3] font-semibold text-fg">
            {title}
          </h2>
          {description ? <p className="m-0 mt-0.5 text-xs text-fg-3">{description}</p> : null}
        </div>
        {action}
      </header>
      {children}
    </section>
  );
}

/** One labelled row (reference `.set-row`): label + one-line help on the left, control on the right. */
export function SetRow({ label, help, children, column, htmlFor }: { label: ReactNode; help?: ReactNode; children?: ReactNode; column?: boolean; htmlFor?: string }) {
  return (
    <div className={cx('flex min-h-14 gap-4 border-t border-border-subtle px-4 py-3', column ? 'flex-col items-stretch gap-2.5' : 'items-center')}>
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

export type SaveState = 'idle' | 'saving' | 'saved' | 'error';
const SAVE_KEY = 'app:settings-save';
let pending = 0;

/** "All changes saved" indicator state. */
export function useSaveState(): SaveState {
  return useUiValue<SaveState>(SAVE_KEY, 'idle')[0];
}

/** Run a settings write (autosave): shows "Saving…" → "All changes saved", or a toast on failure. */
export async function saveSetting<T>(what: string, run: () => Promise<T>): Promise<T | null> {
  pending++;
  setUiValue<SaveState>(SAVE_KEY, 'saving');
  try {
    const r = await run();
    if (--pending === 0) setUiValue<SaveState>(SAVE_KEY, 'saved');
    return r;
  } catch (e) {
    pending--;
    setUiValue<SaveState>(SAVE_KEY, 'error');
    pushToast({ kind: 'error', title: `Couldn't save ${what}`, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
    return null;
  }
}

/** Notice for controls the connected daemon doesn't support yet. */
export function Unsupported({ children }: { children: ReactNode }) {
  return <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">{children}</p>;
}
