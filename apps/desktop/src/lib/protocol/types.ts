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

/** Any part type this client does not know (serde `#[serde(other)]`). */
export interface UnknownPart {
  type: 'unknown';
}

export type Part = TextPart | ReasoningPart | ToolCallPart | AttachmentPart | UnknownPart;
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
  /** Off by default; the only field clients may change. */
  enabled: boolean;
  /** Apps (executable names) never controlled, besides the built-in ones. */
  deny_apps: string[];
  /** Apps lifted from the default blocks (terminals); codado itself and credential prompts stay blocked. */
  allow_apps: string[];
}

export interface GitConfig {
  /** Folders whose repositories the daemon may run `git status` in (`WorkspaceInfo.dirty_known`). */
  trusted_dirs: string[];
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
  /** Turns an agent report may start in its parent per user message (default 6). */
  agent_wakes: number;
}

/** `Config` serialized with redactions (no api keys; headers redacted). */
export interface ConfigView {
  default_model: ModelRef;
  default_effort: Effort;
  permission_mode: PermissionMode;
  resume_on_start: boolean;
  providers: Record<string, ProviderConfigView>;
  shell: ShellConfig;
  limits: Limits;
  ui: UiConfig;
  /** The tables below are always present after validation (optional for hand-built fixtures). */
  permissions?: PermissionsConfig;
  webfetch?: WebfetchConfig;
  search?: SearchConfig;
  git?: GitConfig;
  desktop?: DesktopConfig;
}

/**
 * JSON merge-patch accepted by `update_config`. Field allowlist (anything else → `forbidden_field`):
 * `ui.*`, `default_model`, `default_effort`, `permission_mode`, `resume_on_start`,
 * `providers.<id>.{model_filter, curate_models, discover_models}`, `search.*`, `desktop.enabled`.
 */
export interface ConfigPatch {
  /** `null` (on any field) resets it to its default (merge-patch). Must name a configured provider. */
  default_model?: ModelRef | null;
  default_effort?: Effort | null;
  permission_mode?: PermissionMode | null;
  resume_on_start?: boolean | null;
  ui?: { [K in keyof UiConfig]?: UiConfig[K] | null } | null;
  providers?: Record<string, { model_filter?: string[] | null; curate_models?: boolean | null; discover_models?: boolean | null }>;
  search?: { [K in keyof SearchConfig]?: SearchConfig[K] | null };
  desktop?: { enabled?: boolean | null };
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
  /** `serper`, `deepseek`, `brave`, `tavily`, `exa`, `searxng`, `github`, `bing`, `duckduckgo`. */
  id: string;
  label: string;
  /** Where queries go ('' for a SearXNG server not set yet). */
  host: string;
  /** `api`: searched whenever ready. `named_only`: only when the agent names it. `last_resort`: only when no API could answer. */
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
  /** It can use a key (GitHub's is optional; SearXNG, Bing and DuckDuckGo have none). */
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
export type DaemonPublicInfo = Omit<DaemonInfo, 'token'> & { features?: string[]; build?: BuildInfo | null; exe?: string | null };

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
    }
  | { type: 'abort'; session_id: SessionId; keep_agents?: boolean }
  | { type: 'respond_permission'; request_id: RequestId; decision: PermissionDecision; note?: string | null }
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
  | { type: 'update_config'; patch: ConfigPatch }
  | { type: 'set_api_key'; provider: string; /** null = remove */ key: string | null }
  | { type: 'test_provider'; provider: string }
  | { type: 'list_search_engines' }
  | { type: 'set_search_key'; engine: string; /** null = remove */ key: string | null }
  | { type: 'test_search_engine'; engine: string }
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
  /** A hidden, short-lived session of a quick model that improves `draft`. */
  | { type: 'start_prompt_helper'; session_id?: SessionId | null; cwd?: string | null; draft: string; attachments?: string[]; model?: ModelRef | null }
  /** Ends a prompt helper: its spend moves to its parent and it is deleted. */
  | { type: 'close_prompt_helper'; helper_id: SessionId }
  | { type: 'archive_session'; session_id: SessionId; archived: boolean };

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
  set_api_key: SetApiKeyResult;
  test_provider: TestProviderResult;
  list_search_engines: { engines: SearchEngineStatus[] };
  set_search_key: SetSearchKeyResult;
  test_search_engine: TestSearchEngineResult;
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
  start_prompt_helper: PromptHelperResult;
  close_prompt_helper: EmptyResult;
  archive_session: EmptyResult;
}

export type ResultOf<T extends CommandType> = CommandResults[T];

/** Commands added by PROTOCOL_ADDITIONS.md: an older daemon rejects them; hide dependent UI. */
export const OPTIONAL_COMMANDS = [
  'list_files',
  'get_config',
  'update_config',
  'set_api_key',
  'test_provider',
  'list_search_engines',
  'set_search_key',
  'test_search_engine',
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
  'start_prompt_helper',
  'close_prompt_helper',
  'archive_session',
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
// config_updated, watch_status. Message/part events (message_started, part_*, message_finished,
// messages_discarded, notice with session_id) go only to subscribers of that session.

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
      return ev.session_id;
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
