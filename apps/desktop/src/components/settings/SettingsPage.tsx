import { Check, Search, X } from 'lucide-react';
import { useEffect, useRef, useState, type ComponentType } from 'react';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { IconButton, Kbd, Spinner } from '../common';
import { SETTINGS_SCROLL_KEY, SETTINGS_SECTION_KEY, setMainView, type SettingsSection } from '../app/route';
import { WindowControls } from '../app/WindowControls';
import { AboutSection } from './AboutSection';
import { AppearanceSection } from './AppearanceSection';
import { DaemonSection } from './DaemonSection';
import { DefaultsSection } from './DefaultsSection';
import { GeneralSection } from './GeneralSection';
import { KeyboardSection } from './KeyboardSection';
import { NotificationsSection } from './NotificationsSection';
import { PermissionsSection } from './PermissionsSection';
import { ProvidersSection } from './ProvidersSection';
import { SearchSection } from './SearchSection';
import { useSaveState } from './SettingsCard';
import { scrollSpyPaused, scrollToSection } from './SettingsNav';

interface CardDef {
  id: SettingsSection;
  Card: ComponentType;
  /** Words "Search settings" matches. */
  keywords: string;
}

const LEFT: CardDef[] = [
  { id: 'providers', Card: ProvidersSection, keywords: 'providers api key keys deepseek openrouter glm z.ai openai compatible base url test connection' },
  { id: 'search', Card: SearchSection, keywords: 'web search engines api key keys serper google deepseek brave tavily exa searxng github bing duckduckgo merge all at once fallback cost' },
  { id: 'models', Card: DefaultsSection, keywords: 'models defaults model reasoning effort thinking new session resume start' },
  { id: 'permissions', Card: PermissionsSection, keywords: 'permissions permission mode auto accept edits ask writes read-only allow rules risky' },
  { id: 'general', Card: GeneralSection, keywords: 'general title bar window frame config file toml' },
];
const RIGHT: CardDef[] = [
  { id: 'appearance', Card: AppearanceSection, keywords: 'appearance theme dark light ink paper system font serif sans density compact size zoom code reading reduce motion animation' },
  { id: 'notifications', Card: NotificationsSection, keywords: 'notifications notify permission finished errors rate limits stalls quiet hours' },
  { id: 'daemon', Card: DaemonSection, keywords: 'daemon ssh host remote pid version uptime' },
  { id: 'keyboard', Card: KeyboardSection, keywords: 'keyboard shortcuts keys hotkeys' },
  { id: 'about', Card: AboutSection, keywords: 'about version platform' },
];

export function matchesSettings(keywords: string, query: string): boolean {
  const q = query.trim().toLowerCase();
  return !q || q.split(/\s+/).every((w) => keywords.includes(w));
}

/**
 * Settings (DESIGN.md §6.19): full page in the main area (the sidebar becomes the settings nav).
 * Header "Settings / Applies to every client of this daemon" + "Search settings" (Ctrl F); body
 * max 1104 px, two-column card grid (1.08fr / 1fr). Changes apply immediately; "All changes saved"
 * confirms autosave. Esc goes back to sessions.
 */
export function SettingsPage() {
  const [query, setQuery] = useState('');
  const save = useSaveState();
  const searchRef = useRef<HTMLInputElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
        return;
      }
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      if (document.querySelector('[role="dialog"],[role="menu"],[role="listbox"]')) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA') && (t as HTMLInputElement).value) return;
      setMainView('session');
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  // openSettings('providers') etc.: bring that card into view (also when already on this page).
  const [scrollReq] = useUiValue<{ section: SettingsSection; at: number } | null>(SETTINGS_SCROLL_KEY, null);
  useEffect(() => {
    if (!scrollReq || scrollReq.section === 'general') return;
    requestAnimationFrame(() => scrollToSection(scrollReq.section));
  }, [scrollReq]);

  // Scroll spy: the nav follows the card at the top of the page.
  useEffect(() => {
    const root = bodyRef.current;
    if (!root || typeof IntersectionObserver === 'undefined') return;
    const io = new IntersectionObserver(
      (entries) => {
        if (scrollSpyPaused()) return;
        const top = entries.filter((e) => e.isIntersecting).sort((a, b) => a.boundingClientRect.top - b.boundingClientRect.top)[0];
        const id = top?.target.getAttribute('data-settings-card') as SettingsSection | null;
        if (id) setUiValue(SETTINGS_SECTION_KEY, id);
      },
      { root, rootMargin: '0px 0px -70% 0px' },
    );
    root.querySelectorAll('[data-settings-card]').forEach((el) => io.observe(el));
    return () => io.disconnect();
  }, [query]);

  const left = LEFT.filter((c) => matchesSettings(c.keywords, query));
  const right = RIGHT.filter((c) => matchesSettings(c.keywords, query));

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-canvas">
      <header className="drag-region flex h-(--header-h) shrink-0 items-center gap-3 border-b border-border-subtle bg-canvas pl-6">
        <div className="min-w-0 flex-1">
          <div className="text-md leading-5 font-semibold text-fg">Settings</div>
          <div className="truncate text-xs text-fg-3">Applies to every client of this daemon</div>
        </div>
        <label className="no-drag flex h-8 w-65 shrink-0 items-center gap-2 rounded-md border border-border bg-sunken pr-1.5 pl-2.5 text-sm text-fg-3 focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-focus">
          <Search size={14} strokeWidth={1.75} aria-hidden />
          <input
            ref={searchRef}
            aria-label="Search settings"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && query) {
                e.preventDefault();
                setQuery('');
              }
            }}
            placeholder="Search settings"
            className="min-w-0 flex-1 bg-transparent text-fg outline-none placeholder:text-fg-3"
          />
          {query ? (
            <IconButton label="Clear search" size={24} noTooltip onClick={() => setQuery('')}>
              <X size={13} strokeWidth={1.75} />
            </IconButton>
          ) : (
            <Kbd keys="Ctrl+F" />
          )}
        </label>
        <WindowControls />
      </header>
      <div ref={bodyRef} className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-276 px-8 pt-6 pb-10">
          <div className="mb-5 flex items-end justify-between gap-4">
            <div>
              <h1 className="m-0 font-display text-xl leading-[1.2] font-semibold text-fg">Settings</h1>
              <p className="m-0 mt-1 text-sm text-fg-3">Providers, defaults for new sessions, how codado looks and when it interrupts you.</p>
            </div>
            <span role="status" className="inline-flex shrink-0 items-center gap-1.5 text-xs text-fg-3">
              {save === 'saving' ? (
                <>
                  <Spinner size={11} decorative /> Saving…
                </>
              ) : save === 'error' ? (
                <span className="text-danger">Some changes weren't saved</span>
              ) : (
                <>
                  <Check size={13} strokeWidth={2} className="text-ok" aria-hidden /> All changes saved
                </>
              )}
            </span>
          </div>
          {left.length || right.length ? (
            <div className="ui-settings-grid grid items-start gap-4">
              <div className="grid min-w-0 gap-4">
                {left.map(({ id, Card }) => (
                  <Card key={id} />
                ))}
              </div>
              <div className="grid min-w-0 gap-4">
                {right.map(({ id, Card }) => (
                  <Card key={id} />
                ))}
              </div>
            </div>
          ) : (
            <p className="m-0 py-16 text-center text-sm text-fg-3">No setting matches “{query}”.</p>
          )}
        </div>
      </div>
    </div>
  );
}
