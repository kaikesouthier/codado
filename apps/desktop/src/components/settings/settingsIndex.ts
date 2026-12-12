/**
 * Settings pages and the rows "Search settings" finds (DESIGN.md §6.19). The pages are grouped by
 * who a setting applies to: "Every client" (the daemon's config.toml, shared by the desktop app,
 * the TUI and the CLI) and "This app" (saved on this computer). A search matches rows on every
 * page; providers, search engines and shortcuts are added at runtime by name.
 */
import { Bell, Box, Earth, Keyboard, Palette, Plug, Server, type LucideIcon } from 'lucide-react';
import type { SettingsSection } from '../app/route';
import type { SettingsScope } from './SettingsCard';

export interface SettingsPageDef {
  id: SettingsSection;
  /** Nav label = page title. */
  label: string;
  icon: LucideIcon;
  scope: SettingsScope;
  /** One line under the title. */
  purpose: string;
}

export const SETTINGS_PAGES: readonly SettingsPageDef[] = [
  { id: 'providers', label: 'Providers', icon: Plug, scope: 'shared', purpose: "Model providers and their API keys. Keys stay in the daemon's .env, never in the app." },
  { id: 'search', label: 'Web search', icon: Earth, scope: 'shared', purpose: "The engines the web_search tool uses, and their keys. Keys stay in the daemon's .env." },
  { id: 'defaults', label: 'Session defaults', icon: Box, scope: 'shared', purpose: 'What a new session starts with. Each session can change its own.' },
  { id: 'daemon', label: 'Daemon & about', icon: Server, scope: 'shared', purpose: 'The background service that runs your sessions, and the versions installed.' },
  { id: 'appearance', label: 'Appearance', icon: Palette, scope: 'app', purpose: 'Theme, text and window.' },
  { id: 'notifications', label: 'Notifications', icon: Bell, scope: 'app', purpose: 'When codado notifies you while it is in the background.' },
  { id: 'keyboard', label: 'Keyboard', icon: Keyboard, scope: 'app', purpose: "Every shortcut. They can't be changed yet." },
];

export const SETTINGS_GROUPS: ReadonlyArray<{ scope: SettingsScope; label: string; pages: readonly SettingsPageDef[] }> = [
  { scope: 'shared', label: 'Every client', pages: SETTINGS_PAGES.filter((p) => p.scope === 'shared') },
  { scope: 'app', label: 'This app', pages: SETTINGS_PAGES.filter((p) => p.scope === 'app') },
];

export function settingsPage(id: SettingsSection): SettingsPageDef {
  return SETTINGS_PAGES.find((p) => p.id === id) ?? SETTINGS_PAGES[0]!;
}

/** One row a search can find: `row` is the `SetRow` id on that page (`#settings-row-<row>`). */
export interface SettingsRowEntry {
  section: SettingsSection;
  row: string;
  label: string;
  help: string;
  /** Extra words that should find it (not shown). */
  keywords?: string;
}

/** The fixed rows of every page, in page order (each `row` exists on its page; settings tests check). */
export const SETTINGS_ROWS: readonly SettingsRowEntry[] = [
  { section: 'providers', row: 'add-provider', label: 'Add a provider', help: 'OpenAI, Gemini, Groq, Mistral, Ollama, LM Studio, or any OpenAI-compatible server', keywords: 'base url custom endpoint compatible api key keys' },
  { section: 'search', row: 'search-mode', label: 'Search with', help: 'Every engine with a key at once, or one at a time', keywords: 'web search engines merge fallback cost all at once first api key keys' },
  { section: 'defaults', row: 'default-model', label: 'Model', help: 'Used by New session and codado run', keywords: 'default model new session' },
  { section: 'defaults', row: 'default-effort', label: 'Reasoning effort', help: 'Only the levels this model has', keywords: 'thinking effort default' },
  { section: 'defaults', row: 'permission-mode', label: 'Permission mode', help: 'What new sessions may do without asking you first', keywords: 'permissions auto accept edits ask before writes read-only risky allow rules' },
  { section: 'defaults', row: 'desktop-control', label: 'Desktop control', help: 'Let models see and operate the apps on your screen', keywords: 'computer use desktop screen screenshots mouse keyboard apps control automation' },
  { section: 'daemon', row: 'status', label: 'Status', help: 'Whether the daemon is connected, its process and address', keywords: 'daemon pid uptime port address connected' },
  { section: 'daemon', row: 'restart', label: 'Restart daemon', help: 'Restart it, or switch it to a newer codado that is installed', keywords: 'restart upgrade update hand-off handoff version newer' },
  { section: 'daemon', row: 'resume', label: 'Resume interrupted turns', help: 'After a restart or a crash, running turns continue on their own', keywords: 'resume on start interrupted crash continue' },
  { section: 'daemon', row: 'config-file', label: 'Config file', help: 'config.toml, where every client setting is saved', keywords: 'config toml file limits shell open' },
  { section: 'daemon', row: 'about', label: 'About', help: 'App and daemon versions, platform and protocol', keywords: 'version about platform protocol build commit' },
  { section: 'appearance', row: 'theme', label: 'Theme', help: 'Ink, Paper or Match system', keywords: 'dark light ink paper system mode colors' },
  { section: 'appearance', row: 'reading-font', label: 'Reading font', help: 'Serif or sans for assistant replies', keywords: 'font serif sans typeface' },
  { section: 'appearance', row: 'reading-size', label: 'Reading size', help: 'Text size of assistant replies', keywords: 'text font size prose' },
  { section: 'appearance', row: 'code-size', label: 'Code size', help: 'Text size of code and tool output', keywords: 'monospace code font size' },
  { section: 'appearance', row: 'interface-size', label: 'Interface size', help: 'Everything at once, Ctrl = / Ctrl − / Ctrl 0', keywords: 'zoom scale size' },
  { section: 'appearance', row: 'density', label: 'Density', help: 'Compact tightens rows and widens the column', keywords: 'compact comfortable spacing' },
  { section: 'appearance', row: 'reduce-motion', label: 'Reduce motion', help: 'Stops shimmer, spinners and expand animations', keywords: 'animation motion' },
  { section: 'appearance', row: 'title-bar', label: 'Use system title bar', help: 'The native window frame, from the next time you open the app', keywords: 'window frame native title bar caption' },
  { section: 'notifications', row: 'notify-permission', label: 'Needs permission', help: "Also when focused, if that session isn't on screen", keywords: 'notifications notify permission' },
  { section: 'notifications', row: 'notify-finished', label: 'Session finished', help: 'Includes cost and files changed', keywords: 'notifications notify done finished' },
  { section: 'notifications', row: 'notify-errors', label: 'Errors, rate limits and stalls', help: 'Stall = no tokens for 5 minutes while running', keywords: 'notifications notify errors rate limits stalls' },
  { section: 'notifications', row: 'quiet-hours', label: 'Quiet hours', help: 'Permission requests still notify', keywords: 'notifications quiet hours night do not disturb' },
];

/** Every word of the query appears in the text (case-insensitive); an empty query matches. */
export function matchesSettings(text: string, query: string): boolean {
  const q = query.trim().toLowerCase();
  const t = text.toLowerCase();
  return !q || q.split(/\s+/).every((w) => t.includes(w));
}

/** The rows a query finds, grouped by page in nav order (pages without a match left out). */
export function searchSettings(rows: readonly SettingsRowEntry[], query: string): Array<{ page: SettingsPageDef; rows: SettingsRowEntry[] }> {
  if (!query.trim()) return [];
  const out: Array<{ page: SettingsPageDef; rows: SettingsRowEntry[] }> = [];
  for (const page of SETTINGS_PAGES) {
    const hits = rows.filter((r) => r.section === page.id && matchesSettings(`${r.label} ${r.help} ${r.keywords ?? ''} ${page.label}`, query));
    if (hits.length) out.push({ page, rows: hits });
  }
  return out;
}
