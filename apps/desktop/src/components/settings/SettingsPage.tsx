import { Check, ChevronRight, Search, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState, type ComponentType, type KeyboardEvent } from 'react';
import { useConfig, useProviders } from '@/lib/api';
import { providerTile } from '@/lib/format';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { Button, IconButton, Kbd, Spinner } from '../common';
import { SETTINGS_REQUEST_KEY, openSettings, setMainView, useSettingsSection, type SettingsRequest, type SettingsSection } from '../app/route';
import { WindowControls } from '../app/WindowControls';
import { AppearanceSection } from './AppearanceSection';
import { BrowserSection } from './BrowserSection';
import { ConfigNotices } from './ConfigNotices';
import { DaemonSection } from './DaemonSection';
import { DefaultsSection } from './DefaultsSection';
import { DesktopSection } from './DesktopSection';
import { KeyboardSection, SHORTCUTS } from './KeyboardSection';
import { McpSection, useMcpServerNames } from './McpSection';
import { AgentTypesSection } from './AgentTypesSection';
import { MemorySection } from './MemorySection';
import { NotificationsSection } from './NotificationsSection';
import { ProvidersSection } from './ProvidersSection';
import { SafetySection } from './SafetySection';
import { SearchSection, useSearchEngineNames } from './SearchSection';
import { PageHead, ScopeTag, useSaveState } from './SettingsCard';
import { SETTINGS_FOCUS_TITLE_KEY, SETTINGS_MATCHES_KEY } from './SettingsNav';
import { SETTINGS_ROWS, searchSettings, settingsPage, type SettingsRowEntry } from './settingsIndex';

export { matchesSettings } from './settingsIndex';

const PAGES: Record<SettingsSection, ComponentType> = {
  providers: ProvidersSection,
  search: SearchSection,
  browser: BrowserSection,
  desktop: DesktopSection,
  mcp: McpSection,
  defaults: DefaultsSection,
  agents: AgentTypesSection,
  memory: MemorySection,
  safety: SafetySection,
  daemon: DaemonSection,
  appearance: AppearanceSection,
  notifications: NotificationsSection,
  keyboard: KeyboardSection,
};

/** Scroll a row into view and flash it once (the scroll alone under Reduce motion). */
export function flashRow(row: string): boolean {
  const el = document.getElementById(`settings-row-${row}`);
  if (!el) return false;
  el.scrollIntoView({ block: 'center' });
  el.classList.add('ui-row-flash');
  el.removeAttribute('data-flash');
  setTimeout(() => el.setAttribute('data-flash', 'off'), 900);
  setTimeout(() => {
    el.classList.remove('ui-row-flash');
    el.removeAttribute('data-flash');
  }, 1600);
  return true;
}

/** Every row a search can find: the fixed ones plus providers, engines and shortcuts by name. */
function useSearchRows(): SettingsRowEntry[] {
  const config = useConfig();
  const providers = useProviders();
  const engines = useSearchEngineNames();
  const mcpServers = useMcpServerNames();
  return useMemo(() => {
    const ids = new Set([...Object.keys(config?.providers ?? {}), ...(providers ?? []).map((p) => p.id)]);
    const dynamic: SettingsRowEntry[] = [];
    for (const id of ids) {
      const c = config?.providers[id];
      dynamic.push({ section: 'providers', row: `provider-${id}`, label: providerTile(id).label, help: (c?.base_url ?? '').replace(/^https?:\/\//, '') || 'Model provider', keywords: `${id} api key provider` });
    }
    for (const e of engines) dynamic.push({ section: 'search', row: `engine-${e.id}`, label: e.name, help: 'Web search engine', keywords: `${e.id} api key search engine` });
    for (const name of mcpServers) dynamic.push({ section: 'mcp', row: `mcp-${name}`, label: name, help: 'MCP server', keywords: `${name} mcp server tools` });
    SHORTCUTS.forEach((g) =>
      g.rows.forEach(([keys, action], i) => dynamic.push({ section: 'keyboard', row: `shortcut-${g.scope.toLowerCase()}-${i}`, label: action, help: `${g.scope} · ${keys}`, keywords: `shortcut key hotkey ${keys.replace(/\+/g, ' ')}` })),
    );
    const order = new Map(SETTINGS_ROWS.map((r, i) => [r.section, i]));
    return [...SETTINGS_ROWS, ...dynamic].sort((a, b) => (order.get(a.section) ?? 0) - (order.get(b.section) ?? 0));
  }, [config, providers, engines, mcpServers]);
}

/**
 * Settings (DESIGN.md §6.19): full page in the main area (the sidebar becomes the settings nav).
 * One page per nav item, in one centered column: header bar "Settings" · save status · "Search
 * settings" (Ctrl F), then the page title with its scope tag and purpose line, then its cards. A
 * search lists matching rows from every page; a result opens its page and flashes the row.
 * Changes apply immediately; Esc goes back to sessions.
 */
export function SettingsPage() {
  const [query, setQuery] = useState('');
  const section = useSettingsSection();
  const page = settingsPage(section);
  const save = useSaveState();
  const searchRef = useRef<HTMLInputElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const rows = useSearchRows();
  const results = useMemo(() => searchSettings(rows, query), [rows, query]);
  const Page = PAGES[section];

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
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

  // The nav dims pages without a match while a search runs.
  useEffect(() => {
    setUiValue<readonly SettingsSection[] | null>(SETTINGS_MATCHES_KEY, query.trim() ? results.map((r) => r.page.id) : null);
  }, [query, results]);
  useEffect(() => () => setUiValue(SETTINGS_MATCHES_KEY, null), []);

  // A page opens at its top.
  useEffect(() => {
    bodyRef.current?.scrollTo({ top: 0 });
  }, [section]);

  // A nav click: the search gives way to the page, whose title takes focus.
  const [focusTitleAt] = useUiValue<number>(SETTINGS_FOCUS_TITLE_KEY, 0);
  const seenFocus = useRef(focusTitleAt);
  useEffect(() => {
    if (focusTitleAt === seenFocus.current) return;
    seenFocus.current = focusTitleAt;
    setQuery('');
    requestAnimationFrame(() => titleRef.current?.focus({ preventScroll: true }));
  }, [focusTitleAt]);

  // openSettings(section, row) and search results: show the row once the page has rendered it.
  const [request] = useUiValue<SettingsRequest | null>(SETTINGS_REQUEST_KEY, null);
  const seenRequest = useRef(request?.at ?? 0);
  useEffect(() => {
    if (!request || request.at === seenRequest.current) return;
    seenRequest.current = request.at;
    setQuery('');
    const row = request.row;
    if (!row) return;
    let tries = 0;
    const attempt = () => {
      if (flashRow(row) || ++tries > 20) return;
      setTimeout(attempt, 50);
    };
    requestAnimationFrame(attempt);
  }, [request]);

  const searching = !!query.trim();

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-canvas">
      <header className="drag-region flex h-(--header-h) shrink-0 items-center gap-3 border-b border-border-subtle bg-canvas pl-6">
        <div className="min-w-0 flex-1 text-md leading-5 font-semibold text-fg">Settings</div>
        <span role="status" className="no-drag inline-flex shrink-0 items-center gap-1.5 text-xs text-fg-3">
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
              } else if (e.key === 'ArrowDown' && searching) {
                const first = bodyRef.current?.querySelector<HTMLButtonElement>('[data-settings-result]');
                if (first) {
                  e.preventDefault();
                  first.focus();
                }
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
        <div className="mx-auto max-w-(--col-w) px-8 pt-6 pb-10">
          {searching ? (
            <SearchResults query={query} results={results} onClear={() => setQuery('')} searchRef={searchRef} />
          ) : (
            <div key={section} id={`settings-page-${section}`} data-settings-page={section}>
              <PageHead title={page.label} purpose={page.purpose} scope={page.scope} headingRef={titleRef} />
              <div className="grid gap-4">
                <ConfigNotices />
                <Page />
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function SearchResults({
  query,
  results,
  onClear,
  searchRef,
}: {
  query: string;
  results: ReturnType<typeof searchSettings>;
  onClear(): void;
  searchRef: React.RefObject<HTMLInputElement | null>;
}) {
  const open = (r: SettingsRowEntry) => openSettings(r.section, r.row);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const items = [...e.currentTarget.querySelectorAll<HTMLButtonElement>('[data-settings-result]')];
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    if (at < 0) return;
    e.preventDefault();
    if (e.key === 'ArrowUp' && at === 0) searchRef.current?.focus();
    else items[Math.min(items.length - 1, Math.max(0, at + (e.key === 'ArrowDown' ? 1 : -1)))]?.focus();
  };
  if (!results.length) {
    return (
      <div className="grid justify-items-center gap-3 py-16 text-center">
        <p className="m-0 text-sm text-fg-3">No setting matches “{query.trim()}”.</p>
        <Button variant="ghost" onClick={onClear}>
          Clear search
        </Button>
      </div>
    );
  }
  return (
    <div onKeyDown={onKeyDown}>
      <h1 className="m-0 mb-5 font-display text-xl leading-[1.2] font-semibold text-fg">Results for “{query.trim()}”</h1>
      <div className="grid gap-4">
        {results.map(({ page, rows }) => (
          <section key={page.id} aria-label={page.label} className="ui-card overflow-hidden rounded-xl border border-border-subtle bg-canvas">
            <header className="flex items-center gap-3 px-4 pt-3.5 pb-3">
              <page.icon size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
              <h2 className="m-0 flex-1 text-md leading-[1.3] font-semibold text-fg">{page.label}</h2>
              <ScopeTag scope={page.scope} />
            </header>
            {rows.map((r) => (
              <button
                key={r.row}
                type="button"
                data-settings-result={r.row}
                onClick={() => open(r)}
                className="flex w-full items-center gap-3 border-t border-border-subtle px-4 py-2.5 text-left transition-colors duration-(--dur-fast) hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
              >
                <span className="min-w-0 flex-1">
                  <b className="block truncate text-sm font-semibold text-fg">{r.label}</b>
                  <span className="block truncate text-xs text-fg-3">{r.help}</span>
                </span>
                <ChevronRight size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
              </button>
            ))}
          </section>
        ))}
      </div>
    </div>
  );
}
