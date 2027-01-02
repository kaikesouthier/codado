/**
 * Wire types of the codado daemon protocol, mirroring the serde JSON of
 *   crates/codado-core/src/model.rs     (data model)
 *   crates/codado-core/src/protocol.rs  (commands, events, frames)
 *   crates/codado-core/src/config.rs    (ConfigView)
 * plus every addition in docs/desktop/PROTOCOL_ADDITIONS.md.
 *
 * SHARED CONTRACT (foundation). Lanes read these types; changing them needs every lane's agreement.
 *
 * Conventions
 * - These are the shapes AFTER validation by ./schemas.ts: serde `#[serde(default)]` fields are always
 *   present (defaults filled in), `Option<T>` is `T | null`, enums with `#[serde(other)] Unknown`
 *   collapse unknown values to `'unknown'`. Unknown Part / Event variants become `{ type: 'unknown' }`.
 * - Timestamps are Unix epoch milliseconds (`i64` in Rust).
 * - Commands (client → daemon) use optional fields where serde has a default, so callers can omit them.
 * - Everything from PROTOCOL_ADDITIONS.md is OPTIONAL at runtime: an older daemon answers with an
 *   `unknown_command` (or `bad_request` "unknown variant") error; see `isUnsupportedCommandError`.
 */

export const PROTOCOL_VERSION = 1;

// ---------------------------------------------------------------------------------------------
// Ids and scalars

/** `ses_<ulid>` */
export type SessionId = string;
/** `msg_<ulid>` */
export type MessageId = string;
/** `att_<ulid>` */
export type AttachmentId = string;
/** `req_<ulid>` */
export type RequestId = string;
/** `job_<ulid>` */
export type JobId = string;
/** `provider/model`, e.g. `deepseek/deepseek-flash`, `openrouter/z-ai/glm-5.3` (first `/` splits). */
export type ModelRef = string;

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };

// ---------------------------------------------------------------------------------------------
// Enums (snake_case on the wire)

/** Reasoning effort. `off` disables thinking where the provider allows it. Default `high`. */
export type Effort = 'off' | 'low' | 'high' | 'max';
export const EFFORTS: readonly Effort[] = ['off', 'low', 'high', 'max'];

/**
 * - `auto`: everything runs without asking.
 * - `accept_edits`: edits/writes inside the workspace run; shell and the rest ask.
 * - `ask_writes` (default): reads run freely; edits, writes and shell ask.
 * - `read_only`: mutating tools are denied.
 */
export type PermissionMode = 'auto' | 'accept_edits' | 'ask_writes' | 'read_only';
export const PERMISSION_MODES: readonly PermissionMode[] = ['auto', 'accept_edits', 'ask_writes', 'read_only'];

export type SessionStatus = 'idle' | 'running' | 'awaiting_permission' | 'error' | 'interrupted' | 'unknown';

/** `queue`: after the current turn (immediately when idle). `steer`: at the next step boundary. `interrupt`: abort the step, then deliver. */
export type Delivery = 'queue' | 'steer' | 'interrupt';

/**
 * Who authored a message: `user`, `assistant`, `orchestrator`, `watchguard`, `system`,
 * `session:<id>` or any other free string.
 */
export type MessageOrigin =
  | 'user'
  | 'assistant'
  | 'orchestrator'
  | 'watchguard'
  | 'system'
  | `session:${string}`
  | (string & {});

export type TodoStatus = 'pending' | 'in_progress' | 'completed' | 'unknown';
export type Role = 'user' | 'assistant';
export type FinishReason = 'stop' | 'tool_calls' | 'length' | 'content_filter' | 'aborted' | 'error' | 'unknown';
export type ToolState =
  | 'streaming'
  | 'pending'
  | 'awaiting_permission'
  | 'running'
  | 'completed'
  | 'error'
  | 'denied'
  | 'aborted'
  | 'unknown';
/** Terminal tool states (mirrors `ToolState::is_terminal`). */
export const TERMINAL_TOOL_STATES: readonly ToolState[] = ['completed', 'error', 'denied', 'aborted'];
export type PermissionDecision = 'allow_once' | 'allow_always' | 'deny';
export type NoticeLevel = 'info' | 'warn' | 'error';
export type ShutdownMode = 'graceful' | 'handoff' | 'now';
export type ProfileKind = 'deepseek' | 'glm' | 'openrouter' | 'openai_compat' | 'unknown';
export type ThemePreference = 'dark' | 'light' | 'system';

// ---------------------------------------------------------------------------------------------
// Data model (model.rs)

export interface Usage {
  input_tokens: number;
  output_tokens: number;
  reasoning_tokens: number;
  cache_read_tokens: number;
  cache_miss_tokens: number;
  /** Billed cost reported by the provider (OpenRouter `usage.cost`); preferred over catalog pricing. */
  cost_usd: number | null;
  /**
   * The provider never reported this usage (the request was stopped, cut off by a daemon
   * shutdown or crash, or failed after streaming): the daemon estimated and priced it. Show its
   * cost as approximate ("≈"). Omitted on the wire when false; always present after validation
   * (optional in the type only so hand-built test values may omit it).
   */
  estimated?: boolean;
}

export interface UsageTotals {
  input_tokens: number;
  output_tokens: number;
  reasoning_tokens: number;
  cache_read_tokens: number;
  cache_miss_tokens: number;
  cost_usd: number;
  /** Input tokens of the most recent measured request = the live context size. */
  last_context_tokens: number;
  requests: number;
  /**
   * The part of `cost_usd` that comes from estimated requests (`Usage.estimated`); 0 from older
   * daemons. Always present after validation (optional in the type for hand-built test values).
   */
  estimated_cost_usd?: number;
}

/** Estimated breakdown of the live context (PROTOCOL_ADDITIONS #8, on `usage_updated`). */
export interface ContextBreakdown {
  system: number;
  tools: number;
  conversation: number;
  reasoning: number;
}

export interface QueuedMessage {
  id: MessageId;
  text: string;
  attachments: AttachmentId[];
  delivery: Delivery;
  origin: MessageOrigin;
  created_at: number;
  /**
   * The sending client's id for this send (`send_message.client_msg_id`), from daemons with the
   * `client_msg_id` feature. Null when the send had none; always present after validation.
   */
  client_msg_id?: string | null;
  /** With `steer`: running commands go on and the message waits for them ("Steer now" moves them to the background). */
  keep_tools?: boolean;
  /** The quick reply the user got to it (docs/QUICK_REPLY.md); on delivery it moves into the message. */
  quick_reply?: string | null;
}

export interface TodoItem {
  content: string;
  status: TodoStatus;
}

export interface Session {
  id: SessionId;
  title: string;
  /** Workspace directory (local path; `ssh://host/path` later). */
  cwd: string;
  model: ModelRef;
  effort: Effort;
  permission_mode: PermissionMode;
  status: SessionStatus;
  created_at: number;
  updated_at: number;
  /** When the user last sent it a message (ms): unlike `updated_at`, agent work does not move it. Null when none. */
  last_user_at?: number | null;
  /** When it was archived: out of the default lists, kept, searchable (see `archive_session`). */
  archived_at?: number | null;
  parent_id: SessionId | null;
  /** Sessions cooperating on one plan (orchestrator). */
  group_id: string | null;
  tags: string[];
  /** Free-form module state (watchguard objective, orchestrator role...). */
  meta: JsonValue;
  usage: UsageTotals;
  message_count: number;
  queued: QueuedMessage[];
  todos: TodoItem[];
}

export type AttachmentKind =
  | { type: 'image'; width: number; height: number }
  | { type: 'text' }
  | { type: 'binary' }
  | { type: 'unknown' };

export interface AttachmentMeta {
  id: AttachmentId;
  name: string;
  mime: string;
  size: number;
  sha256: string;
  kind: AttachmentKind;
  source_path: string | null;
}

export interface ToolOutput {
  /** Exactly what the model sees. */
  content: string;
  is_error: boolean;
  truncated: boolean;
  /** UI extras per tool, see the `*Metadata` interfaces below. */
  metadata: JsonValue;
  /** Images (or files) produced by the tool, e.g. `read` on a PNG. */
  attachments: AttachmentMeta[];
  /** sha256 of the blob holding the untruncated output, when truncated. */
  full_output_blob: string | null;
}

export interface TextPart {
  type: 'text';
  text: string;
}

export interface ReasoningPart {
  type: 'reasoning';
  text: string;
  duration_ms: number | null;
}

export interface ToolCallPart {
  type: 'tool_call';
  call_id: string;
  /** Tool name: read, write, edit, shell, grep, glob, list, todo, webfetch, job_output, job_kill, … */
  name: string;
  /** Raw JSON arguments; may be partial while `state === 'streaming'`. */
  input: string;
  state: ToolState;
  /** Short human label for the UI (e.g. the path or command). */
  title: string | null;
  output: ToolOutput | null;
  started_at: number | null;
  ended_at: number | null;
}

export interface AttachmentPart {
  type: 'attachment';
  attachment: AttachmentMeta;
}

/** On a user message sent during a turn: the short answer codado gave at once, beside the turn (docs/QUICK_REPLY.md). */
export interface QuickReplyPart {
  type: 'quick_reply';
  text: string;
}

/** Any part type this client does not know (serde `#[serde(other)]`). */
export interface UnknownPart {
  type: 'unknown';
}

export type Part = TextPart | ReasoningPart | ToolCallPart | AttachmentPart | QuickReplyPart | UnknownPart;
export type PartType = Part['type'];

export interface Message {
  id: MessageId;
  session_id: SessionId;
  /** Position within the session, starting at 0, strictly increasing. */
  seq: number;
  role: Role;
  origin: MessageOrigin;
  created_at: number;
  model: ModelRef | null;
  parts: Part[];
  usage: Usage | null;
  finish: FinishReason | null;
  error: string | null;
  /**
   * When the message finished (epoch ms): for an assistant message, when its response ended
   * (stopped and failed ones included; = its `message_finished.finished_at`); for a user message
   * (and a daemon note), when it entered the history (= `created_at`). Null while an answer
   * streams, for an answer a crash or shutdown cut off, and in messages stored by older daemons.
   * Exact turn duration = `finished_at` of the turn's last assistant message − `created_at` of
   * its user message (see `turnDurationMs` in ../derive.ts).
   * Always present after validation (optional in the type only so hand-built test messages may omit it).
   */
  finished_at?: number | null;
  /**
   * A failed or aborted answer that `retry_turn` replaced: it stays in the history (show it as a
   * failed attempt) but is never sent to the model again. Omitted on the wire when false; always
   * present (false) after validation.
   */
  discarded?: boolean;
  /**
   * The user took this message out of the context (`discard_messages`): when, in ms. Shared by
   * everything one action removed; `restore_messages` brings it back. Null for `retry_turn`'s
   * failed attempts. Omitted on the wire when unset; always present after validation.
   */
  removed_at?: number | null;
  /** A user message's `client_msg_id` (see `QueuedMessage`). Null when none; always present after validation. */
  client_msg_id?: string | null;
}

export interface PermissionRequest {
  id: RequestId;
  session_id: SessionId;
  message_id: MessageId;
  call_id: string;
  tool: string;
  title: string;
  detail: string;
  /** What `allow_always` would remember (path, or command prefix). */
  pattern: string | null;
  created_at: number;
  /**
   * Broader "always allow" choices than `pattern` (an MCP server: every tool of it). Answer one
   * with `respond_permission`'s `pattern`. Omitted on the wire when empty; always present after validation.
   */
  always_options?: AlwaysOption[];
}

/** A broader "always allow" choice of a permission request. */
export interface AlwaysOption {
  /** What `respond_permission` sends back as `pattern` (`mcp__<server>__*`). */
  pattern: string;
  /** The button's words ("Always allow every tool of github"). */
  label: string;
}

export interface Pricing {
  /** USD per million input tokens that missed the cache. */
  input_per_mtok: number;
  /** USD per million input tokens served from cache. */
  cache_hit_per_mtok: number;
  output_per_mtok: number;
}

export interface ModelInfo {
  provider: string;
  id: string;
  display_name: string;
  context_window: number;
  max_output_tokens: number;
  supports_images: boolean;
  supports_reasoning: boolean;
  supports_tools: boolean;
  /** Levels the UI may offer; empty = hide the effort control. */
  effort_levels: Effort[];
  pricing: Pricing | null;
  /** "builtin", "discovered", "config". */
  source: string;
  /** Set when the provider does not tell the context size: codado's assumption, or the user's correction. */
  context_source?: 'assumed' | 'user' | null;
}

// ---------------------------------------------------------------------------------------------
// Tool output metadata (codado-tools; informal, always check fields before use)

export interface ShellMetadata {
  exit_code?: number | null;
  timed_out?: boolean;
  cancelled?: boolean;
  duration_ms?: number;
  shell?: string;
  workdir?: string;
  output_chars?: number;
  full_output_path?: string;
  /** Background start (`shell { background: true }`). */
  job_id?: string;
  pid?: number;
  background?: boolean;
}

export interface EditMetadata {
  path?: string;
  /** Unified diff text. */
  diff?: string;
  added?: number;
  removed?: number;
  created?: boolean;
  /** The language server's verdict on the changed file (docs/LSP_PLAN.md); absent when none ran. */
  diagnostics?: DiagnosticsMetadata;
}

/**
 * `metadata.diagnostics` of `edit` / `write`. `status`: `ok` (checked), `partial` (a slower
 * check, such as `cargo check`, still running), `loading` (no result yet: starting or indexing),
 * `untrusted` (the folder is not trusted; nothing ran) or `unavailable` (the server failed).
 */
export interface DiagnosticsMetadata {
  server?: string;
  language?: string;
  /** The workspace root the server runs in (what "Trust folder" trusts). */
  root?: string;
  /** The checked file, relative to the session's folder when inside it. */
  path?: string;
  status?: 'ok' | 'partial' | 'loading' | 'untrusted' | 'unavailable' | (string & {});
  elapsed_ms?: number;
  errors?: number;
  warnings?: number;
  /** The file's errors and warnings first, then other files' (at most 50 in all). */
  items?: DiagnosticItem[];
  /** Other files with errors after this change. */
  other_files?: { path: string; errors: number }[];
  truncated?: boolean;
  /** What the server is busy with, or why it failed. */
  detail?: string;
  /** For `loading`: seconds since the server started. */
  loading_secs?: number;
}

export interface DiagnosticItem {
  path: string;
  /** 1-based. */
  line: number;
  column: number;
  severity: 'error' | 'warning' | (string & {});
  code?: string;
  source?: string;
  message: string;
}

export interface ReadMetadata {
  path?: string;
  start_line?: number;
  end_line?: number;
  total_lines?: number;
  encoding?: string;
  image?: boolean;
  mime?: string;
  attachment_id?: string;
}

export interface GrepMetadata {
  files?: number;
  matches?: number | null;
  shown?: number;
}

export interface GlobMetadata {
  count?: number;
  shown?: number;
}

export interface ListMetadata {
  directories?: number;
  files?: number;
  depth?: number;
}

export interface WebfetchMetadata {
  url?: string;
  status?: number;
  content_type?: string;
  kind?: string;
  chars?: number;
}

export interface TodoMetadata {
  todos?: TodoItem[];
}

export interface JobMetadata {
  job_id?: string;
  running?: boolean;
  exit_code?: number | null;
  killed?: boolean;
}

/** A captcha the `browser` call met, and how it went. */
export interface BrowserCaptchaMetadata {
  /** `recaptcha_v2`, `turnstile`, `cloudflare_challenge`…; null when the page has none. */
  kind?: string | null;
  /** `passed`, `waiting` (still on the page), `challenge` (an image grid or puzzle is left), `failed`, `none` (no captcha found). */
  state?: string;
  /** `auto` (free), `solve` (a paid service), `handoff` (the user). */
  method?: string;
  /** What a paid solve cost. */
  cost_usd?: number;
  /** The paid service (`2captcha`, `capmonster`). */
  service?: string;
}

export interface BrowserMetadata {
  /** Actions run (an older shape may list them). */
  actions?: number | unknown[];
  screenshots?: number;
  /** Uncaught JavaScript errors the page threw after the call's actions (the `console` action reads them). */
  errors?: number;
  /** The tab's address when the call ended. */
  url?: string;
  captcha?: BrowserCaptchaMetadata;
  /** A hand-off to the user: `done` (they pressed Done), `solved`, `timeout` or `skipped`. */
  handoff?: string;
  /** Why the batch stopped early: `site` (an action landed on another site, which needs its own grant), `dialog` (the page opened one), `error`, `cancelled`, `closed`. */
  stopped?: string;
}

// ---------------------------------------------------------------------------------------------
// Config (config.rs + PROTOCOL_ADDITIONS "ConfigView")

export interface UiConfig {
  collapse_reasoning: boolean;
  fps: number;
  mouse: boolean;
  inline_images: boolean;
  /** Default "dark". */
  theme: ThemePreference;
  /** Default 14. */
  font_size: number;
  /** Default true. */
  notifications: boolean;
  /** Unknown ui keys are preserved by the daemon. */
  [key: string]: unknown;
}

export interface ProviderConfigView {
  profile: ProfileKind;
  /** A known OpenAI-compatible service (`openai`, `groq`, `ollama`, …) whose quirks apply. */
  preset: string | null;
  /** Userinfo stripped by the daemon. */
  base_url: string;
  api_key_env: string | null;
  /** Every value is `"<redacted>"`. */
  headers: Record<string, string>;
  max_retries: number;
  connect_timeout_secs: number;
  idle_timeout_secs: number;
  models: ModelInfo[];
  discover_models: boolean;
  model_filter: string[];
  curate_models: boolean;
  /** The most requests at once, and in a minute; null: no limit. Absent from daemons that would not save them. */
  max_concurrent?: number | null;
  requests_per_minute?: number | null;
  has_api_key: boolean;
  /** "…" + last 4 chars, or null. Keys are never sent to clients. */
  api_key_hint: string | null;
}

export interface ShellConfig {
  program: string;
  extra_args: string[];
  /** Environment variables removed from shell tool children (on top of the built-in secret filter). Always present after validation. */
  env_deny?: string[];
  /** Variables passed through even when they look secret. Always present after validation. */
  env_passthrough?: string[];
}

/** `webfetch` in `read_only` mode: ask once per host (default), deny, or allow. */
export type NetworkPolicy = 'ask' | 'deny' | 'allow' | 'unknown';

export interface PermissionsConfig {
  network: NetworkPolicy;
  /** Ask before reading any file outside the session directory. Default false. */
  ask_outside_reads: boolean;
}

export interface WebfetchConfig {
  enabled: boolean;
  allow_private_hosts: string[];
  use_system_proxy: boolean;
}

/** How `web_search` uses its engines when the model names none: every one at once, or one at a time. */
export type SearchMode = 'all' | 'first';

/** `[search]` in config.toml. Keys are not here (see `set_search_key`). */
export interface SearchConfig {
  mode: SearchMode;
  /** Engines by priority; the scrapers are always the last resort, whatever this says. */
  order: string[];
  /** Engines switched off. */
  disabled: string[];
  /** Results a search returns unless the model asks otherwise (1 to 30). */
  max_results: number;
  /** How long answers are reused; 0 keeps nothing. */
  cache_minutes: number;
  /** Base address of the user's SearXNG server ('' when none). */
  searxng_url: string;
}

/** `[desktop]`: the `desktop` tool (screenshots, mouse and keyboard on the user's own screen). */
export interface DesktopConfig {
  /** Off by default. */
  enabled: boolean;
  /** Apps (executable names) never controlled, besides the built-in ones. */
  deny_apps: string[];
  /** Apps lifted from the default blocks (terminals); codado itself and credential prompts stay blocked. */
  allow_apps: string[];
  /** When the "codado is controlling" frame and pill show: the whole turn (dimmed while the model thinks) or only while a call acts. */
  signal: DesktopSignal;
  /** Whether the tool may capture and act on the whole screen; off: only in a named app. */
  whole_screen: boolean;
}

/** `[desktop] signal`. */
export type DesktopSignal = 'turn' | 'call';

/** The paid captcha-solving service: `''` (none: paid solving off), `'2captcha'` or `'capmonster'`. */
export type CaptchaSolver = '' | '2captcha' | 'capmonster';

/** `[browser]`: the `browser` tool (a real web browser the model drives). Off unless `enabled`. */
export interface BrowserConfig {
  /** Give sessions the `browser` tool. */
  enabled: boolean;
  /** Run the browser without a window. Hand-offs to the user need the window. */
  headless: boolean;
  /** The browser program (hand edit of config.toml only); '' = the first one found. */
  path: string;
  /** Minutes without a call after which the browser is closed (1 to 1440). */
  idle_minutes: number;
  /** A {@link CaptchaSolver} (other values from a newer daemon are kept as they are). */
  solver: string;
  /** Paid solves stop for the day once this much (USD) was spent (0 to 100). */
  daily_cap_usd: number;
  /** Open sites with a bad certificate or plain http without the browser's warning. */
  insecure: boolean;
}

/** The kinds of hazardous action the safety limits know (`codado_core::safety::SafetyCategory`). */
export type SafetyCategory =
  | 'download_run'
  | 'install'
  | 'new_dependency'
  | 'persistence'
  | 'weakening'
  | 'credentials'
  | 'hidden'
  | 'codado';

/** What a category does: `off` < `note` < `ask` < `refuse`. */
export type SafetyAction = 'off' | 'note' | 'ask' | 'refuse';

/**
 * A narrow exception the user made: one category, and one command (exact, or a prefix ending in
 * ` *`), one exact command, or one host.
 */
export interface SafetyAllow {
  category: SafetyCategory;
  command?: string | null;
  /**
   * This one command, matched only as written, never as a prefix (a trailing ` *` and wildcard
   * characters are part of it): what a refused call's card makes. Only for a daemon that announces
   * {@link FEATURE_SAFETY_EXACT}; an older one refuses it.
   */
  exact_command?: string | null;
  host?: string | null;
}

/** `[safety]`: the hard limits. Only the user changes them (Settings › Safety); `codado` is not configurable. */
export interface SafetyConfig {
  download_run: SafetyAction;
  install: SafetyAction;
  new_dependency: SafetyAction;
  persistence: SafetyAction;
  weakening: SafetyAction;
  credentials: SafetyAction;
  hidden: SafetyAction;
  /** In `auto`, a hit whose category asks stops and waits for the user instead of running with a note. */
  auto_waits: boolean;
  /** After a turn used untrusted content, `note` and `off` act as `ask` for the rest of it. */
  tighten_after_untrusted: boolean;
  allow: SafetyAllow[];
}

/** One hazard the classifier found in a call. */
export interface SafetyHit {
  category: SafetyCategory;
  /** Stable rule id (`pipe_to_interpreter`, `registry_run_key`…). */
  rule: string;
  /** What the call does, in a few words. */
  summary: string;
  /** The flagged command (what a command exception matches). */
  command?: string | null;
  /** The network host (what a host exception matches). */
  host?: string | null;
  path?: string | null;
  /** Set for hits no setting changes (`codado`). */
  fixed?: 'refuse' | 'ask_always' | null;
}

export type SafetyOutcome = 'refused' | 'asked' | 'noted';

/** What a call's `metadata.safety` and the `safety_hit` event carry. */
export interface SafetyReport {
  outcome: SafetyOutcome;
  hits: SafetyHit[];
  /** The limits were stricter because the turn used untrusted content. */
  tightened?: boolean;
}

export interface GitConfig {
  /** Folders whose repositories the daemon may run `git status` in (`WorkspaceInfo.dirty_known`). */
  trusted_dirs: string[];
}

/** `[lsp]`: language servers that check a file after `edit` / `write` (docs/LSP_PLAN.md). */
export interface LspConfig {
  enabled: boolean;
  /** Folders where servers may run outside `auto` mode (they run the project's code). */
  trusted_dirs: string[];
  /** Also tell the model about warnings. */
  warnings: boolean;
  wait_ms: number;
  idle_minutes: number;
  max_servers: number;
  /** Per language: another command, extra environment (values redacted), or off. Hand-edited only. */
  servers: Record<string, { enabled: boolean; command: string[]; env: Record<string, string> }>;
}

export interface Limits {
  tool_output_chars: number;
  read_default_lines: number;
  read_max_line_chars: number;
  shell_timeout_ms: number;
  shell_max_timeout_ms: number;
  max_steps: number;
  glob_max_results: number;
  grep_max_results: number;
  max_attachment_bytes: number;
  delta_flush_ms: number;
  checkpoint_ms: number;
  max_output_tokens: number | null;
  /** Agents (`task` tool) of one session that may run at once (default 4). */
  max_subagents: number;
  /** How deep agents may nest: 1 (default) = agents cannot start agents. */
  max_agent_depth: number;
  /** Turns an agent report may start in its parent per user message (default 64). */
  agent_wakes: number;
  /** How long a running task waits for a provider that stopped answering; 0: not at all. */
  outage_wait_secs: number;
  /** Stop a command that is using up the computer's memory. */
  memory_guard: boolean;
}

/** `Config` serialized with redactions (no api keys; headers redacted). */
export interface ConfigView {
  default_model: ModelRef;
  default_effort: Effort;
  permission_mode: PermissionMode;
  resume_on_start: boolean;
  /** A message sent during a turn gets a short answer at once. Absent from daemons without it. */
  quick_reply?: boolean;
  providers: Record<string, ProviderConfigView>;
  shell: ShellConfig;
  limits: Limits;
  ui: UiConfig;
  /** The models agents of new chats may use; absent on an older daemon. */
  agent_models?: ModelRef[];
  /** The tables below are always present after validation (optional for hand-built fixtures). */
  permissions?: PermissionsConfig;
  webfetch?: WebfetchConfig;
  search?: SearchConfig;
  git?: GitConfig;
  desktop?: DesktopConfig;
  browser?: BrowserConfig;
  safety?: SafetyConfig;
  lsp?: LspConfig;
  checkpoints?: CheckpointsConfig;
  /** `[memory]`: whether sessions keep notes for later ones (absent from daemons without memory). */
  memory?: MemoryConfig;
  /** `[ssh]`: agents share one SSH connection per server (config.toml only; docs/SHARED_SSH_PLAN.md). */
  ssh?: { share: boolean };
  /**
   * One more for every change of the settings in effect (a client's, or a hand edit of config.toml
   * the daemon reloaded). `update_config` with `base_revision` is refused (`stale`) once it moved on.
   * Absent (0) from older daemons.
   */
  revision?: number;
  /** What the user should know about config.toml (loosened settings, unknown keys, a broken edit); [] from older daemons. */
  notices?: ConfigNotice[];
}

/** What a {@link ConfigNotice} is about. */
export type ConfigNoticeKind = 'loosened' | 'unknown_keys' | 'invalid' | 'unknown';

/**
 * A notice about config.toml: `loosened` (a change made outside Settings made safety settings less
 * strict; they apply), `unknown_keys` (ignored keys, each with a "did you mean"), `invalid` (an edit
 * that does not parse; the daemon kept its settings). Shown until `dismiss_config_notice`.
 */
export interface ConfigNotice {
  id: string;
  kind: ConfigNoticeKind;
  title: string;
  items: string[];
  /** Unix ms. */
  at: number;
}

export interface MemoryConfig {
  enabled: boolean;
}

/** `[checkpoints]`: what `write`/`edit` replaced, kept for "Rewind files" (config.toml only; docs/CHECKPOINTS_PLAN.md). */
export interface CheckpointsConfig {
  enabled: boolean;
  max_file_mb: number;
  session_budget_mb: number;
  keep_days: number;
}

/**
 * JSON merge-patch accepted by `update_config`. Field allowlist (anything else → `forbidden_field`):
 * `ui.*`, `default_model`, `default_effort`, `permission_mode`, `resume_on_start`, `quick_reply`,
 * `providers.<id>.{model_filter, curate_models, discover_models}`, `search.*`,
 * `desktop.{enabled, signal, whole_screen, allow_apps, deny_apps}` (app names, never paths),
 * `browser.{enabled, headless, idle_minutes, solver, daily_cap_usd, insecure}` (never `browser.path`),
 * `safety.*` (an exception list replaces the whole list), `lsp.{enabled, warnings, trusted_dirs}`.
 */
export interface ConfigPatch {
  /** `null` (on any field) resets it to its default (merge-patch). Must name a configured provider. */
  default_model?: ModelRef | null;
  default_effort?: Effort | null;
  permission_mode?: PermissionMode | null;
  resume_on_start?: boolean | null;
  quick_reply?: boolean | null;
  ui?: { [K in keyof UiConfig]?: UiConfig[K] | null } | null;
  providers?: Record<string, { model_filter?: string[] | null; curate_models?: boolean | null; discover_models?: boolean | null; context_sizes?: Record<string, number | null> | null }>;
  /** The models agents of new chats may use; empty = the chat's own model. */
  agent_models?: ModelRef[] | null;
  search?: { [K in keyof SearchConfig]?: SearchConfig[K] | null };
  desktop?: { enabled?: boolean | null; signal?: DesktopSignal | null; whole_screen?: boolean | null; allow_apps?: string[] | null; deny_apps?: string[] | null };
  browser?: { enabled?: boolean | null; headless?: boolean | null; idle_minutes?: number | null; solver?: CaptchaSolver | null; daily_cap_usd?: number | null; insecure?: boolean | null };
  safety?: { [K in keyof SafetyConfig]?: SafetyConfig[K] | null };
  lsp?: { enabled?: boolean | null; warnings?: boolean | null; trusted_dirs?: string[] | null };
  memory?: { enabled?: boolean | null };
}

// ---------------------------------------------------------------------------------------------
// PROTOCOL_ADDITIONS result / event payload types

export interface FileEntry {
  path: string;
  is_dir: boolean;
  size: number;
}

export interface ListFilesResult {
  files: FileEntry[];
  truncated: boolean;
}

/** A known OpenAI-compatible service (`list_provider_presets`). */
export interface ProviderPreset {
  /** Also the suggested provider id. */
  id: string;
  name: string;
  base_url: string;
  /** Where the key conventionally lives (`OPENAI_API_KEY`); a key already there is used as is. */
  api_key_env: string | null;
  /** Where the user creates a key. */
  key_url: string | null;
  requires_key: boolean;
  /** Runs on this computer or the local network: no key, plain http allowed. */
  local: boolean;
  note: string;
}

/** `add_provider`: saved or not, and the connection test (a failed test saves nothing unless forced). */
export interface AddProviderResult {
  provider: string;
  added: boolean;
  test: TestProviderResult;
}

/**
 * What `update_provider` changes; a field left out (or null) stays as it is. A different origin
 * (scheme, host or port) never gets the key or the header values the provider has now.
 */
export interface ProviderEdit {
  base_url?: string | null;
  /** Merge-patch: a value sets the header, null removes it, a header left out keeps its value (never shown to clients). */
  headers?: Record<string, string | null> | null;
  model_filter?: string[] | null;
  curate_models?: boolean | null;
  discover_models?: boolean | null;
  /** Requests at once / in a minute; 0 removes the limit. */
  max_concurrent?: number | null;
  requests_per_minute?: number | null;
}

/** `update_provider`: saved or not, and the connection test (null when only model-list settings changed). */
export interface UpdateProviderResult {
  provider: string;
  updated: boolean;
  test: TestProviderResult | null;
  /** Moved to another origin without a new key: the key it had stayed behind. */
  key_cleared: boolean;
}

export interface SetApiKeyResult {
  provider: string;
  has_api_key: boolean;
  api_key_hint: string | null;
}

export interface TestProviderResult {
  ok: boolean;
  latency_ms: number | null;
  models: number | null;
  error: string | null;
}

/** One `web_search` engine as Settings shows it. A key appears only as its hint. */
export interface SearchEngineStatus {
  /** `serper`, `deepseek`, `brave`, `tavily`, `exa`, `langsearch`, `searxng`, `github`, `codado`, `bing`, `duckduckgo`. */
  id: string;
  label: string;
  /** Where queries go ('' for a SearXNG server not set yet). */
  host: string;
  /** `api`: searched whenever ready. `named_only`: only when the agent names it. `backup`: codado's own server, when no API gave anything useful. `last_resort`: only when all of those failed. */
  role: string;
  /** The user's switch. */
  enabled: boolean;
  /** `ready`, `off`, `needs_key`, `needs_url`, `resting`, `bad_key` or `out_of_credit`. */
  state: string;
  /** What went wrong, for `resting`, `bad_key` and `out_of_credit`. */
  detail: string | null;
  /** Ms since the epoch, for `resting`. */
  resting_until: number | null;
  needs_key: boolean;
  /** It can use a key (GitHub's is optional; SearXNG, Codado Search, Bing and DuckDuckGo have none). */
  takes_key: boolean;
  has_api_key: boolean;
  api_key_hint: string | null;
  key_var: string | null;
  key_url: string | null;
  /** Dollars per 1,000 searches at the entry price; 0 for free. */
  price_per_1000: number;
  /** One line on what it is and its free allowance. */
  note: string;
}

// ---- MCP servers (docs/MCP_PLAN.md) ------------------------------------------------------------

export type McpTransportKind = 'stdio' | 'http' | 'sse' | 'unknown';
export type McpScope = 'user' | 'project' | 'unknown';
/**
 * `pending`: a project server waiting for the user's approval (it never ran). `denied`: the user
 * refused it. `shadowed`: a server of the user's has the same name. `needs_auth`: a remote server
 * that wants the user to sign in.
 */
export type McpServerState =
  | 'stopped'
  | 'starting'
  | 'ready'
  | 'failed'
  | 'disabled'
  | 'pending'
  | 'denied'
  | 'shadowed'
  | 'needs_auth'
  | 'unknown';
export type ToolSearchMode = 'auto' | 'on' | 'off' | 'unknown';

/** What a server says about a tool: claims, never a security boundary. */
export interface McpToolHints {
  read_only: boolean | null;
  destructive: boolean | null;
  idempotent: boolean | null;
  open_world: boolean | null;
}

export interface McpToolInfo {
  name: string;
  /** The name the model calls it by: `mcp__<server>__<tool>`. */
  qualified: string;
  title: string | null;
  description: string;
  /** The user listed it in `read_only_tools` (read-only mode and explore agents may use it). */
  read_only: boolean;
  /** The user listed it in `disabled_tools` (never offered). */
  disabled: boolean;
  hints: McpToolHints;
}

/** An `env` or `headers` value as a client sees it: a secret is never sent back. */
export interface McpValueView {
  /** The value when it can be shown (a `${VAR}` reference, a value that is not a credential); null when hidden. */
  text: string | null;
  secret: boolean;
  /** It resolves to a non-empty value now. */
  is_set: boolean;
  /** `…` + the last four characters of a secret that is set. */
  hint: string | null;
}

export interface McpServerView {
  command: string | null;
  args: string[];
  cwd: string | null;
  url: string | null;
  transport: McpTransportKind;
  env: Record<string, McpValueView>;
  headers: Record<string, McpValueView>;
  enabled: boolean;
  startup_timeout_secs: number;
  tool_timeout_secs: number;
  read_only_tools: string[];
  disabled_tools: string[];
  /** Every `${VAR}` the entry names (command, args, cwd, env, url, headers), sorted. */
  variables: string[];
}

/** One MCP server as Settings › MCP shows it (`list_mcp_servers`, `mcp_status`). */
export interface McpServerStatus {
  name: string;
  scope: McpScope;
  /** The directory of the `.mcp.json` that defines a project server. */
  project: string | null;
  state: McpServerState;
  /** Why it failed, or what it waits for. */
  error: string | null;
  config: McpServerView;
  tools: McpToolInfo[];
  resources: number;
  prompts: number;
  server_name: string | null;
  server_version: string | null;
  protocol_version: string | null;
  instructions: string | null;
  pid: number | null;
  /** When it became ready (ms since the epoch). */
  started_at: number | null;
  restarts: number;
  /** Remote servers: whether codado holds a sign-in token (null: not a remote server). */
  signed_in: boolean | null;
  /** A project server's entry (SHA-256): `trust_mcp_server` sends it back to approve exactly that entry. */
  fingerprint: string | null;
}

/** An `env` / `headers` entry of `add_mcp_server` / `update_mcp_server`. */
export interface McpValueEdit {
  /** The new value; null or absent keeps the current one (a secret the client never saw). */
  value?: string | null;
  /** Store it in codado's `.env` and refer to it from config.toml. */
  secret?: boolean;
}

/** Fields left out stay as they are (`update_mcp_server`) or take their defaults (`add_mcp_server`). */
export interface McpServerEdit {
  command?: string | null;
  args?: string[] | null;
  cwd?: string | null;
  url?: string | null;
  transport?: McpTransportKind | null;
  /** The whole map: entries left out are removed. */
  env?: Record<string, McpValueEdit> | null;
  /** The whole map: entries left out are removed. */
  headers?: Record<string, McpValueEdit> | null;
  enabled?: boolean | null;
  startup_timeout_secs?: number | null;
  tool_timeout_secs?: number | null;
  read_only_tools?: string[] | null;
  disabled_tools?: string[] | null;
}

export interface ListMcpServersResult {
  servers: McpServerStatus[];
  tool_search: ToolSearchMode;
}

export interface McpArgument {
  name: string;
  title: string | null;
  description: string;
  required: boolean;
}

/** A prompt of a running MCP server (`/server:name`). */
export interface McpPromptInfo {
  server: string;
  name: string;
  title: string | null;
  description: string;
  arguments: McpArgument[];
  /** The server suggests values (`complete_mcp_argument`). */
  completes: boolean;
}

export interface McpResourceInfo {
  server: string;
  uri: string;
  name: string;
  title: string | null;
  description: string;
  mime: string | null;
  size: number | null;
}

/** A family of resources: the app fills in the RFC 6570 `uri_template`. */
export interface McpTemplateInfo {
  server: string;
  uri_template: string;
  name: string;
  title: string | null;
  description: string;
  mime: string | null;
  completes: boolean;
}

/** `list_mcp_context`: what the running servers of a session (or folder) offer for a message. */
export interface ListMcpContextResult {
  prompts: McpPromptInfo[];
  resources: McpResourceInfo[];
  templates: McpTemplateInfo[];
  /** Servers still starting, or still telling what they have: an `mcp_status` event says when to ask again. */
  starting: string[];
}

/** `get_mcp_prompt`: the text and attachments of a message, not sent yet. */
export interface McpPromptResult {
  text: string;
  attachments: AttachmentMeta[];
  notes: string[];
}

/** `read_mcp_resource`: the resource stored as attachments for `send_message`. */
export interface McpResourceResult {
  attachments: AttachmentMeta[];
  notes: string[];
}

/** `desktop_activity`: the latest `desktop` calls, newest first (at most 100, since the daemon started). */
export interface DesktopActivityResult {
  entries: DesktopActivityEntry[];
}

/** One `desktop` call. */
export interface DesktopActivityEntry {
  /** The session (or agent) that made the call. */
  session_id: SessionId;
  /** The app it acted in (`notepad.exe`), or `null` for the whole screen. */
  app: string | null;
  /** When the call started (epoch ms). */
  at: number;
  duration_ms: number;
  /** Actions in the batch that ran. */
  actions: number;
  /** `done`, `refused`, `stopped`, `taken_over` or `error`. */
  outcome: string;
}

/** `lsp_status`: one entry per language, in a fixed order. */
export interface LspStatusResult {
  enabled: boolean;
  languages: LspLanguageStatus[];
}

export interface LspLanguageStatus {
  /** `rust`, `typescript`, `python`, `go` or `c`. */
  language: string;
  label: string;
  /** Off in `[lsp.servers.<language>]`. */
  enabled: boolean;
  /** The server that runs, or would. */
  server: string;
  command: string[];
  /** Where the program was found; null when it was not (then `install_hint` says how). */
  path: string | null;
  install_hint: string;
  servers: LspServerStatus[];
}

export interface LspServerStatus {
  root: string;
  /** `starting`, `loading` (running, still busy), `running` or `failed`. */
  state: string;
  pid: number | null;
  started_at: number | null;
  detail: string | null;
  open_files: number;
}

export interface SetSearchKeyResult {
  engine: string;
  has_api_key: boolean;
  api_key_hint: string | null;
}

export interface TestSearchEngineResult {
  ok: boolean;
  latency_ms: number | null;
  /** Results the test search found. */
  results: number | null;
  error: string | null;
}

/** A browser the `browser` tool can run. */
export interface FoundBrowser {
  /** `Chrome`, `Edge`, `Brave`, `Chromium`, `Chrome for Testing`... */
  name: string;
  path: string;
  /** `installed` (found on the machine), `codado` (downloaded by `install_browser`) or `config` (`[browser] path`). */
  source: string;
}

/** One captcha-solving service, for Settings. A key appears only as its hint. */
export interface SolverStatus {
  /** `2captcha` or `capmonster`. */
  id: string;
  label: string;
  has_api_key: boolean;
  api_key_hint: string | null;
  /** The variable its key is stored in. */
  key_var: string;
  /** Where to get a key. */
  key_url: string;
  /** One line on prices and what it solves. */
  note: string;
}

/** A saved login, without its password. */
export interface BrowserLogin {
  name: string;
  /** The registrable domain it may be filled on (`github.com`). */
  site: string;
  username: string;
  /** Ms since the epoch. */
  created_at: number;
  /** Made up by the tool for a sign-up, not typed in by the user. */
  generated: boolean;
}

/** `browser_status`, `install_browser` and `clear_browser_profile`. */
export interface BrowserStatusResult {
  /** The browser the tool runs (null: none found; `install_browser` can fetch one). */
  browser: FoundBrowser | null;
  /** Every browser found, in the order they are preferred. */
  found: FoundBrowser[];
  /** Whether codado's browser is running now. */
  running: boolean;
  /** Size of codado's browser profile on disk. */
  profile_bytes: number;
  /** Whether `install_browser` has a build for this platform. */
  can_install: boolean;
  solvers: SolverStatus[];
  /** Paid solves today (UTC), USD. */
  spent_today_usd: number;
  logins: BrowserLogin[];
}

export interface SetSolverKeyResult {
  service: string;
  has_api_key: boolean;
  api_key_hint: string | null;
}

/** A failed test is a result with `ok: false`, not an error frame. */
export interface TestSolverResult {
  ok: boolean;
  balance_usd: number | null;
  error: string | null;
}

/** `set_browser_login` and `remove_browser_login`. */
export interface BrowserLoginsResult {
  logins: BrowserLogin[];
}

/** `reveal_browser_login`: shown to the user only, never kept. */
export interface RevealBrowserLoginResult {
  name: string;
  username: string;
  password: string;
}

// ---- the user's terminals (terminal_*) ----

/** A terminal of the user's, running in the daemon. */
export interface TerminalInfo {
  id: string;
  session_id: SessionId;
  /** `powershell`, `bash`, `cmd` or `sh`. */
  shell: string;
  /** The shell's name for people. */
  label: string;
  /** The title the running program set, if any. */
  title: string;
  /** The folder it was opened in. */
  cwd: string;
  running: boolean;
  exit_code: number | null;
}

/** A shell this computer has. */
export interface TerminalShell {
  id: string;
  label: string;
}

/** What a note of the `memory` tool is. */
export type MemoryKind = 'decision' | 'preference' | 'lesson' | 'reference';

/** A note sessions keep for later ones (docs/MEMORY_PLAN.md). */
export interface MemoryNote {
  /** The project's folder; absent: about the user, in every project. */
  project?: string | null;
  name: string;
  /** What sessions see of it until they read it. */
  description: string;
  kind: MemoryKind;
  text: string;
  /** Unix ms. */
  updated_at: number;
}

export interface ListMemoriesResult {
  notes: MemoryNote[];
}

export interface TerminalListResult {
  terminals: TerminalInfo[];
  /** The first is the default. */
  shells: TerminalShell[];
}

// ---- the browser pane (browser_client / browser_view / browser_input / browser_window) ----

/** A point on the screen (`browser_client.home`): physical pixels on Windows, the desktop's own coordinates elsewhere. */
export interface ScreenPoint {
  x: number;
  y: number;
}

/** One of a session's browser tabs (`browser_view_state`). */
export interface BrowserViewTab {
  /** `t1`, `t2`…: the names the agent uses. */
  name: string;
  title: string;
  url: string;
  /** In a private window (no saved sign-ins). */
  private: boolean;
}

/** A JavaScript dialog waiting in the viewed tab; answer it with a `dialog` input. */
export interface BrowserViewDialog {
  /** `alert`, `confirm`, `prompt` or `beforeunload` (other values from a newer daemon kept as they are). */
  kind: string;
  message: string;
}

/**
 * What a client showing a session's browser needs besides the frames (`browser_view` and
 * `browser_window` results, the `browser_view_state` event). Every field has a serde default.
 */
export interface BrowserViewState {
  /** The session shown (null: the view stopped). */
  session_id: SessionId | null;
  /** codado's browser is running. */
  running: boolean;
  /** The session's tabs; empty until the agent first browses. */
  tabs: BrowserViewTab[];
  /** The tab the agent works in. */
  current: string | null;
  /** The tab shown. */
  viewing: string | null;
  /** The browser runs without windows (`[browser] headless`): nothing to pop out. */
  headless: boolean;
  /** The session's windows are parked off screen for a client's pane. */
  docked: boolean;
  /** The user popped the session's window out: an on-screen window (no frames come, unless headless). */
  popped: boolean;
  /** A `browser` call is running in the session. */
  busy: boolean;
  /** The agent handed the page to the user and waits for Done (a bar inside the page). */
  handoff: boolean;
  dialog: BrowserViewDialog | null;
}

/** `modifiers` bit field of `browser_input`: Alt 1, Ctrl 2, Meta 4, Shift 8. */
export const BROWSER_MODIFIER = { alt: 1, ctrl: 2, meta: 4, shift: 8 } as const;

export type BrowserMouseButton = 'left' | 'middle' | 'right' | 'back' | 'forward' | 'none';

/**
 * One input from the pane (`browser_input`), `kind`-tagged. Keys and buttons follow the DOM's
 * `KeyboardEvent` and `MouseEvent`; x / y are CSS pixels of the page's viewport (the frame's
 * `width` × `height`). Fields with a serde default are optional.
 */
export type BrowserInputEvent =
  | {
      kind: 'mouse';
      action: 'move' | 'down' | 'up';
      x: number;
      y: number;
      button?: BrowserMouseButton | null;
      /** Buttons held (the DOM's `buttons`). */
      buttons?: number;
      click_count?: number;
      modifiers?: number;
    }
  | { kind: 'wheel'; x: number; y: number; delta_x?: number; delta_y?: number; modifiers?: number }
  | {
      kind: 'key';
      action: 'down' | 'up';
      key: string;
      code?: string;
      /** The DOM's `keyCode` (Windows virtual-key code). */
      key_code?: number;
      /** What the key types (a printable key without Ctrl, Alt or Meta); null for the rest. */
      text?: string | null;
      modifiers?: number;
      location?: number;
      repeat?: boolean;
    }
  /** Text from an input method or a paste, typed into the focused field. */
  | { kind: 'text'; text: string }
  /** Opens an `http` or `https` address in the tab (the daemon checks). */
  | { kind: 'navigate'; url: string }
  | { kind: 'back' }
  | { kind: 'forward' }
  | { kind: 'reload' }
  | { kind: 'stop' }
  /** Answers the tab's JavaScript dialog. */
  | { kind: 'dialog'; accept: boolean; text?: string | null };

export interface SearchHit {
  session_id: SessionId;
  title: string;
  /** Plain text, never HTML (the title itself when the title matched). */
  snippet: string;
  /**
   * `[start, end)` ranges in `snippet`. On the wire they count Unicode scalar values (index
   * `Array.from(snippet)`); `searchSessions` / `useSessionSearch` (../api.ts) convert them to JS
   * string (UTF-16) offsets, so UI code can use `snippet.slice(start, end)` directly.
   */
  highlights: Array<[number, number]>;
  /** The message that matched; null when the title matched. */
  message_id: MessageId | null;
  updated_at: number;
}

export interface SearchSessionsResult {
  results: SearchHit[];
}

export interface AbortResult {
  /** Queued messages are NOT run after an abort; they come back so the client can restore them. */
  returned_queue: QueuedMessage[];
}

export type ActivityKind = 'thinking' | 'text' | 'tool' | 'waiting' | 'idle' | 'unknown';

/** `session_activity` payload: live activity of any session, ≤ 1 Hz while running + one on idle. */
export interface SessionActivity {
  session_id: SessionId;
  kind: ActivityKind;
  tool: string | null;
  title: string | null;
  tokens_per_sec: number | null;
  /** Requests in the current turn. */
  step: number;
  turn_started_at: number | null;
  last_token_at: number | null;
}

export interface UsageByProvider {
  provider: string;
  usd: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
}

export interface UsageSummary {
  total_usd: number;
  by_provider: UsageByProvider[];
  /** `day` = "YYYY-MM-DD". */
  by_day: Array<{ day: string; usd: number }>;
  sessions_finished: number;
  sessions_failed: number;
  /**
   * The part of `total_usd` that comes from estimated usage (`Usage.estimated`); 0 from older
   * daemons. Always present after validation (optional in the type for hand-built test values).
   */
  estimated_usd?: number;
}

export interface ProviderError {
  code: string;
  message: string;
  at: number;
}

export interface ProviderStatus {
  id: string;
  profile: string;
  has_api_key: boolean;
  /** null = unknown (not probed yet). */
  connected: boolean | null;
  latency_ms: number | null;
  rate_limited_until: number | null;
  last_error: ProviderError | null;
  models: number;
}

export interface WorkspaceInfo {
  cwd: string;
  is_git: boolean;
  /** Null on a detached HEAD; the unborn branch's name in a repository without commits. */
  branch: string | null;
  /** 0 when `dirty_known` is false. */
  dirty_count: number;
  /** 0 without an upstream. */
  ahead: number;
  behind: number;
  remote_host: string | null;
  /**
   * False when the folder is not in `[git] trusted_dirs` (the daemon then does not run `git
   * status`, which runs repository-defined filters): `dirty_count` is unknown, not 0.
   * Always present after validation (false from older daemons).
   */
  dirty_known?: boolean;
  /** The upstream branch (`origin/main`), or null. Always present after validation. */
  upstream?: string | null;
}

export interface AllowRule {
  id: string;
  tool: string;
  pattern: string;
  created_at: number;
}

export type JobStatus = 'running' | 'exited' | 'unknown';

export interface Job {
  job_id: JobId;
  session_id: SessionId;
  command: string;
  pid: number | null;
  started_at: number;
  status: JobStatus;
  exit_code: number | null;
  ended_at: number | null;
}

// ---- watchguard (PROTOCOL_ADDITIONS "Watchguard") ----

/** When the watchguard checks: after every turn end, or every `interval_minutes` while idle. */
export type WatchTrigger = 'turn_end' | 'interval' | 'unknown';

export interface WatchSettings {
  /** false keeps the watch (state `off`) but checks nothing. */
  enabled: boolean;
  trigger: WatchTrigger;
  /** 1..=1440 (default 10). */
  interval_minutes: number;
  /** 0..=100 (default 5; 0 only reports). */
  max_nudges: number;
  /** The judge (`provider/model`); null = deepseek flash when configured, else the session's model. */
  model: ModelRef | null;
  /** What this watch's checks may cost, USD (default 0.25). */
  budget_usd: number;
}

export type WatchState = 'watching' | 'nudged' | 'done' | 'needs_user' | 'stopped' | 'off' | 'unknown';
export type WatchVerdict = 'on_track' | 'stuck' | 'drifting' | 'done' | 'needs_user' | 'unknown';

export interface WatchCheck {
  verdict: WatchVerdict;
  /** One sentence from the judge (plain text). */
  reason: string;
  at: number;
  nudged: boolean;
}

/** A session's watch: `Session.meta.watchguard`, `get_watch`, `watch_status`. */
export interface WatchStatus {
  /** Changes when the objective changes. */
  id: string;
  objective: string;
  settings: WatchSettings;
  state: WatchState;
  /** `nudge_cap` or `budget` when a limit stopped the watch. */
  stop_reason: string | null;
  last_verdict: WatchCheck | null;
  nudges_used: number;
  cost_usd: number;
  checks: number;
  last_error: string | null;
  started_at: number;
  updated_at: number;
}

// ---- compaction (Session.meta.compaction + compact_session) ----

export const COMPACTION_META_KEY = 'compaction';

/** Non-destructive compaction state stored in `Session.meta.compaction`. */
export interface CompactionState {
  first_kept_seq: number;
  checkpoint: string;
  count: number;
  compacted_at: number;
  tokens_before: number;
  tokens_after: number;
  focus: string | null;
}

// ---- agents (Session.meta.agent; docs/SUBAGENTS_PLAN.md) ----

export const AGENT_META_KEY = 'agent';

/** `explore` agents are read-only; `general` agents take the parent's mode. */
export type AgentKind = 'explore' | 'general' | 'unknown';
/** `model`: started by the parent's `task` tool; `user`: started from a client. */
export type AgentSpawnedBy = 'model' | 'user' | 'unknown';

/**
 * A child session the daemon runs as an agent of its parent (`Session.parent_id`). Daemon-owned
 * `Session.meta.agent`; a session with a `parent_id` but without it (a fork) is not an agent.
 */
export interface AgentMeta {
  kind: AgentKind;
  /** Also the session title. */
  description: string;
  spawned_by: AgentSpawnedBy;
  /** The parent's `task` call that started it (null when a client started it). */
  parent_call_id: string | null;
  /** 1 = child of a top-level session. */
  depth: number;
  /** Last message seq whose outcome reached the parent (null: none yet). */
  reported_seq: number | null;
  /** The agent works in a git worktree of its own (`task { worktree: true }`); null: in its lead's folder. */
  worktree: AgentWorktree | null;
  /** Its type, as it was when it started (`null`: a plain explore or general agent). */
  type?: AgentType | null;
  /** The parts its report should have and has not, after codado asked once more. */
  missing?: string[];
  /** Its type's limits it passed, in words (they only warn). */
  over?: string[];
}

// ---- agent types (docs/AGENT_TYPES.md) ----------------------------------------------------------

export interface AgentTypeLimits {
  steps?: number | null;
  usd?: number | null;
  minutes?: number | null;
}

/** A kind of agent: what it may use, what it must deliver and how it works. */
export interface AgentType {
  name: string;
  description: string;
  base: AgentKind;
  models?: ModelRef[];
  /** A model that holds at least this many tokens. */
  context?: number | null;
  effort?: Effort | null;
  /** The only tools it keeps of its base's; empty = all. */
  tools?: string[];
  /** The parts its report must have. */
  result?: string[];
  limits?: AgentTypeLimits;
  /** null = as the chat is set. */
  worktree?: boolean | null;
  instructions?: string;
}

export type AgentTypeSource = 'built_in' | 'user' | 'project';
export type AgentTypeState = 'active' | 'pending' | 'denied' | 'broken';

export interface AgentTypeView extends AgentType {
  source: AgentTypeSource;
  state: AgentTypeState;
  path?: string | null;
  fingerprint?: string | null;
  problem?: string | null;
  /** Another type of the same name is used instead. */
  overridden?: boolean;
}

export interface AgentTypesResult {
  types: AgentTypeView[];
  user_dir: string;
  project_dir?: string | null;
  /** Tools of a `general` and of an `explore` agent. */
  tools: string[];
  read_tools: string[];
}

// ---- agent worktrees and groups (docs/AGENT_WORKTREES_PLAN.md, docs/CONNECTED_AGENTS_PLAN.md) --

/** What became of an agent's worktree. */
export type WorktreeState = 'active' | 'merged' | 'kept' | 'discarded' | 'unknown';

/** An agent's git worktree (`meta.agent.worktree`): a checkout of the lead's repository on a branch of its own. */
export interface AgentWorktree {
  /** The worktree's folder. */
  path: string;
  /** `codado/<slug>-<8 hex>`. */
  branch: string;
  /** The commit the branch was cut from (the lead's HEAD then). */
  base: string;
  /** The top level of the lead's checkout, where a merge goes. */
  repo: string;
  /** The lead's branch when the agent started (null: detached HEAD). */
  lead_branch: string | null;
  /** Uncommitted files in the lead's checkout when the agent started. */
  dirty_at_start: number;
  /** Those were copied into the worktree (`carry_changes`). */
  carried: boolean;
  carried_commit: string | null;
  state: WorktreeState;
  /** When it was merged, kept or discarded. */
  resolved_at: number | null;
}

export type WorktreeAction = 'merge' | 'keep' | 'discard';

export interface WorktreeFileChange {
  path: string;
  /** `added`, `modified`, `deleted` or `renamed`. */
  status: string;
  additions: number;
  deletions: number;
  binary: boolean;
}

/** `agent_worktree_diff`: the agent's own changes, committed and not. */
export interface AgentWorktreeDiff {
  worktree: AgentWorktree;
  commits: number;
  files: WorktreeFileChange[];
  /** Files changed and not committed yet. */
  uncommitted: number;
  /** The unified diff, shortened when `truncated`. */
  patch: string;
  truncated: boolean;
}

export type ResolveOutcome = 'merged' | 'applied' | 'kept' | 'discarded' | 'nothing' | 'conflict' | 'blocked' | 'unknown';

/** `resolve_agent_worktree`: a conflict or a blocked merge is an answer, not an error. */
export interface ResolveWorktreeResult {
  outcome: ResolveOutcome;
  message: string;
  /** Conflicting files, or files in the way. */
  conflicts: string[];
  /** The merge commit. */
  commit: string | null;
}

/** A session's agent defaults (`meta.agent_options`, `set_agent_options`). */
export interface AgentOptions {
  /** Its `general` agents work in git worktrees unless `task` says otherwise. */
  worktrees: boolean;
  /** The manager disposition (top-level sessions): orchestrate agents, rarely interrupt. */
  manager: boolean;
  /** The models the session's agents may use; absent or empty = no list (the session's own model). */
  models?: ModelRef[];
}

/** One post on an agent group's board. */
export interface BoardEntry {
  seq: number;
  at: number;
  author: SessionId;
  /** The author's agent description, or the root's title. */
  label: string;
  text: string;
}

export type AgentLinkKind = 'spawn' | 'message' | 'report' | 'board' | 'merge' | 'unknown';

/** What passed between two members of an agent group (`agent_link`). */
export interface AgentLink {
  from: SessionId;
  /** null: everyone (a board post). */
  to: SessionId | null;
  kind: AgentLinkKind;
  at: number;
  /** The start of what was said, on one line. */
  text: string | null;
}

/** `get_agent_group`. */
export interface AgentGroup {
  root: SessionId;
  board: BoardEntry[];
  links: AgentLink[];
}

export interface CompactSessionResult {
  session: Session;
  context: ContextBreakdown | null;
  tokens_before: number;
  tokens_after: number;
  messages_compacted: number;
}

// ---- forks, rewind, removing messages (docs/FORKS_PLAN.md) ----

export const FORK_META_KEY = 'fork';
export type ForkPosition = 'before' | 'after';
export type DiscardScope = 'turn' | 'from_here' | 'answer';

/** A fork's `Session.meta.fork`. */
export interface ForkMeta {
  from_session: SessionId;
  from_message: MessageId;
  from_seq: number;
  position: ForkPosition;
  forked_at: number;
  /** Files the source changed after the fork point; they stay as they are on disk. */
  changed_files: string[];
}

/** A message handed back to a composer. */
export interface MessageDraft {
  text: string;
  attachments: AttachmentMeta[];
}

export interface ForkSessionResult {
  session: Session;
  draft: MessageDraft | null;
  changed_files: string[];
  copied_messages: number;
}

export interface DiscardMessagesResult {
  message_ids: MessageId[];
  removed_at: number;
  changed_files: string[];
  /** The compaction summary was dropped; the next send summarizes again from the raw messages. */
  summary_reset: boolean;
  draft: MessageDraft | null;
  context_tokens: number;
}

export interface RestoreMessagesResult {
  message_ids: MessageId[];
  summary_reset: boolean;
  context_tokens: number;
}

export interface EraseMessagesResult {
  message_ids: MessageId[];
}

// ---- rewinding files (docs/CHECKPOINTS_PLAN.md) ----

/** `Session.meta` key listing the session's latest file rewinds (`FileRewindRecord`, latest first, at most 20). */
export const FILE_REWINDS_META_KEY = 'file_rewinds';

/** What applying a rewind does to one file; `unknown` (a newer daemon): nothing to do. */
export type RewindAction = 'restore' | 'delete' | 'none' | 'unknown';
/** Where one file stands for a rewind; `unknown` (a newer daemon): nothing to do. */
export type RewindFileState = 'ready' | 'conflict' | 'unchanged' | 'unavailable' | 'unknown';

/** One file in a `FileRewindPreview`. */
export interface RewindFile {
  /** Absolute, as the tool resolved it; what `overwrite` and `skip` name. */
  path: string;
  /** Relative to the session's folder when inside it (for showing). */
  display: string;
  action: RewindAction;
  state: RewindFileState;
  /** Why (`unavailable`, `conflict`). */
  reason: string | null;
  /** Unified diff from what is on disk now to what the rewind writes; none for binary or very large files. */
  diff: string | null;
  added: number;
  removed: number;
  binary: boolean;
  /** Bytes on disk now (null: no file). */
  size_now: number | null;
  /** Bytes after the rewind (null: no file). */
  size_after: number | null;
  /** Something else changed the file between two of the agent's changes: rewinding it undoes that too. */
  changed_between: boolean;
  /** The sessions whose changes are rewound (the session itself and/or its agents). */
  sessions: SessionId[];
  /** How many recorded changes the rewind covers. */
  changes: number;
}

/** A command (`shell`) that ran in the rewound range: what it changed is not rewound. */
export interface RewindCommand {
  session_id: SessionId;
  command: string;
}

/** `result` of `preview_file_rewind`. */
export interface FileRewindPreview {
  files: RewindFile[];
  /** Commands that ran in the rewound range, capped. */
  commands: RewindCommand[];
  /** All of them, listed or not. */
  command_count: number;
  /** Agents whose changes are included. */
  agents: number;
  /** More files changed than are listed. */
  truncated: boolean;
}

/** A file a rewind could not change. */
export interface RewindFailure {
  path: string;
  error: string;
}

/** `result` of `rewind_files`. */
export interface RewindFilesResult {
  /** The rewind, for undoing it; null when no file changed. */
  rewind_id: string | null;
  restored: string[];
  deleted: string[];
  /** Kept as they are: conflicts not named in `overwrite`, files in `skip`, unavailable ones. */
  kept: string[];
  failed: RewindFailure[];
  /** With `conversation`: what leaving the context did (`draft` goes back to the composer). */
  discarded: DiscardMessagesResult | null;
}

/** One entry of `Session.meta.file_rewinds`: how clients offer to undo a rewind. */
export interface FileRewindRecord {
  id: string;
  /** The files went back to just before this message (null for an undo). */
  message_id: MessageId | null;
  /** The rewind this one undid. */
  undoes: string | null;
  at: number;
  /** Files it changed. */
  files: number;
  /** When it was undone. */
  undone_at: number | null;
}

// ---- optimize prompt (docs/PROMPT_HELPER_PLAN.md) ----

export const PROMPT_HELPER_META_KEY = 'prompt_helper';

export interface PromptHelperResult {
  helper_id: SessionId;
  model: ModelRef;
  /** So it can be loaded at once: `session_upserted` may arrive after this answer. */
  session: Session;
}

// ---------------------------------------------------------------------------------------------
// Protocol envelope (protocol.rs)

/** `<data_dir>/daemon.json`. Only the Electron main process ever holds `token`. */
export interface DaemonInfo {
  pid: number;
  port: number;
  token: string;
  version: string;
  protocol_version: number;
  started_at: number;
}

/**
 * What the renderer may know about the daemon (never the token). `features` = the hello's
 * `features` (empty or absent from older daemons, and before the hello answered).
 */
export type DaemonPublicInfo = Omit<DaemonInfo, 'token'> & { features?: string[]; build?: BuildInfo | null; exe?: string | null; app_container?: string | null };

/** The source a codado binary was built from (`codado version --json`, `HelloResult.build`). */
export interface BuildInfo {
  /** Short git hash, or "unknown" outside a git checkout. */
  commit: string;
  /** Commit time, Unix seconds (0 when unknown): orders builds of different commits. */
  commit_time: number;
  dirty: boolean;
}

/** `HelloResult.features`: `send_message` deduplicates by `client_msg_id`, and queued and user messages carry it. */
export const FEATURE_CLIENT_MSG_ID = 'client_msg_id';
/** `abort` honours `keep_agents` (hello `features`): stop a session and leave its agents working. */
export const FEATURE_ABORT_KEEP_AGENTS = 'abort_keep_agents';
/**
 * A `safety.allow` exception may be an `exact_command` (hello `features`). Without it, a client
 * never sends one, and never offers an exception that an older daemon would read as a prefix.
 */
export const FEATURE_SAFETY_EXACT = 'safety_exact';

export interface HelloResult {
  protocol_version: number;
  daemon_version: string;
  pid: number;
  /** Optional behaviours a command probe cannot detect (`client_msg_id`); [] from older daemons. */
  features: string[];
  /** The build the daemon runs; absent from daemons older than build stamps. */
  build?: BuildInfo | null;
  /**
   * The executable the daemon runs from (on Windows its private copy under `<data>\bin`), so the
   * app can restart it on the same build (`<exe> upgrade`). Absent from older daemons.
   */
  exe?: string | null;
  /**
   * The packaged (MSIX) Windows app whose container the daemon runs in: Windows gives it its own
   * copy of %APPDATA% and %LOCALAPPDATA%, so it reads another config.toml and keeps other sessions
   * than a daemon started from an ordinary terminal. Absent outside a package and from older daemons.
   */
  app_container?: string | null;
}

/** `result` of `get_session`. */
export interface SessionSnapshot {
  session: Session;
  messages: Message[];
  /** Permission requests still waiting for an answer. */
  pending_permissions: PermissionRequest[];
  /**
   * The session's last `usage_updated.context` (the daemon keeps it in memory), so an opened
   * session shows its context breakdown before the next request. Null when the daemon has none
   * yet (no request since it started) and from older daemons. Always present after validation
   * (optional in the type for hand-built snapshots).
   */
  context?: ContextBreakdown | null;
}

/** `result` of `send_message`. */
export interface SendResult {
  message_id: MessageId;
  /** True when the message waits in the session queue instead of starting now. */
  queued: boolean;
  /**
   * The session already had this send's `client_msg_id`: nothing was added; `message_id` and
   * `queued` describe the earlier message. Omitted on the wire when false; always present after
   * validation (optional in the type so local results may omit it).
   */
  duplicate?: boolean;
}

export interface ErrorInfo {
  code: string;
  message: string;
}

/** `{}` results. */
export type EmptyResult = Record<string, never>;

export type Delta =
  | { kind: 'text'; text: string }
  | { kind: 'reasoning'; text: string }
  | { kind: 'tool_input'; text: string }
  | { kind: 'tool_output'; text: string }
  | { kind: 'unknown' };

// ---------------------------------------------------------------------------------------------
// Commands (client → daemon). `{ id, cmd: Command }` frames.

export type Command =
  | { type: 'hello'; protocol_version: number; client: string; /** optional first-frame auth (PROTOCOL_ADDITIONS) */ token?: string }
  | { type: 'list_sessions' }
  | {
      type: 'create_session';
      cwd: string;
      model?: ModelRef | null;
      title?: string | null;
      effort?: Effort | null;
      permission_mode?: PermissionMode | null;
      parent_id?: SessionId | null;
      group_id?: string | null;
      tags?: string[];
    }
  | { type: 'get_session'; session_id: SessionId }
  | { type: 'delete_session'; session_id: SessionId }
  | { type: 'rename_session'; session_id: SessionId; title: string }
  | { type: 'subscribe'; session_id: SessionId }
  | { type: 'unsubscribe'; session_id: SessionId }
  | {
      type: 'send_message';
      session_id: SessionId;
      text: string;
      attachments?: AttachmentId[];
      delivery?: Delivery;
      origin?: MessageOrigin | null;
      /**
       * The client's id for this send (1 to 128 printable ASCII characters). A daemon with the
       * `client_msg_id` feature adds a send whose id the session already has only once (the
       * answer then has `duplicate: true`); older daemons ignore it.
       */
      client_msg_id?: string;
      /** See `QueuedMessage.keep_tools`; older daemons ignore it. */
      keep_tools?: boolean;
    }
  | { type: 'abort'; session_id: SessionId; keep_agents?: boolean }
  /** `pattern`: one of the request's `always_options` (with `allow_always`); otherwise its own pattern is remembered. */
  | { type: 'respond_permission'; request_id: RequestId; decision: PermissionDecision; note?: string | null; pattern?: string | null }
  | { type: 'set_model'; session_id: SessionId; model: ModelRef; effort?: Effort | null }
  | { type: 'set_permission_mode'; session_id: SessionId; mode: PermissionMode }
  | { type: 'list_models' }
  | { type: 'refresh_models' }
  /** Second step of "delete and scrub": compacts the store so deleted data leaves the files. Blocks writes while it runs. */
  | { type: 'scrub_store' }
  | { type: 'shutdown'; mode?: ShutdownMode }
  // ---- PROTOCOL_ADDITIONS (optional) ----
  | { type: 'list_files'; session_id?: SessionId | null; /** required when session_id is absent */ cwd?: string | null; query: string; /** default 50, at most 1000 */ limit?: number | null }
  | { type: 'get_config' }
  | {
      type: 'update_config';
      patch: ConfigPatch;
      /** `ConfigView.revision` the patch was built from: refused with `stale` if the settings changed since. */
      base_revision?: number | null;
    }
  | { type: 'dismiss_config_notice'; id: string }
  | { type: 'set_api_key'; provider: string; /** null = remove */ key: string | null }
  | { type: 'test_provider'; provider: string }
  | { type: 'list_search_engines' }
  | { type: 'set_search_key'; engine: string; /** null = remove */ key: string | null }
  | { type: 'test_search_engine'; engine: string }
  /** The `browser` tool's browser, solving services, spending and saved logins. */
  | { type: 'browser_status' }
  /** Downloads Chrome for Testing into codado's data directory (can take minutes). */
  | { type: 'install_browser' }
  /** Closes codado's browser and deletes its profile: every site signed out (saved logins stay). */
  | { type: 'clear_browser_profile' }
  | { type: 'set_solver_key'; service: string; /** null = remove */ key: string | null }
  /** Asks a solving service for the account's balance (free). */
  | { type: 'test_solver'; service: string }
  /** Adds or replaces a saved login; `password: null` keeps the stored one. */
  | { type: 'set_browser_login'; name: string; site: string; username: string; password: string | null }
  | { type: 'remove_browser_login'; name: string }
  | { type: 'reveal_browser_login'; name: string }
  /**
   * Where this client is, and whether it shows the browser's pages in a pane of its own (`dock`).
   * Lasts for the connection: sent again after every reconnect and whenever either changes.
   */
  | { type: 'browser_client'; dock?: boolean; home?: ScreenPoint | null }
  /**
   * This connection's single live view of a session's browser (`session_id: null` stops it):
   * the tab to show (null: follow the agent), the pane's CSS size (integers) and devicePixelRatio.
   */
  | { type: 'browser_view'; session_id?: SessionId | null; tab?: string | null; width?: number | null; height?: number | null; scale?: number | null }
  /** The client drew `browser_frame` `frame` (or dropped it): the next one may come. */
  | { type: 'browser_view_ack'; frame: number }
  /** The user's input in the pane, to the viewed tab (or `tab`). */
  | { type: 'browser_input'; session_id: SessionId; tab?: string | null; input: BrowserInputEvent }
  /** Pop the session's browser out as its own window (on the app's monitor, in front) or dock it back. */
  | { type: 'browser_window'; session_id: SessionId; popped: boolean }
  /** The notes of the `memory` tool, about the user and every project. */
  | { type: 'list_memories' }
  /** Write a note; one of the same name and project is replaced. */
  | { type: 'save_memory'; project?: string | null; name: string; description: string; kind: MemoryKind; text: string }
  | { type: 'delete_memory'; project?: string | null; name: string }
  /** The agent types; `project`: a folder whose own ones count too. */
  | { type: 'list_agent_types'; project?: string | null }
  | { type: 'save_agent_type'; project?: string | null; replaces?: string | null; path?: string | null; agent_type: AgentType }
  | { type: 'delete_agent_type'; project?: string | null; name: string; path?: string | null }
  | { type: 'trust_agent_type'; project: string; name: string; path?: string | null; allow: boolean | null; fingerprint?: string | null }
  /** Open a terminal in the session's folder (`shell`: `powershell`, `bash`, `cmd`; null: the default). */
  | { type: 'terminal_open'; session_id: SessionId; shell?: string | null; cols: number; rows: number }
  | { type: 'terminal_list'; session_id: SessionId | null }
  /** Show a terminal: `terminal_output` events, what it printed so far first. */
  | { type: 'terminal_attach'; terminal_id: string; cols: number; rows: number }
  | { type: 'terminal_detach'; terminal_id?: string | null }
  /** Everything up to `offset` was drawn; only so much is sent ahead of this. */
  | { type: 'terminal_ack'; terminal_id: string; offset: number }
  | { type: 'terminal_input'; terminal_id: string; data: string }
  | { type: 'terminal_resize'; terminal_id: string; cols: number; rows: number }
  | { type: 'terminal_close'; terminal_id: string }
  /** The Run button: types the command at an empty prompt of that shell, in a new terminal if need be. */
  | { type: 'terminal_run'; session_id: SessionId; command: string; shell?: string | null; cols: number; rows: number }
  | { type: 'lsp_status' }
  /** What the `desktop` tool did lately (Settings › Desktop control). */
  | { type: 'desktop_activity' }
  | { type: 'list_provider_presets' }
  | { type: 'add_provider'; id: string; preset: string | null; base_url: string | null; api_key: string | null; force: boolean }
  | { type: 'remove_provider'; id: string }
  /** Change a provider's address, headers or model-list settings; a changed connection is tested first (nothing saved on failure unless `force`). */
  | ({ type: 'update_provider'; id: string; api_key?: string | null; force?: boolean } & ProviderEdit)
  | { type: 'search_sessions'; query: string; /** default 30, clamped to 1..=200 */ limit?: number | null }
  | { type: 'usage_summary'; since: number }
  | { type: 'list_providers' }
  | { type: 'get_workspace_info'; cwd: string }
  | { type: 'list_allow_rules'; session_id: SessionId }
  | { type: 'remove_allow_rule'; session_id: SessionId; rule_id: string }
  | { type: 'list_jobs'; session_id: SessionId | null }
  | { type: 'update_queued'; session_id: SessionId; message_id: MessageId; text: string }
  | { type: 'remove_queued'; session_id: SessionId; message_id: MessageId }
  | { type: 'promote_queued'; session_id: SessionId; message_id: MessageId }
  /**
   * Run the last user turn again after it failed or was stopped, without repeating the user's
   * message: the trailing failed/aborted answers become `discarded` (`messages_discarded`) and a
   * new turn starts. `invalid` while a turn runs or when the last turn completed.
   */
  | { type: 'retry_turn'; session_id: SessionId }
  /** Stop a background job (its process tree) without a permission prompt; `job_exited` follows. `not_found` for an unknown job. */
  | { type: 'kill_job'; job_id: JobId }
  /** Start or change the session's watchguard. Settings fields left out take their defaults. */
  | { type: 'set_watch'; session_id: SessionId; objective: string; settings?: Partial<WatchSettings> }
  | { type: 'clear_watch'; session_id: SessionId }
  | { type: 'get_watch'; session_id: SessionId }
  /** Summarize older turns into a structured handoff checkpoint while preserving plans, todos, watchguard, modified files, and recent messages. */
  | { type: 'compact_session'; session_id: SessionId; focus?: string | null }
  /** A new session with the context up to a message; the source is not touched. */
  | {
      type: 'fork_session';
      session_id: SessionId;
      message_id: MessageId;
      position?: ForkPosition;
      title?: string | null;
      model?: ModelRef | null;
      effort?: Effort | null;
    }
  /** Take messages out of the context (`messages_discarded` follows). `invalid` while a turn runs. */
  | { type: 'discard_messages'; session_id: SessionId; message_id: MessageId; scope: DiscardScope; allow_summary_reset?: boolean }
  /** Put removed messages back (`messages_restored` follows). */
  | { type: 'restore_messages'; session_id: SessionId; message_ids: MessageId[]; allow_summary_reset?: boolean }
  /** Erase removed messages for good (`messages_erased` follows); their spend stays. */
  | { type: 'erase_messages'; session_id: SessionId; message_ids: MessageId[] }
  /**
   * What rewinding the files would do; changes nothing. `message_id`: back to just before that
   * message; `rewind_id`: undoing that rewind. Exactly one of them.
   */
  | { type: 'preview_file_rewind'; session_id: SessionId; message_id?: MessageId; rewind_id?: string }
  /**
   * Rewinds the files as the preview describes. Conflicts are kept unless `overwrite` names them;
   * `skip` keeps ready files. `conversation`: the message and everything after it also leave the
   * context (`discard_messages` with `from_here`). `invalid` while the session or an agent runs.
   */
  | {
      type: 'rewind_files';
      session_id: SessionId;
      message_id?: MessageId;
      rewind_id?: string;
      overwrite?: string[];
      skip?: string[];
      conversation?: boolean;
      allow_summary_reset?: boolean;
    }
  /** A hidden, short-lived session of a quick model that improves `draft`. */
  | { type: 'start_prompt_helper'; session_id?: SessionId | null; cwd?: string | null; draft: string; attachments?: string[]; model?: ModelRef | null }
  /** Ends a prompt helper: its spend moves to its parent and it is deleted. */
  | { type: 'close_prompt_helper'; helper_id: SessionId }
  | { type: 'archive_session'; session_id: SessionId; archived: boolean }
  /** MCP servers of the user and, with `cwd`, of the project there (`.mcp.json`). */
  | { type: 'list_mcp_servers'; cwd?: string | null }
  | { type: 'add_mcp_server'; name: string; server: McpServerEdit }
  | { type: 'update_mcp_server'; name: string; server: McpServerEdit }
  | { type: 'remove_mcp_server'; name: string }
  /** Starts a server again (its failure count resets). `project` names a project server's directory. */
  | { type: 'restart_mcp_server'; name: string; project?: string | null }
  | { type: 'mcp_server_log'; name: string; project?: string | null }
  /**
   * Approve (`true`), refuse (`false`) or forget (null) a project server. `fingerprint` (its status's) names the
   * entry the user saw: required to approve; a changed entry is refused (`invalid`).
   */
  | { type: 'trust_mcp_server'; project: string; name: string; allow: boolean | null; fingerprint?: string | null }
  /** Starts signing in to a remote server: open `url` in the browser. */
  | { type: 'mcp_sign_in'; name: string; project?: string | null }
  | { type: 'mcp_sign_out'; name: string; project?: string | null }
  | { type: 'list_mcp_context'; session_id?: SessionId | null; cwd?: string | null }
  | { type: 'get_mcp_prompt'; session_id?: SessionId | null; cwd?: string | null; server: string; name: string; arguments?: Record<string, string> }
  | { type: 'read_mcp_resource'; session_id?: SessionId | null; cwd?: string | null; server: string; uri: string }
  | {
      type: 'complete_mcp_argument';
      session_id?: SessionId | null;
      cwd?: string | null;
      server: string;
      prompt?: string | null;
      template?: string | null;
      argument: string;
      value: string;
      arguments?: Record<string, string>;
    }
  /** What an agent changed in its git worktree. */
  | { type: 'agent_worktree_diff'; session_id: SessionId }
  /** Merge, keep or discard an agent's worktree (the user decides: no prompt). */
  | { type: 'resolve_agent_worktree'; session_id: SessionId; action: WorktreeAction }
  /** A session's agent defaults; a field left out keeps its value. */
  | { type: 'set_agent_options'; session_id: SessionId; worktrees?: boolean; manager?: boolean; models?: ModelRef[] }
  /** The agent group of a session: root, board, recent links. */
  | { type: 'get_agent_group'; session_id: SessionId };

export type CommandType = Command['type'];
export type CommandOf<T extends CommandType> = Extract<Command, { type: T }>;

/** Result type of every command (`response.result`). */
export interface CommandResults {
  hello: HelloResult;
  list_sessions: Session[];
  create_session: Session;
  get_session: SessionSnapshot;
  delete_session: EmptyResult;
  rename_session: EmptyResult;
  subscribe: EmptyResult;
  unsubscribe: EmptyResult;
  send_message: SendResult;
  abort: AbortResult;
  respond_permission: EmptyResult;
  set_model: EmptyResult;
  set_permission_mode: EmptyResult;
  list_models: ModelInfo[];
  refresh_models: ModelInfo[];
  scrub_store: EmptyResult;
  shutdown: EmptyResult;
  list_files: ListFilesResult;
  get_config: { config: ConfigView };
  update_config: { config: ConfigView };
  dismiss_config_notice: { config: ConfigView };
  set_api_key: SetApiKeyResult;
  test_provider: TestProviderResult;
  list_search_engines: { engines: SearchEngineStatus[] };
  set_search_key: SetSearchKeyResult;
  test_search_engine: TestSearchEngineResult;
  browser_status: BrowserStatusResult;
  install_browser: BrowserStatusResult;
  clear_browser_profile: BrowserStatusResult;
  set_solver_key: SetSolverKeyResult;
  test_solver: TestSolverResult;
  set_browser_login: BrowserLoginsResult;
  remove_browser_login: BrowserLoginsResult;
  reveal_browser_login: RevealBrowserLoginResult;
  browser_client: EmptyResult;
  browser_view: BrowserViewState;
  browser_view_ack: EmptyResult;
  browser_input: EmptyResult;
  browser_window: BrowserViewState;
  list_memories: ListMemoriesResult;
  save_memory: MemoryNote;
  delete_memory: EmptyResult;
  list_agent_types: AgentTypesResult;
  save_agent_type: AgentTypeView;
  delete_agent_type: EmptyResult;
  trust_agent_type: AgentTypeView;
  terminal_open: TerminalInfo;
  terminal_list: TerminalListResult;
  terminal_attach: TerminalInfo;
  terminal_detach: EmptyResult;
  terminal_ack: EmptyResult;
  terminal_input: EmptyResult;
  terminal_resize: EmptyResult;
  terminal_close: EmptyResult;
  terminal_run: TerminalInfo;
  lsp_status: LspStatusResult;
  desktop_activity: DesktopActivityResult;
  list_provider_presets: { presets: ProviderPreset[] };
  add_provider: AddProviderResult;
  remove_provider: Record<string, never>;
  update_provider: UpdateProviderResult;
  search_sessions: SearchSessionsResult;
  usage_summary: UsageSummary;
  list_providers: { providers: ProviderStatus[] };
  get_workspace_info: WorkspaceInfo;
  list_allow_rules: { rules: AllowRule[] };
  remove_allow_rule: EmptyResult;
  list_jobs: { jobs: Job[] };
  update_queued: EmptyResult;
  remove_queued: EmptyResult;
  promote_queued: EmptyResult;
  retry_turn: EmptyResult;
  /** The job afterwards: `exited` with `exit_code: null` (killed), or still `running` when not reaped within 5 s. */
  kill_job: { job: Job };
  set_watch: { watch: WatchStatus };
  clear_watch: EmptyResult;
  get_watch: { watch: WatchStatus | null };
  compact_session: CompactSessionResult;
  fork_session: ForkSessionResult;
  discard_messages: DiscardMessagesResult;
  restore_messages: RestoreMessagesResult;
  erase_messages: EraseMessagesResult;
  preview_file_rewind: FileRewindPreview;
  rewind_files: RewindFilesResult;
  start_prompt_helper: PromptHelperResult;
  close_prompt_helper: EmptyResult;
  archive_session: EmptyResult;
  list_mcp_servers: ListMcpServersResult;
  add_mcp_server: { server: McpServerStatus };
  update_mcp_server: { server: McpServerStatus };
  remove_mcp_server: EmptyResult;
  restart_mcp_server: { server: McpServerStatus };
  mcp_server_log: { lines: string[] };
  trust_mcp_server: { server: McpServerStatus };
  mcp_sign_in: { url: string };
  mcp_sign_out: EmptyResult;
  list_mcp_context: ListMcpContextResult;
  get_mcp_prompt: McpPromptResult;
  read_mcp_resource: McpResourceResult;
  complete_mcp_argument: { values: string[] };
  agent_worktree_diff: AgentWorktreeDiff;
  resolve_agent_worktree: ResolveWorktreeResult;
  set_agent_options: AgentOptions;
  get_agent_group: AgentGroup;
}

export type ResultOf<T extends CommandType> = CommandResults[T];

/** Commands added by PROTOCOL_ADDITIONS.md: an older daemon rejects them; hide dependent UI. */
export const OPTIONAL_COMMANDS = [
  'list_files',
  'get_config',
  'update_config',
  'dismiss_config_notice',
  'set_api_key',
  'test_provider',
  'list_search_engines',
  'set_search_key',
  'test_search_engine',
  'browser_status',
  'install_browser',
  'clear_browser_profile',
  'set_solver_key',
  'test_solver',
  'set_browser_login',
  'remove_browser_login',
  'reveal_browser_login',
  'browser_client',
  'browser_view',
  'browser_view_ack',
  'browser_input',
  'browser_window',
  'list_memories',
  'save_memory',
  'delete_memory',
  'list_agent_types',
  'save_agent_type',
  'delete_agent_type',
  'trust_agent_type',
  'terminal_open',
  'terminal_list',
  'terminal_attach',
  'terminal_detach',
  'terminal_ack',
  'terminal_input',
  'terminal_resize',
  'terminal_close',
  'terminal_run',
  'lsp_status',
  'desktop_activity',
  'list_provider_presets',
  'add_provider',
  'remove_provider',
  'update_provider',
  'search_sessions',
  'usage_summary',
  'list_providers',
  'get_workspace_info',
  'list_allow_rules',
  'remove_allow_rule',
  'list_jobs',
  'update_queued',
  'remove_queued',
  'promote_queued',
  'retry_turn',
  'kill_job',
  'scrub_store',
  'set_watch',
  'clear_watch',
  'get_watch',
  'compact_session',
  'fork_session',
  'discard_messages',
  'restore_messages',
  'erase_messages',
  'preview_file_rewind',
  'rewind_files',
  'start_prompt_helper',
  'close_prompt_helper',
  'archive_session',
  'list_mcp_servers',
  'add_mcp_server',
  'update_mcp_server',
  'remove_mcp_server',
  'restart_mcp_server',
  'mcp_server_log',
  'trust_mcp_server',
  'mcp_sign_in',
  'mcp_sign_out',
  'list_mcp_context',
  'get_mcp_prompt',
  'read_mcp_resource',
  'complete_mcp_argument',
  'agent_worktree_diff',
  'resolve_agent_worktree',
  'set_agent_options',
  'get_agent_group',
] as const satisfies readonly CommandType[];
export type OptionalCommand = (typeof OPTIONAL_COMMANDS)[number];

export interface ClientFrame {
  id: number;
  cmd: Command;
}

// ---------------------------------------------------------------------------------------------
// Events (daemon → client)
//
// Session-level events go to every client: session_upserted, session_deleted, session_status,
// usage_updated, permission_requested, permission_resolved, models_updated, notice without
// session_id, and (additions) session_activity, provider_status, job_started, job_exited,
// config_updated, watch_status, safety_hit. Message/part events (message_started, part_*, message_finished,
// messages_discarded, notice with session_id) go only to subscribers of that session.
// browser_frame and browser_view_state go only to the connection that asked for a `browser_view`
// (never part of a snapshot; the client routes them past the store, see ../browserView.ts).

export type Event =
  | { type: 'session_upserted'; session: Session }
  | { type: 'session_deleted'; session_id: SessionId }
  | { type: 'session_status'; session_id: SessionId; status: SessionStatus }
  | { type: 'message_started'; session_id: SessionId; message: Message }
  | { type: 'part_started'; session_id: SessionId; message_id: MessageId; index: number; part: Part }
  | { type: 'part_delta'; session_id: SessionId; message_id: MessageId; index: number; delta: Delta }
  | { type: 'part_updated'; session_id: SessionId; message_id: MessageId; index: number; part: Part }
  | {
      type: 'message_finished';
      session_id: SessionId;
      message_id: MessageId;
      usage: Usage | null;
      finish: FinishReason | null;
      error: string | null;
      /** When the response ended (= the message's `finished_at`); null from older daemons. Always present after validation. */
      finished_at?: number | null;
    }
  /**
   * These messages became `discarded` (subscribers only; part of the snapshot): `retry_turn`'s failed
   * attempts, or with `removed_at` what the user removed from the context.
   */
  | { type: 'messages_discarded'; session_id: SessionId; message_ids: MessageId[]; removed_at?: number | null }
  /** `restore_messages` put these back into the context (subscribers only; part of the snapshot). */
  | { type: 'messages_restored'; session_id: SessionId; message_ids: MessageId[] }
  /** `erase_messages` emptied these for good (subscribers only; part of the snapshot). */
  | { type: 'messages_erased'; session_id: SessionId; message_ids: MessageId[] }
  | { type: 'permission_requested'; session_id: SessionId; request: PermissionRequest }
  | { type: 'permission_resolved'; session_id: SessionId; request_id: RequestId; decision: PermissionDecision }
  | { type: 'usage_updated'; session_id: SessionId; totals: UsageTotals; context: ContextBreakdown | null }
  | { type: 'notice'; session_id: SessionId | null; level: NoticeLevel; message: string }
  | { type: 'models_updated'; count: number }
  // ---- PROTOCOL_ADDITIONS ----
  | ({ type: 'session_activity' } & SessionActivity)
  | { type: 'provider_status'; status: ProviderStatus }
  | { type: 'job_started'; job: Job }
  | { type: 'job_exited'; job: Job }
  | { type: 'config_updated'; config: ConfigView }
  /** A session's watch changed (null: cleared). `notify` is true once, when a check ended the watch. */
  | { type: 'watch_status'; session_id: SessionId; watch: WatchStatus | null; notify: boolean }
  /**
   * A picture of the viewed tab, to the connection that asked for it (`browser_view`) only: `data`
   * is a base64 JPEG; `width` × `height` the page's viewport in CSS pixels, which `browser_input`
   * coordinates use. Acknowledge it with `browser_view_ack` (also when dropped).
   */
  | { type: 'browser_frame'; session_id: SessionId; tab: string; frame: number; data: string; width: number; height: number }
  /** The viewed session's browser changed (tabs, addresses, docking, a hand-off, a dialog), to the viewing connection only. */
  | { type: 'browser_view_state'; state: BrowserViewState }
  /**
   * What a terminal printed (base64 bytes), to the connections that attached it only. `offset`: where
   * it ends (`terminal_ack`). `reset`: clear first. `replay`: printed before the client attached, so
   * what the emulator answers to it is not sent.
   */
  | { type: 'terminal_output'; terminal_id: string; data: string; offset: number; reset: boolean; replay: boolean }
  /** A terminal opened, changed or ended (`closed`: it is gone). Sent to every client. */
  | { type: 'terminal_state'; terminal: TerminalInfo; closed: boolean }
  /** A call met the safety limits: refused, asked about (in any mode) or noted. Sent to every client. */
  | { type: 'safety_hit'; session_id: SessionId; call_id: string; tool: string; report: SafetyReport }
  /** An MCP server's state or tools changed (every client; not part of a snapshot). */
  | { type: 'mcp_status'; server: McpServerStatus }
  /** Something passed between two members of the agent group whose root is `session_id`. */
  | { type: 'agent_link'; session_id: SessionId; link: AgentLink }
  /** Any event this client does not know (or failed to validate). Ignore it. */
  | { type: 'unknown'; raw_type: string | null };

export type EventType = Event['type'];
export type EventOf<T extends EventType> = Extract<Event, { type: T }>;

export type ServerFrame =
  | { type: 'response'; id: number; ok: boolean; result: unknown; error: ErrorInfo | null }
  | { type: 'event'; event: Event };

/** The session an event belongs to, if any (mirrors `Event::session_id`). */
export function eventSessionId(ev: Event): SessionId | null {
  switch (ev.type) {
    case 'session_upserted':
      return ev.session.id;
    case 'session_deleted':
    case 'session_status':
    case 'message_started':
    case 'part_started':
    case 'part_delta':
    case 'part_updated':
    case 'message_finished':
    case 'messages_discarded':
    case 'messages_restored':
    case 'messages_erased':
    case 'permission_requested':
    case 'permission_resolved':
    case 'usage_updated':
    case 'session_activity':
    case 'watch_status':
    case 'browser_frame':
    case 'safety_hit':
    case 'agent_link':
      return ev.session_id;
    case 'browser_view_state':
      return ev.state.session_id;
    case 'terminal_state':
      return ev.terminal.session_id;
    case 'notice':
      return ev.session_id;
    case 'job_started':
    case 'job_exited':
      return ev.job.session_id;
    default:
      return null;
  }
}

/** Mirrors `Event::is_session_level` (+ additions). */
export function isSessionLevelEvent(ev: Event): boolean {
  switch (ev.type) {
    case 'session_upserted':
    case 'session_deleted':
    case 'session_status':
    case 'usage_updated':
    case 'permission_requested':
    case 'permission_resolved':
    case 'models_updated':
    case 'session_activity':
    case 'provider_status':
    case 'job_started':
    case 'job_exited':
    case 'config_updated':
    case 'watch_status':
    case 'safety_hit':
    case 'mcp_status':
    case 'agent_link':
    case 'terminal_state':
      return true;
    case 'notice':
      return ev.session_id === null;
    default:
      return false;
  }
}

/**
 * Mirrors `Event::in_snapshot`: whether a `get_session` snapshot taken after this event reflects
 * it. Activity, provider health, jobs, config and catalog events are never part of a snapshot, so
 * a client must never drop one of them as "already in the snapshot".
 */
export function isSnapshotEvent(ev: Event): boolean {
  switch (ev.type) {
    case 'session_activity':
    case 'provider_status':
    case 'job_started':
    case 'job_exited':
    case 'config_updated':
    case 'models_updated':
    case 'watch_status':
    case 'browser_frame':
    case 'browser_view_state':
    case 'terminal_output':
    case 'terminal_state':
    case 'safety_hit':
    case 'mcp_status':
    case 'agent_link':
    case 'unknown':
      return false;
    default:
      return true;
  }
}

/** Errors the daemon uses (non-exhaustive; PROTOCOL_ADDITIONS "Implementation notes"). */
export const ERROR_CODES = {
  unknownCommand: 'unknown_command',
  badRequest: 'bad_request',
  sessionNotFound: 'session_not_found',
  forbiddenField: 'forbidden_field',
  /** set_api_key / test_provider: no such provider. */
  providerNotFound: 'provider_not_found',
  /** A queued message already delivered or removed, an unknown allow rule or job. */
  notFound: 'not_found',
  /** Bad values: a key that fails validation, an empty queued text, retry_turn with nothing to retry… */
  invalid: 'invalid',
  shuttingDown: 'shutting_down',
  internal: 'internal',
  /** Client-side: the request was never written (no connection). */
  disconnected: 'disconnected',
  /** Client-side: written, then the connection dropped before the response (the daemon may have run it). */
  connectionLost: 'connection_lost',
  /** Client-side: no response within the timeout (the daemon may still run it). */
  timeout: 'timeout',
} as const;

/**
 * True when the daemon does not know the command (older daemon): code `unknown_command`, or a
 * `bad_request` whose message says serde saw an unknown variant. The UI that depends on the
 * command must hide itself instead of showing an error.
 */
export function isUnsupportedCommandError(err: ErrorInfo | null | undefined): boolean {
  if (!err) return false;
  if (err.code === ERROR_CODES.unknownCommand) return true;
  return err.code === ERROR_CODES.badRequest && /unknown variant/i.test(err.message);
}
