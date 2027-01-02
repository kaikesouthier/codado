/**
 * Settings pages and the rows "Search settings" finds (DESIGN.md §6.19). The pages are grouped by
 * who a setting applies to: "Every client" (the daemon's config.toml, shared by the desktop app,
 * the TUI and the CLI) and "This app" (saved on this computer). A search matches rows on every
 * page; providers, search engines and shortcuts are added at runtime by name.
 */
import { Bell, Blocks, BookMarked, Bot, Box, Compass, Earth, Keyboard, MonitorCog, Palette, Plug, Server, ShieldCheck, type LucideIcon } from 'lucide-react';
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
  { id: 'browser', label: 'Browser', icon: Compass, scope: 'shared', purpose: "The browser tool: the browser it runs, its sign-ins, paid captcha solving and saved logins. Keys and passwords stay in the daemon." },
  { id: 'desktop', label: 'Desktop control', icon: MonitorCog, scope: 'shared', purpose: 'The desktop tool: models see and operate the apps on this computer with screenshots, mouse and keyboard.' },
  { id: 'mcp', label: 'MCP servers', icon: Blocks, scope: 'shared', purpose: "Model Context Protocol servers whose tools your sessions can use. Secret values stay in the daemon's .env." },
  { id: 'defaults', label: 'Session defaults', icon: Box, scope: 'shared', purpose: 'What a new session starts with. Each session can change its own.' },
  { id: 'agents', label: 'Agent types', icon: Bot, scope: 'shared', purpose: 'The specialists a chat can hand work to. Each has its own way of working, tools and kind of report.' },
  { id: 'memory', label: 'Memory', icon: BookMarked, scope: 'shared', purpose: 'Notes your sessions keep for later ones: decisions, what you prefer, lessons learned. Saved on this computer.' },
  { id: 'safety', label: 'Safety', icon: ShieldCheck, scope: 'shared', purpose: 'Hard limits on what any session may do, in every mode, Auto included. Only you change them; the agent cannot.' },
  { id: 'daemon', label: 'Daemon & about', icon: Server, scope: 'shared', purpose: 'The background service that runs your sessions, and the versions installed.' },
  { id: 'appearance', label: 'Appearance', icon: Palette, scope: 'app', purpose: 'Theme, text and window.' },
  { id: 'notifications', label: 'Notifications', icon: Bell, scope: 'app', purpose: 'When codado notifies you while it is in the background.' },
  { id: 'keyboard', label: 'Keyboard', icon: Keyboard, scope: 'app', purpose: "Every shortcut, and what Enter does while codado works. The keys can't be changed yet." },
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
  { section: 'browser', row: 'browser-pane', label: 'Show the browser', help: 'In a pane of the app, or in its own window', keywords: 'pane dock docked pop out own window in the app live view watch agent browsing' },
  { section: 'browser', row: 'browser-enabled', label: 'Browser', help: 'Let models drive a real Chromium browser', keywords: 'browser tool chrome edge chromium web pages websites sign in automation' },
  { section: 'browser', row: 'browser-window', label: 'Show the window', help: 'Visible or headless; hand-offs need the window', keywords: 'headless visible window hand-off handoff' },
  { section: 'browser', row: 'browser-insecure', label: 'Allow insecure sites', help: 'Plain http, and sites with a self-signed or expired certificate', keywords: 'insecure http https ssl tls certificate self-signed expired unsafe not private warning mixed content' },
  { section: 'browser', row: 'browser-program', label: 'Which browser', help: 'Chrome, Edge, Brave or Chromium, or a Chrome for Testing download', keywords: 'chrome edge brave chromium download install chrome for testing path' },
  { section: 'browser', row: 'browser-profile', label: 'Signed-in sites', help: "Codado's browser profile, and Sign out everywhere", keywords: 'profile cookies sign out log out logout clear site data' },
  { section: 'browser', row: 'captcha-solver', label: 'Paid captcha solving', help: 'Off, 2Captcha or CapMonster Cloud, and their keys', keywords: 'captcha recaptcha hcaptcha turnstile cloudflare solver solving service 2captcha capmonster api key keys balance' },
  { section: 'browser', row: 'captcha-cap', label: 'Daily cap', help: 'Paid captcha solves stop for the day at this amount', keywords: 'captcha spend spent spending limit budget cost dollars' },
  { section: 'browser', row: 'browser-add-login', label: 'Saved logins', help: 'Passwords the browser tool fills by name, on their own site only', keywords: 'passwords logins credentials accounts username add reveal remove' },
  { section: 'desktop', row: 'desktop-enabled', label: 'Desktop control', help: 'Let models see and operate the apps on your screen', keywords: 'computer use desktop screen screenshots mouse keyboard apps control automation on off' },
  { section: 'desktop', row: 'desktop-whole-screen', label: 'Whole screen', help: 'When no app is named, see and act on the whole screen', keywords: 'desktop full screen display monitor one app at a time screenshots' },
  { section: 'desktop', row: 'desktop-signal', label: 'Signal', help: 'A frame around the app and a pill: the whole reply, or only while acting', keywords: 'desktop frame border pill overlay indicator highlight controlling dimmed whole reply only while acting' },
  { section: 'desktop', row: 'desktop-stop', label: 'Stop hotkey', help: 'Ctrl+Alt+Esc stops the reply', keywords: 'desktop stop hotkey shortcut emergency abort halt ctrl alt esc pause' },
  { section: 'desktop', row: 'desktop-allow-apps', label: 'Allowed apps', help: 'Lift the default blocks, such as terminals', keywords: 'desktop allow allowed apps terminal powershell cmd windows terminal git bash exceptions' },
  { section: 'desktop', row: 'desktop-deny-apps', label: 'Blocked apps', help: 'Apps the desktop tool never controls', keywords: 'desktop deny denied block blocked apps never off-limits' },
  { section: 'desktop', row: 'desktop-activity', label: 'Recent activity', help: 'What the desktop tool did lately, and in which session', keywords: 'desktop log history activity actions audit recent' },
  { section: 'mcp', row: 'add-mcp-server', label: 'Add an MCP server', help: 'A command to run, or a URL to connect to', keywords: 'mcp model context protocol server tools plugin connector stdio http sse' },
  { section: 'mcp', row: 'mcp-tool-search', label: 'MCP tool search', help: 'Load MCP tools on demand when there are many', keywords: 'mcp tool search mcp_search context budget schemas' },
  { section: 'defaults', row: 'default-model', label: 'Model', help: 'Used by New session and codado run', keywords: 'default model new session' },
  { section: 'defaults', row: 'default-effort', label: 'Reasoning effort', help: 'Only the levels this model has', keywords: 'thinking effort default' },
  { section: 'defaults', row: 'default-agent-models', label: 'Models for agents', help: 'The models agents of new chats may use', keywords: 'agents subagents team models list cheaper' },
  { section: 'defaults', row: 'permission-mode', label: 'Permission mode', help: 'What new sessions may do without asking you first', keywords: 'permissions auto accept edits ask before writes read-only risky allow rules' },
  { section: 'agents', row: 'agent-type-new', label: 'New agent type', help: 'A specialist of your own, for every project or this one', keywords: 'agents subagents team roles specialists custom create builder reviewer' },
  { section: 'memory', row: 'memory-enabled', label: 'Memory', help: 'Sessions save notes and see the ones from before', keywords: 'remember memories notes decisions preferences lessons forget context' },
  { section: 'memory', row: 'memory-add', label: 'Add a note', help: 'Something every session should know', keywords: 'remember memory note about me project' },
  { section: 'safety', row: 'safety-download-run', label: 'Download and run', help: 'curl | sh, iex (iwr …), running a downloaded program', keywords: 'safety limits hard curl pipe shell lolbin remote' },
  { section: 'safety', row: 'safety-install', label: 'Installing software', help: 'System packages, global installs, programs on the PATH', keywords: 'safety limits apt brew winget choco npm global pip' },
  { section: 'safety', row: 'safety-new-dependency', label: 'New dependency', help: 'A package added to the project by name', keywords: 'safety typosquatting npm add cargo add pip install package' },
  { section: 'safety', row: 'safety-persistence', label: 'Persistence', help: 'Startup entries, scheduled tasks, services, shell profiles', keywords: 'safety cron schtasks registry run key autostart launchd systemd bashrc profile hooks' },
  { section: 'safety', row: 'safety-weakening', label: 'Weakening security', help: 'Firewall, antivirus, sudo, certificates', keywords: 'safety defender firewall execution policy sudo chmod certificate' },
  { section: 'safety', row: 'safety-credentials', label: 'Credentials and exfiltration', help: 'Keys, tokens, browser data, sending files away', keywords: 'safety ssh keys aws tokens secrets upload exfiltration' },
  { section: 'safety', row: 'safety-hidden', label: 'Hidden commands', help: 'Encoded or assembled commands', keywords: 'safety obfuscation base64 encodedcommand' },
  { section: 'safety', row: 'safety-auto-waits', label: 'Wait for me in Auto', help: 'Stop and ask in Auto instead of running with a note', keywords: 'safety auto unattended overnight refuse ask wait note' },
  { section: 'safety', row: 'safety-tighten', label: 'Stricter after outside content', help: 'After web pages or other tools, Off and Note act as Ask (noted in Auto unless Wait for me in Auto is on)', keywords: 'safety prompt injection untrusted web' },
  { section: 'safety', row: 'safety-exceptions', label: 'Exceptions', help: 'Let one command or one host through one limit', keywords: 'safety allow exception rule host command' },
  { section: 'defaults', row: 'quick-reply', label: 'Quick reply', help: 'A short answer right away when you write while codado is working', keywords: 'instant answer message during turn steer queue busy extra request cost' },
  { section: 'defaults', row: 'language-servers', label: 'Language servers', help: 'Type-check a file after the model edits it', keywords: 'lsp diagnostics errors type check rust-analyzer typescript pyright gopls clangd trusted folders' },
  { section: 'daemon', row: 'status', label: 'Status', help: 'Whether the daemon is connected, its process and address', keywords: 'daemon pid uptime port address connected' },
  { section: 'daemon', row: 'restart', label: 'Restart daemon', help: 'Restart it, or switch it to a newer codado that is installed', keywords: 'restart upgrade update hand-off handoff version newer' },
  { section: 'daemon', row: 'resume', label: 'Resume interrupted turns', help: 'After a restart or a crash, running turns continue on their own', keywords: 'resume on start interrupted crash continue' },
  { section: 'daemon', row: 'config-file', label: 'Config file', help: 'config.toml, where every client setting is saved', keywords: 'config toml file limits shell open' },
  { section: 'daemon', row: 'update-status', label: 'Updates', help: 'Is a newer codado released? Install it, check now', keywords: 'update upgrade new version release download install check latest' },
  { section: 'daemon', row: 'update-auto', label: 'Check for updates automatically', help: 'At start-up and every 6 hours', keywords: 'update automatic check auto releases github' },
  { section: 'daemon', row: 'about', label: 'About', help: 'App and daemon versions, platform and protocol', keywords: 'version about platform protocol build commit' },
  { section: 'daemon', row: 'report', label: 'Report a problem', help: 'Opens the bug form on GitHub, filled in', keywords: 'report problem bug issue github feedback help support' },
  { section: 'appearance', row: 'theme', label: 'Theme', help: 'Ink, Paper or Match system', keywords: 'dark light ink paper system mode colors' },
  { section: 'appearance', row: 'reading-font', label: 'Reading font', help: 'Serif or sans for assistant replies', keywords: 'font serif sans typeface' },
  { section: 'appearance', row: 'reading-size', label: 'Reading size', help: 'Text size of assistant replies', keywords: 'text font size prose' },
  { section: 'appearance', row: 'code-size', label: 'Code size', help: 'Text size of code and tool output', keywords: 'monospace code font size' },
  { section: 'appearance', row: 'interface-size', label: 'Interface size', help: 'Everything at once, Ctrl = / Ctrl − / Ctrl 0', keywords: 'zoom scale size' },
  { section: 'appearance', row: 'density', label: 'Density', help: 'Compact tightens rows and widens the column', keywords: 'compact comfortable spacing' },
  { section: 'appearance', row: 'reduce-motion', label: 'Reduce motion', help: 'Stops shimmer, spinners and expand animations', keywords: 'animation motion' },
  { section: 'appearance', row: 'title-bar', label: 'Use system title bar', help: 'The native window frame, from the next time you open the app', keywords: 'window frame native title bar caption' },
  { section: 'notifications', row: 'notify-permission', label: 'Needs permission', help: "Also when focused, if that session isn't on screen", keywords: 'notifications notify permission' },
  { section: 'notifications', row: 'notify-finished', label: 'Session finished', help: 'Says what it answered, the files it changed and its cost', keywords: 'notifications notify done finished' },
  { section: 'notifications', row: 'notify-errors', label: 'Errors, rate limits and outages', help: 'Also when a provider stops answering and the session waits for it', keywords: 'notifications notify errors rate limits stalls outage' },
  { section: 'notifications', row: 'keep-in-tray', label: 'Stay in the tray when the window is closed', help: 'So codado can still notify you', keywords: 'tray background close window quit minimize hide' },
  { section: 'notifications', row: 'keep-awake', label: 'Keep the computer awake', help: 'While a session is running, not on battery', keywords: 'sleep awake power standby away' },
  { section: 'notifications', row: 'quiet-hours', label: 'Quiet hours', help: 'Permission requests still notify', keywords: 'notifications quiet hours night do not disturb' },
  { section: 'keyboard', row: 'enter-while-running', label: 'Enter while codado works', help: 'Into the running turn, or after it', keywords: 'steer queue message send mid turn interrupt wait' },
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
