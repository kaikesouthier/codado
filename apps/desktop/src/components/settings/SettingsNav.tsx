import { ArrowLeft, Bell, Box, Earth, Info, Keyboard, Palette, Plug, Server, ShieldCheck, SlidersHorizontal, type LucideIcon } from 'lucide-react';
import { useConnection, useProviders } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { useUiValue } from '@/lib/uiState';
import { BrandMark, Kbd, cx } from '../common';
import { SETTINGS_SECTION_KEY, setMainView, type SettingsSection } from '../app/route';
import { keyRejected } from '../models/catalog';
import { configPathHint } from './GeneralSection';

export const SETTINGS_GROUPS: Array<{ label: string; items: Array<{ id: SettingsSection; label: string; icon: LucideIcon }> }> = [
  {
    label: 'Workspace',
    items: [
      { id: 'general', label: 'General', icon: SlidersHorizontal },
      { id: 'providers', label: 'Providers', icon: Plug },
      { id: 'search', label: 'Web search', icon: Earth },
      { id: 'models', label: 'Models & defaults', icon: Box },
      { id: 'permissions', label: 'Permissions', icon: ShieldCheck },
    ],
  },
  {
    label: 'App',
    items: [
      { id: 'appearance', label: 'Appearance', icon: Palette },
      { id: 'notifications', label: 'Notifications', icon: Bell },
      { id: 'keyboard', label: 'Keyboard', icon: Keyboard },
      { id: 'daemon', label: 'Daemon & SSH', icon: Server },
      { id: 'about', label: 'About', icon: Info },
    ],
  },
];

let spyPausedUntil = 0;

/** Whether the scroll spy should leave the nav alone (a nav click is scrolling the page). */
export function scrollSpyPaused(): boolean {
  return Date.now() < spyPausedUntil;
}

function prefersReducedMotion(): boolean {
  if (typeof document !== 'undefined' && document.documentElement.dataset.motion === 'reduce') return true;
  return typeof matchMedia !== 'undefined' && matchMedia('(prefers-reduced-motion: reduce)').matches;
}

/**
 * Scroll the settings page to a card. The two-column grid puts a left card at the top too, so the
 * scroll spy pauses while the page scrolls and the clicked item stays current.
 */
export function scrollToSection(id: SettingsSection): void {
  spyPausedUntil = Date.now() + 1200;
  document.getElementById(`settings-${id}`)?.scrollIntoView({ block: 'start', behavior: prefersReducedMotion() ? 'auto' : 'smooth' });
}

/**
 * Settings nav in the sidebar column (DESIGN.md §6.19): Back to sessions · Esc; Workspace: General,
 * Providers, Web search, Models & defaults, Permissions; App: Appearance, Notifications, Keyboard, Daemon & SSH,
 * About; footer with the daemon version and the config path.
 */
export function SettingsNav() {
  const [section, setSection] = useUiValue<SettingsSection>(SETTINGS_SECTION_KEY, 'general');
  const providers = useProviders();
  const { info } = useConnection();
  const bridge = getBridge();
  const issues = (providers ?? []).filter((p) => keyRejected(p) || (p.has_api_key && p.connected === false)).length;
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
      <nav aria-label="Settings sections" className="min-h-0 flex-1 overflow-y-auto px-2 pt-1 pb-4">
        {SETTINGS_GROUPS.map((g) => (
          <div key={g.label}>
            <div className="px-2 pt-4 pb-1.5 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">{g.label}</div>
            {g.items.map(({ id, label, icon: Icon }) => {
              const on = section === id;
              return (
                <a
                  key={id}
                  href={`#settings-${id}`}
                  aria-current={on ? 'page' : undefined}
                  onClick={(e) => {
                    e.preventDefault();
                    setSection(id);
                    scrollToSection(id);
                  }}
                  className={cx(
                    'flex h-8 items-center gap-2.5 rounded-md px-2 text-sm no-underline transition-colors duration-(--dur-fast)',
                    on ? 'bg-raised font-semibold text-fg shadow-[var(--shadow-1),var(--hl-top)]' : 'text-fg-2 hover:bg-hover hover:text-fg',
                  )}
                >
                  <Icon size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
                  <span className="flex-1">{label}</span>
                  {id === 'providers' && issues ? (
                    <span className="tnum text-2xs font-medium text-danger">
                      {issues} {issues === 1 ? 'issue' : 'issues'}
                    </span>
                  ) : null}
                </a>
              );
            })}
          </div>
        ))}
      </nav>
      <div className="tnum shrink-0 border-t border-border-subtle px-4 py-3 text-2xs leading-[1.5] text-fg-3">
        {info.daemon ? `Daemon ${info.daemon.version} · protocol ${info.daemon.protocol_version}` : 'Daemon not connected'}
        <br />
        <code className="text-[10.5px] text-fg-2">{configPathHint(bridge.platform)}</code>
      </div>
    </aside>
  );
}
