import { ArrowLeft } from 'lucide-react';
import type { KeyboardEvent } from 'react';
import { useConnection, useDaemonRestartPlan, useProviders } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { useUpdateState } from '@/lib/updates';
import { BrandMark, Kbd, cx } from '../common';
import { SETTINGS_SECTION_KEY, setMainView, useSettingsSection, type SettingsSection } from '../app/route';
import { keyRejected } from '../models/catalog';
import { restartTargetLabel } from './RestartDaemonRow';
import { SETTINGS_GROUPS } from './settingsIndex';

/** Pages whose rows match the current search (null: no search). Set by SettingsPage. */
export const SETTINGS_MATCHES_KEY = 'app:settings-matches';

/** Show a settings page (a nav click): its scroll starts at the top and its title takes focus. */
export function showSettingsPage(id: SettingsSection): void {
  setUiValue(SETTINGS_SECTION_KEY, id);
  setUiValue(SETTINGS_FOCUS_TITLE_KEY, Date.now());
}

/** A nav click asks the page to focus its h1 (a screen reader then announces the page). */
export const SETTINGS_FOCUS_TITLE_KEY = 'app:settings-focus-title';

/**
 * Settings nav in the sidebar column (DESIGN.md §6.19): Back to sessions · Esc, then two groups
 * named for who a setting applies to: Every client (Providers, Web search, Browser, Desktop
 * control, MCP servers, Session defaults, Memory, Safety, Daemon & about) and This app (Appearance,
 * Notifications, Keyboard). One trailing hint at most:
 * Providers "1 issue", Daemon & about "Not connected", "Update ready" or "Update available". While a search runs, pages
 * without a match dim and no item is current. Up / Down move between items.
 */
export function SettingsNav() {
  const section = useSettingsSection();
  const [matched] = useUiValue<readonly SettingsSection[] | null>(SETTINGS_MATCHES_KEY, null);
  const matches = matched ? new Set(matched) : null;
  const providers = useProviders();
  const { status } = useConnection();
  const plan = useDaemonRestartPlan();
  const update = useUpdateState();
  const bridge = getBridge();
  const issues = (providers ?? []).filter((p) => keyRejected(p) || (p.has_api_key && p.connected === false)).length;
  const searching = !!matches;

  const hint = (id: SettingsSection) => {
    if (id === 'providers' && issues) return <span className="tnum text-2xs font-medium text-danger">{issues === 1 ? '1 issue' : `${issues} issues`}</span>;
    if (id === 'daemon' && status !== 'connected') return <span className="text-2xs font-medium text-danger">Not connected</span>;
    if (id === 'daemon' && plan?.kind === 'newer') return <span title={`codado ${restartTargetLabel(plan)} is installed`} className="tnum text-2xs font-medium text-accent-text">Update ready</span>;
    if (id === 'daemon' && update?.available) return <span title={`codado ${update.available.version} is released`} className="tnum text-2xs font-medium text-accent-text">Update available</span>;
    return null;
  };

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const links = [...e.currentTarget.querySelectorAll<HTMLAnchorElement>('a[data-settings-nav]')];
    const at = links.indexOf(document.activeElement as HTMLAnchorElement);
    if (at < 0) return;
    e.preventDefault();
    links[(at + (e.key === 'ArrowDown' ? 1 : links.length - 1)) % links.length]?.focus();
  };

  return (
    <aside aria-label="Settings navigation" data-focus-zone="sidebar" className="flex w-(--sidebar-w) min-h-0 shrink-0 flex-col border-r border-border-subtle bg-app">
      <div className="drag-region flex h-(--header-h) shrink-0 items-center gap-2.5 pr-3 pl-4">
        <BrandMark size={22} />
        <span className="text-md font-semibold tracking-[-0.01em] text-fg">codado</span>
        <span className="font-mono text-2xs text-fg-3">{bridge.appVersion}</span>
      </div>
      <div className="px-2">
        <button
          type="button"
          onClick={() => setMainView('session')}
          className="flex h-8 w-full items-center gap-2.5 rounded-md px-2 text-sm text-fg-2 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg"
        >
          <ArrowLeft size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
          <span className="flex-1 text-left">Back to sessions</span>
          <Kbd keys="Esc" />
        </button>
      </div>
      <nav aria-label="Settings sections" onKeyDown={onKeyDown} className="min-h-0 flex-1 overflow-y-auto px-2 pt-1 pb-4">
        {SETTINGS_GROUPS.map((g) => (
          <div key={g.scope} role="group" aria-label={g.label}>
            <div aria-hidden className="px-2 pt-4 pb-1.5 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">
              {g.label}
            </div>
            {g.pages.map(({ id, label, icon: Icon }) => {
              const on = !searching && section === id;
              const dim = !!matches && !matches.has(id);
              return (
                <a
                  key={id}
                  href={`#settings-${id}`}
                  data-settings-nav={id}
                  aria-current={on ? 'page' : undefined}
                  onClick={(e) => {
                    e.preventDefault();
                    showSettingsPage(id);
                  }}
                  className={cx(
                    'flex h-8 items-center gap-2.5 rounded-md px-2 text-sm no-underline transition-colors duration-(--dur-fast)',
                    on ? 'bg-raised font-semibold text-fg shadow-[var(--shadow-1),var(--hl-top)]' : dim ? 'text-faint hover:bg-hover hover:text-fg-2' : 'text-fg-2 hover:bg-hover hover:text-fg',
                  )}
                >
                  <Icon size={16} strokeWidth={1.75} className={dim ? 'text-faint' : 'text-fg-3'} aria-hidden />
                  <span className="min-w-0 flex-1 truncate">{label}</span>
                  {hint(id)}
                </a>
              );
            })}
          </div>
        ))}
      </nav>
    </aside>
  );
}
