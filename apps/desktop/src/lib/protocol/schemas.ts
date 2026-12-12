/**
 * Runtime validation of daemon frames (zod 4). LENIENT by design:
 * - serde defaults are filled in (missing `#[serde(default)]` fields get their default),
 * - unknown enum values collapse to `'unknown'` (or the serde default where Rust has no Unknown),
 * - unknown or malformed Part variants become `{ type: 'unknown' }`,
 * - unknown or malformed Events become `{ type: 'unknown', raw_type }` — never a throw.
 *
 * Every schema is annotated with its hand-written type from ./types.ts, so `tsc` proves the two agree.
 * SHARED CONTRACT (foundation); the data lane may optimize (e.g. skip validation on hot paths).
 */
import { z } from 'zod';
import type * as T from './types';
import { AGENT_META_KEY, FORK_META_KEY } from './types';

// ---------------------------------------------------------------------------------------------
// helpers

const num = () => z.number().default(0);
const str = () => z.string().default('');
const bool = (d = false) => z.boolean().default(d);
const nullableNum = () => z.number().nullable().default(null);
const nullableStr = () => z.string().nullable().default(null);
const json = () => z.json().default(null).catch(null);
const arr = <S extends z.ZodType>(s: S) => z.array(s).default(() => []);

const effort = z.enum(['off', 'low', 'high', 'max']).default('high').catch('high');
const permissionMode = z
  .enum(['auto', 'accept_edits', 'ask_writes', 'read_only'])
  .default('ask_writes')
  .catch('ask_writes');
const sessionStatus = z
  .enum(['idle', 'running', 'awaiting_permission', 'error', 'interrupted', 'unknown'])
  .default('idle')
  .catch('unknown');
const delivery = z.enum(['queue', 'steer', 'interrupt']).default('queue').catch('queue');
const todoStatus = z.enum(['pending', 'in_progress', 'completed', 'unknown']).default('pending').catch('unknown');
const role = z.enum(['user', 'assistant']).catch('assistant');
const finishReason = z.enum(['stop', 'tool_calls', 'length', 'content_filter', 'aborted', 'error', 'unknown']).catch('unknown');
const toolState = z
  .enum(['streaming', 'pending', 'awaiting_permission', 'running', 'completed', 'error', 'denied', 'aborted', 'unknown'])
  .catch('unknown');
const permissionDecision = z.enum(['allow_once', 'allow_always', 'deny']).catch('deny');
const noticeLevel = z.enum(['info', 'warn', 'error']).catch('info');
const profileKind = z.enum(['deepseek', 'glm', 'openrouter', 'openai_compat', 'unknown']).default('openai_compat').catch('unknown');
const themePref = z.enum(['dark', 'light', 'system']).default('dark').catch('dark');
const activityKind = z.enum(['thinking', 'text', 'tool', 'waiting', 'idle', 'unknown']).catch('unknown');
const jobStatus = z.enum(['running', 'exited', 'unknown']).default('running').catch('unknown');
const networkPolicy = z.enum(['ask', 'deny', 'allow', 'unknown']).default('ask').catch('unknown');
const watchTrigger = z.enum(['turn_end', 'interval', 'unknown']).default('turn_end').catch('unknown');
const watchState = z.enum(['watching', 'nudged', 'done', 'needs_user', 'stopped', 'off', 'unknown']).default('watching').catch('unknown');
const watchVerdict = z.enum(['on_track', 'stuck', 'drifting', 'done', 'needs_user', 'unknown']).catch('unknown');
const origin = z.string().default('user');

// ---------------------------------------------------------------------------------------------
// model.rs

export const UsageSchema: z.ZodType<T.Usage> = z.object({
  input_tokens: num(),
  output_tokens: num(),
  reasoning_tokens: num(),
  cache_read_tokens: num(),
  cache_miss_tokens: num(),
  cost_usd: nullableNum(),
  estimated: bool(),
});

export const emptyUsageTotals = (): T.UsageTotals => ({
  input_tokens: 0,
  output_tokens: 0,
  reasoning_tokens: 0,
  cache_read_tokens: 0,
  cache_miss_tokens: 0,
  cost_usd: 0,
  last_context_tokens: 0,
  requests: 0,
  estimated_cost_usd: 0,
});

export const UsageTotalsSchema: z.ZodType<T.UsageTotals> = z.object({
  input_tokens: num(),
  output_tokens: num(),
  reasoning_tokens: num(),
  cache_read_tokens: num(),
  cache_miss_tokens: num(),
  cost_usd: num(),
  last_context_tokens: num(),
  requests: num(),
  estimated_cost_usd: num(),
});

export const ContextBreakdownSchema: z.ZodType<T.ContextBreakdown> = z.object({
  system: num(),
  tools: num(),
  conversation: num(),
  reasoning: num(),
});

export const QueuedMessageSchema: z.ZodType<T.QueuedMessage> = z.object({
  id: z.string(),
  text: str(),
  attachments: arr(z.string()),
  delivery,
  origin,
  created_at: num(),
  client_msg_id: nullableStr(),
});

export const TodoItemSchema: z.ZodType<T.TodoItem> = z.object({
  content: str(),
  status: todoStatus,
});

export const SessionSchema: z.ZodType<T.Session> = z.object({
  id: z.string(),
  title: str(),
  cwd: str(),
  model: str(),
  effort,
  permission_mode: permissionMode,
  status: sessionStatus,
  created_at: num(),
  updated_at: num(),
  last_user_at: nullableNum(),
  archived_at: nullableNum(),
  parent_id: nullableStr(),
  group_id: nullableStr(),
  tags: arr(z.string()),
  meta: json(),
  usage: UsageTotalsSchema.default(emptyUsageTotals),
  message_count: num(),
  queued: arr(QueuedMessageSchema),
  todos: arr(TodoItemSchema),
});

export const AttachmentKindSchema: z.ZodType<T.AttachmentKind> = z
  .discriminatedUnion('type', [
    z.object({ type: z.literal('image'), width: num(), height: num() }),
    z.object({ type: z.literal('text') }),
    z.object({ type: z.literal('binary') }),
    z.object({ type: z.literal('unknown') }),
  ])
  .catch({ type: 'unknown' });

export const AttachmentMetaSchema: z.ZodType<T.AttachmentMeta> = z.object({
  id: z.string(),
  name: str(),
  mime: z.string().default('application/octet-stream'),
  size: num(),
  sha256: str(),
  kind: AttachmentKindSchema,
  source_path: nullableStr(),
});

export const ToolOutputSchema: z.ZodType<T.ToolOutput> = z.object({
  content: str(),
  is_error: bool(),
  truncated: bool(),
  metadata: json(),
  attachments: arr(AttachmentMetaSchema),
  full_output_blob: nullableStr(),
});

const TextPartSchema = z.object({ type: z.literal('text'), text: str() });
const ReasoningPartSchema = z.object({ type: z.literal('reasoning'), text: str(), duration_ms: nullableNum() });
const ToolCallPartSchema = z.object({
  type: z.literal('tool_call'),
  call_id: z.string(),
  name: str(),
  input: str(),
  state: toolState,
  title: nullableStr(),
  output: ToolOutputSchema.nullable().default(null),
  started_at: nullableNum(),
  ended_at: nullableNum(),
});
const AttachmentPartSchema = z.object({ type: z.literal('attachment'), attachment: AttachmentMetaSchema });
const UnknownPartSchema = z.object({ type: z.literal('unknown') });

const KNOWN_PART_TYPES = new Set(['text', 'reasoning', 'tool_call', 'attachment', 'unknown']);
const UNKNOWN_PART: T.UnknownPart = { type: 'unknown' };

export const PartSchema: z.ZodType<T.Part> = z
  .preprocess(
    (v) => (v && typeof v === 'object' && KNOWN_PART_TYPES.has((v as { type?: unknown }).type as string) ? v : UNKNOWN_PART),
    z.discriminatedUnion('type', [TextPartSchema, ReasoningPartSchema, ToolCallPartSchema, AttachmentPartSchema, UnknownPartSchema]),
  )
  .catch(() => ({ type: 'unknown' as const }));

export const MessageSchema: z.ZodType<T.Message> = z.object({
  id: z.string(),
  session_id: z.string(),
  seq: num(),
  role,
  origin,
  created_at: num(),
  model: nullableStr(),
  parts: arr(PartSchema),
  usage: UsageSchema.nullable().default(null),
  finish: finishReason.nullable().default(null),
  error: nullableStr(),
  finished_at: nullableNum(),
  discarded: bool(),
  removed_at: nullableNum(),
  client_msg_id: nullableStr(),
});

export const PermissionRequestSchema: z.ZodType<T.PermissionRequest> = z.object({
  id: z.string(),
  session_id: z.string(),
  message_id: str(),
  call_id: str(),
  tool: str(),
  title: str(),
  detail: str(),
  pattern: nullableStr(),
  created_at: num(),
});

export const PricingSchema: z.ZodType<T.Pricing> = z.object({
  input_per_mtok: num(),
  cache_hit_per_mtok: num(),
  output_per_mtok: num(),
});

export const ModelInfoSchema: z.ZodType<T.ModelInfo> = z.object({
  provider: str(),
  id: str(),
  display_name: str(),
  context_window: num(),
  max_output_tokens: num(),
  supports_images: bool(),
  supports_reasoning: bool(),
  supports_tools: bool(true),
  effort_levels: z.array(z.enum(['off', 'low', 'high', 'max'])).default(() => []).catch(() => []),
  pricing: PricingSchema.nullable().default(null),
  source: str(),
});

// ---------------------------------------------------------------------------------------------
// config

export const UiConfigSchema: z.ZodType<T.UiConfig> = z.looseObject({
  collapse_reasoning: bool(true),
  fps: z.number().default(60),
  mouse: bool(true),
  inline_images: bool(true),
  theme: themePref,
  font_size: z.number().default(14),
  notifications: bool(true),
});

export const ProviderConfigViewSchema: z.ZodType<T.ProviderConfigView> = z.object({
  profile: profileKind,
  preset: nullableStr(),
  base_url: str(),
  api_key_env: nullableStr(),
  headers: z.record(z.string(), z.string()).default(() => ({})).catch(() => ({})),
  max_retries: z.number().default(5),
  connect_timeout_secs: z.number().default(15),
  idle_timeout_secs: z.number().default(300),
  models: arr(ModelInfoSchema),
  discover_models: bool(true),
  model_filter: arr(z.string()),
  curate_models: bool(true),
  has_api_key: bool(),
  api_key_hint: nullableStr(),
});

export const LimitsSchema: z.ZodType<T.Limits> = z.object({
  tool_output_chars: z.number().default(30_000),
  read_default_lines: z.number().default(2_000),
  read_max_line_chars: z.number().default(2_000),
  shell_timeout_ms: z.number().default(120_000),
  shell_max_timeout_ms: z.number().default(600_000),
  max_steps: z.number().default(500),
  glob_max_results: z.number().default(1_000),
  grep_max_results: z.number().default(500),
  max_attachment_bytes: z.number().default(20 * 1024 * 1024),
  delta_flush_ms: z.number().default(8),
  checkpoint_ms: z.number().default(500),
  max_output_tokens: nullableNum(),
  max_subagents: z.number().default(4),
  max_agent_depth: z.number().default(3),
  agent_wakes: z.number().default(6),
});

export const ShellConfigSchema: z.ZodType<T.ShellConfig> = z.object({
  program: z.string().default('auto'),
  extra_args: arr(z.string()),
  env_deny: arr(z.string()),
  env_passthrough: arr(z.string()),
});

export const PermissionsConfigSchema: z.ZodType<T.PermissionsConfig> = z.object({ network: networkPolicy, ask_outside_reads: bool() });
export const WebfetchConfigSchema: z.ZodType<T.WebfetchConfig> = z.object({
  enabled: bool(true),
  allow_private_hosts: arr(z.string()),
  use_system_proxy: bool(),
});
export const SearchConfigSchema: z.ZodType<T.SearchConfig> = z.object({
  mode: z.enum(['all', 'first']).default('all').catch('all'),
  order: arr(z.string()),
  disabled: arr(z.string()),
  max_results: z.number().default(8),
  cache_minutes: z.number().default(15),
  searxng_url: str(),
});
export const GitConfigSchema: z.ZodType<T.GitConfig> = z.object({ trusted_dirs: arr(z.string()) });
export const DesktopConfigSchema: z.ZodType<T.DesktopConfig> = z.object({ enabled: bool(false), deny_apps: arr(z.string()), allow_apps: arr(z.string()) });

export const ConfigViewSchema: z.ZodType<T.ConfigView> = z.object({
  default_model: z.string().default('deepseek/deepseek-flash'),
  default_effort: effort,
  permission_mode: permissionMode,
  resume_on_start: bool(true),
  providers: z.record(z.string(), ProviderConfigViewSchema).default(() => ({})),
  shell: ShellConfigSchema.default(() => ShellConfigSchema.parse({})),
  limits: LimitsSchema.default(() => LimitsSchema.parse({})),
  ui: UiConfigSchema.default(() => UiConfigSchema.parse({})),
  permissions: PermissionsConfigSchema.default(() => PermissionsConfigSchema.parse({})),
  webfetch: WebfetchConfigSchema.default(() => WebfetchConfigSchema.parse({})),
  search: SearchConfigSchema.default(() => SearchConfigSchema.parse({})),
  git: GitConfigSchema.default(() => GitConfigSchema.parse({})),
  desktop: DesktopConfigSchema.default(() => DesktopConfigSchema.parse({})),
});

// ---------------------------------------------------------------------------------------------
// PROTOCOL_ADDITIONS payloads

export const FileEntrySchema: z.ZodType<T.FileEntry> = z.object({ path: z.string(), is_dir: bool(), size: num() });
export const ListFilesResultSchema: z.ZodType<T.ListFilesResult> = z.object({ files: arr(FileEntrySchema), truncated: bool() });
export const SetApiKeyResultSchema: z.ZodType<T.SetApiKeyResult> = z.object({
  provider: str(),
  has_api_key: bool(),
  api_key_hint: nullableStr(),
});
export const TestProviderResultSchema: z.ZodType<T.TestProviderResult> = z.object({
  ok: bool(),
  latency_ms: nullableNum(),
  models: nullableNum(),
  error: nullableStr(),
});

export const SearchEngineStatusSchema: z.ZodType<T.SearchEngineStatus> = z.object({
  id: str(),
  label: str(),
  host: str(),
  role: str(),
  enabled: bool(),
  state: str(),
  detail: nullableStr(),
  resting_until: nullableNum(),
  needs_key: bool(),
  takes_key: bool(),
  has_api_key: bool(),
  api_key_hint: nullableStr(),
  key_var: nullableStr(),
  key_url: nullableStr(),
  price_per_1000: num(),
  note: str(),
});
export const SetSearchKeyResultSchema: z.ZodType<T.SetSearchKeyResult> = z.object({
  engine: str(),
  has_api_key: bool(),
  api_key_hint: nullableStr(),
});
export const TestSearchEngineResultSchema: z.ZodType<T.TestSearchEngineResult> = z.object({
  ok: bool(),
  latency_ms: nullableNum(),
  results: nullableNum(),
  error: nullableStr(),
});

export const ProviderPresetSchema: z.ZodType<T.ProviderPreset> = z.object({
  id: str(),
  name: str(),
  base_url: str(),
  api_key_env: nullableStr(),
  key_url: nullableStr(),
  requires_key: bool(),
  local: bool(),
  note: str(),
});

export const AddProviderResultSchema: z.ZodType<T.AddProviderResult> = z.object({
  provider: str(),
  added: bool(),
  test: TestProviderResultSchema,
});

export const UpdateProviderResultSchema: z.ZodType<T.UpdateProviderResult> = z.object({
  provider: str(),
  updated: bool(),
  test: TestProviderResultSchema.nullable().default(null),
  key_cleared: bool(),
});
export const SearchHitSchema: z.ZodType<T.SearchHit> = z.object({
  session_id: z.string(),
  title: str(),
  snippet: str(),
  highlights: z.array(z.tuple([z.number(), z.number()])).default(() => []).catch(() => []),
  message_id: nullableStr(),
  updated_at: num(),
});
export const SearchSessionsResultSchema: z.ZodType<T.SearchSessionsResult> = z.object({ results: arr(SearchHitSchema) });
export const AbortResultSchema: z.ZodType<T.AbortResult> = z
  .object({ returned_queue: arr(QueuedMessageSchema) })
  .catch(() => ({ returned_queue: [] }));

const sessionActivityFields = {
  session_id: z.string(),
  kind: activityKind,
  tool: nullableStr(),
  title: nullableStr(),
  tokens_per_sec: nullableNum(),
  step: num(),
  turn_started_at: nullableNum(),
  last_token_at: nullableNum(),
};
export const SessionActivitySchema: z.ZodType<T.SessionActivity> = z.object(sessionActivityFields);

export const UsageSummarySchema: z.ZodType<T.UsageSummary> = z.object({
  total_usd: num(),
  by_provider: arr(
    z.object({ provider: str(), usd: num(), input_tokens: num(), output_tokens: num(), cache_read_tokens: num() }),
  ),
  by_day: arr(z.object({ day: str(), usd: num() })),
  sessions_finished: num(),
  sessions_failed: num(),
  estimated_usd: num(),
});

export const ProviderStatusSchema: z.ZodType<T.ProviderStatus> = z.object({
  id: z.string(),
  profile: str(),
  has_api_key: bool(),
  connected: z.boolean().nullable().default(null),
  latency_ms: nullableNum(),
  rate_limited_until: nullableNum(),
  last_error: z.object({ code: str(), message: str(), at: num() }).nullable().default(null),
  models: num(),
});

export const WorkspaceInfoSchema: z.ZodType<T.WorkspaceInfo> = z.object({
  cwd: str(),
  is_git: bool(),
  branch: nullableStr(),
  dirty_count: num(),
  ahead: num(),
  behind: num(),
  remote_host: nullableStr(),
  dirty_known: bool(),
  upstream: nullableStr(),
});

export const AllowRuleSchema: z.ZodType<T.AllowRule> = z.object({ id: z.string(), tool: str(), pattern: str(), created_at: num() });

export const JobSchema: z.ZodType<T.Job> = z.object({
  job_id: z.string(),
  session_id: str(),
  command: str(),
  pid: nullableNum(),
  started_at: num(),
  status: jobStatus,
  exit_code: nullableNum(),
  ended_at: nullableNum(),
});

/** Defaults mirror `WatchSettings::default()` in codado-core. */
export const WatchSettingsSchema: z.ZodType<T.WatchSettings> = z.object({
  enabled: bool(true),
  trigger: watchTrigger,
  interval_minutes: z.number().default(10),
  max_nudges: z.number().default(5),
  model: nullableStr(),
  budget_usd: z.number().default(0.25),
});

export const defaultWatchSettings = (): T.WatchSettings => WatchSettingsSchema.parse({});

export const WatchCheckSchema: z.ZodType<T.WatchCheck> = z.object({ verdict: watchVerdict, reason: str(), at: num(), nudged: bool() });

export const WatchStatusSchema: z.ZodType<T.WatchStatus> = z.object({
  id: str(),
  objective: str(),
  settings: WatchSettingsSchema.default(defaultWatchSettings),
  state: watchState,
  stop_reason: nullableStr(),
  last_verdict: WatchCheckSchema.nullable().default(null).catch(null),
  nudges_used: num(),
  cost_usd: num(),
  checks: num(),
  last_error: nullableStr(),
  started_at: num(),
  updated_at: num(),
});

/** `meta` with its `watchguard` key set to `watch` (removed for null), other keys kept. */
export function withWatch(meta: T.JsonValue, watch: T.WatchStatus | null): T.JsonValue {
  const base: Record<string, T.JsonValue> = meta && typeof meta === 'object' && !Array.isArray(meta) ? { ...meta } : {};
  if (watch) base.watchguard = watch as unknown as T.JsonValue;
  else delete base.watchguard;
  return base;
}

/** The watch stored in a session's meta (`meta.watchguard`), or null. */
export function watchFromMeta(meta: unknown): T.WatchStatus | null {
  const raw = meta && typeof meta === 'object' ? (meta as Record<string, unknown>).watchguard : undefined;
  if (!raw) return null;
  const r = WatchStatusSchema.safeParse(raw);
  return r.success ? r.data : null;
}

export const CompactionStateSchema: z.ZodType<T.CompactionState> = z.object({
  first_kept_seq: num(),
  checkpoint: str(),
  count: num(),
  compacted_at: num(),
  tokens_before: num(),
  tokens_after: num(),
  focus: nullableStr(),
});

/** The compaction state stored in a session's meta (`meta.compaction`), or null. */
export function compactionFromMeta(meta: unknown): T.CompactionState | null {
  const raw = meta && typeof meta === 'object' ? (meta as Record<string, unknown>).compaction : undefined;
  if (!raw) return null;
  const r = CompactionStateSchema.safeParse(raw);
  return r.success ? r.data : null;
}

export const AgentMetaSchema: z.ZodType<T.AgentMeta> = z.object({
  // `task` starts a `general` agent unless told otherwise.
  kind: z.enum(['explore', 'general', 'unknown']).default('general').catch('unknown'),
  description: str(),
  spawned_by: z.enum(['model', 'user', 'unknown']).default('model').catch('unknown'),
  parent_call_id: nullableStr().catch(null),
  depth: z.number().default(1).catch(1),
  reported_seq: nullableNum().catch(null),
});

/**
 * The agent state stored in a session's meta (`meta.agent`), or null: not an agent (a top-level
 * session, or a fork a client created with `parent_id`, which the daemon gives no `meta.agent`).
 */
export function agentFromMeta(meta: unknown): T.AgentMeta | null {
  const raw = meta && typeof meta === 'object' && !Array.isArray(meta) ? (meta as Record<string, unknown>)[AGENT_META_KEY] : undefined;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = AgentMetaSchema.safeParse(raw);
  return r.success ? r.data : null;
}

const ForkMetaSchema: z.ZodType<T.ForkMeta> = z.object({
  from_session: z.string(),
  from_message: z.string(),
  from_seq: num(),
  position: z.enum(['before', 'after']).catch('before'),
  forked_at: num(),
  changed_files: arr(z.string()),
});

/** The fork state stored in a session's meta (`meta.fork`), or null: not a fork. */
export function forkFromMeta(meta: unknown): T.ForkMeta | null {
  const raw = meta && typeof meta === 'object' && !Array.isArray(meta) ? (meta as Record<string, unknown>)[FORK_META_KEY] : null;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = ForkMetaSchema.safeParse(raw);
  return r.success ? r.data : null;
}

const MessageDraftSchema: z.ZodType<T.MessageDraft> = z.object({
  text: str(),
  attachments: arr(AttachmentMetaSchema),
});

export const ForkSessionResultSchema: z.ZodType<T.ForkSessionResult> = z.object({
  session: SessionSchema,
  draft: MessageDraftSchema.nullable().default(null).catch(null),
  changed_files: arr(z.string()),
  copied_messages: num(),
});

export const DiscardMessagesResultSchema: z.ZodType<T.DiscardMessagesResult> = z.object({
  message_ids: arr(z.string()),
  removed_at: num(),
  changed_files: arr(z.string()),
  summary_reset: bool(),
  draft: MessageDraftSchema.nullable().default(null).catch(null),
  context_tokens: num(),
});

export const RestoreMessagesResultSchema: z.ZodType<T.RestoreMessagesResult> = z.object({
  message_ids: arr(z.string()),
  summary_reset: bool(),
  context_tokens: num(),
});

export const CompactSessionResultSchema: z.ZodType<T.CompactSessionResult> = z.object({
  session: SessionSchema,
  context: ContextBreakdownSchema.nullable().default(null).catch(null),
  tokens_before: num(),
  tokens_after: num(),
  messages_compacted: num(),
});

// ---------------------------------------------------------------------------------------------
// protocol.rs

export const BuildInfoSchema: z.ZodType<T.BuildInfo> = z.object({
  commit: str(),
  commit_time: num(),
  dirty: bool(),
});

export const HelloResultSchema: z.ZodType<T.HelloResult> = z.object({
  protocol_version: num(),
  daemon_version: str(),
  pid: num(),
  features: arr(z.string()).catch(() => []),
  // Absent from daemons older than build stamps; a malformed one counts as absent.
  build: BuildInfoSchema.nullable().optional().catch(() => null),
  exe: z.string().nullable().optional().catch(() => null),
});

export const SessionSnapshotSchema: z.ZodType<T.SessionSnapshot> = z.object({
  session: SessionSchema,
  messages: arr(MessageSchema),
  pending_permissions: arr(PermissionRequestSchema),
  context: ContextBreakdownSchema.nullable().default(null),
});

export const SendResultSchema: z.ZodType<T.SendResult> = z.object({ message_id: z.string(), queued: bool(), duplicate: bool() });

export const ErrorInfoSchema: z.ZodType<T.ErrorInfo> = z.object({ code: str(), message: str() });

export const DeltaSchema: z.ZodType<T.Delta> = z
  .discriminatedUnion('kind', [
    z.object({ kind: z.literal('text'), text: str() }),
    z.object({ kind: z.literal('reasoning'), text: str() }),
    z.object({ kind: z.literal('tool_input'), text: str() }),
    z.object({ kind: z.literal('tool_output'), text: str() }),
    z.object({ kind: z.literal('unknown') }),
  ])
  .catch({ kind: 'unknown' });

const empty = z.object({}).catch(() => ({})) as unknown as z.ZodType<T.EmptyResult>;

const EVENT_SCHEMAS = {
  session_upserted: z.object({ type: z.literal('session_upserted'), session: SessionSchema }),
  session_deleted: z.object({ type: z.literal('session_deleted'), session_id: z.string() }),
  session_status: z.object({ type: z.literal('session_status'), session_id: z.string(), status: sessionStatus }),
  message_started: z.object({ type: z.literal('message_started'), session_id: z.string(), message: MessageSchema }),
  part_started: z.object({
    type: z.literal('part_started'),
    session_id: z.string(),
    message_id: z.string(),
    index: z.number(),
    part: PartSchema,
  }),
  part_delta: z.object({
    type: z.literal('part_delta'),
    session_id: z.string(),
    message_id: z.string(),
    index: z.number(),
    delta: DeltaSchema,
  }),
  part_updated: z.object({
    type: z.literal('part_updated'),
    session_id: z.string(),
    message_id: z.string(),
    index: z.number(),
    part: PartSchema,
  }),
  message_finished: z.object({
    type: z.literal('message_finished'),
    session_id: z.string(),
    message_id: z.string(),
    usage: UsageSchema.nullable().default(null),
    finish: finishReason.nullable().default(null),
    error: nullableStr(),
    finished_at: nullableNum(),
  }),
  messages_discarded: z.object({ type: z.literal('messages_discarded'), session_id: z.string(), message_ids: arr(z.string()), removed_at: nullableNum() }),
  messages_restored: z.object({ type: z.literal('messages_restored'), session_id: z.string(), message_ids: arr(z.string()) }),
  messages_erased: z.object({ type: z.literal('messages_erased'), session_id: z.string(), message_ids: arr(z.string()) }),
  permission_requested: z.object({
    type: z.literal('permission_requested'),
    session_id: z.string(),
    request: PermissionRequestSchema,
  }),
  permission_resolved: z.object({
    type: z.literal('permission_resolved'),
    session_id: z.string(),
    request_id: z.string(),
    decision: permissionDecision,
  }),
  usage_updated: z.object({
    type: z.literal('usage_updated'),
    session_id: z.string(),
    totals: UsageTotalsSchema,
    context: ContextBreakdownSchema.nullable().default(null).catch(null),
  }),
  notice: z.object({ type: z.literal('notice'), session_id: nullableStr(), level: noticeLevel, message: str() }),
  models_updated: z.object({ type: z.literal('models_updated'), count: num() }),
  session_activity: z.object({ type: z.literal('session_activity'), ...sessionActivityFields }),
  provider_status: z.object({ type: z.literal('provider_status'), status: ProviderStatusSchema }),
  job_started: z.object({ type: z.literal('job_started'), job: JobSchema }),
  job_exited: z.object({ type: z.literal('job_exited'), job: JobSchema }),
  config_updated: z.object({ type: z.literal('config_updated'), config: ConfigViewSchema }),
  watch_status: z.object({
    type: z.literal('watch_status'),
    session_id: z.string(),
    watch: WatchStatusSchema.nullable().default(null),
    notify: bool(),
  }),
} satisfies { [K in Exclude<T.EventType, 'unknown'>]: z.ZodType<T.EventOf<K>> };

/** Validate one event. Never throws: unknown/malformed events become `{ type: 'unknown', raw_type }`. */
export function parseEvent(raw: unknown): T.Event {
  const type = raw && typeof raw === 'object' ? (raw as { type?: unknown }).type : undefined;
  const rawType = typeof type === 'string' ? type : null;
  const schema = rawType && Object.hasOwn(EVENT_SCHEMAS, rawType) ? EVENT_SCHEMAS[rawType as keyof typeof EVENT_SCHEMAS] : null;
  if (!schema) return { type: 'unknown', raw_type: rawType };
  const r = schema.safeParse(raw);
  return r.success ? (r.data as T.Event) : { type: 'unknown', raw_type: rawType };
}

/**
 * Parse one daemon text frame. Returns null for frames that are not JSON or not a known envelope.
 * `response.result` stays `unknown`; validate it with `parseResult(type, result)`.
 */
export function parseServerFrame(text: string): T.ServerFrame | null {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  return parseServerFrameValue(raw);
}

export function parseServerFrameValue(raw: unknown): T.ServerFrame | null {
  if (!raw || typeof raw !== 'object') return null;
  const f = raw as Record<string, unknown>;
  if (f.type === 'event') return { type: 'event', event: parseEvent(f.event) };
  if (f.type === 'response' && typeof f.id === 'number') {
    const err = f.error ? ErrorInfoSchema.safeParse(f.error) : null;
    return {
      type: 'response',
      id: f.id,
      ok: f.ok === true,
      result: f.result ?? null,
      error: err && err.success ? err.data : f.ok === true ? null : { code: 'internal', message: 'response without error info' },
    };
  }
  return null;
}

const RESULT_SCHEMAS: { [K in T.CommandType]: z.ZodType<T.CommandResults[K]> } = {
  hello: HelloResultSchema,
  list_sessions: z.array(SessionSchema),
  create_session: SessionSchema,
  get_session: SessionSnapshotSchema,
  delete_session: empty,
  rename_session: empty,
  subscribe: empty,
  unsubscribe: empty,
  send_message: SendResultSchema,
  abort: AbortResultSchema,
  respond_permission: empty,
  set_model: empty,
  set_permission_mode: empty,
  list_models: z.array(ModelInfoSchema),
  refresh_models: z.array(ModelInfoSchema),
  scrub_store: empty,
  shutdown: empty,
  list_files: ListFilesResultSchema,
  get_config: z.object({ config: ConfigViewSchema }),
  update_config: z.object({ config: ConfigViewSchema }),
  set_api_key: SetApiKeyResultSchema,
  test_provider: TestProviderResultSchema,
  list_search_engines: z.object({ engines: arr(SearchEngineStatusSchema) }),
  set_search_key: SetSearchKeyResultSchema,
  test_search_engine: TestSearchEngineResultSchema,
  list_provider_presets: z.object({ presets: arr(ProviderPresetSchema) }),
  add_provider: AddProviderResultSchema,
  remove_provider: empty,
  update_provider: UpdateProviderResultSchema,
  search_sessions: SearchSessionsResultSchema,
  usage_summary: UsageSummarySchema,
  list_providers: z.object({ providers: arr(ProviderStatusSchema) }),
  get_workspace_info: WorkspaceInfoSchema,
  list_allow_rules: z.object({ rules: arr(AllowRuleSchema) }),
  remove_allow_rule: empty,
  list_jobs: z.object({ jobs: arr(JobSchema) }),
  update_queued: empty,
  remove_queued: empty,
  promote_queued: empty,
  retry_turn: empty,
  kill_job: z.object({ job: JobSchema }),
  set_watch: z.object({ watch: WatchStatusSchema }),
  clear_watch: empty,
  get_watch: z.object({ watch: WatchStatusSchema.nullable().default(null) }),
  compact_session: CompactSessionResultSchema,
  fork_session: ForkSessionResultSchema,
  discard_messages: DiscardMessagesResultSchema,
  restore_messages: RestoreMessagesResultSchema,
  erase_messages: z.object({ message_ids: arr(z.string()) }),
  start_prompt_helper: z.object({ helper_id: z.string(), model: z.string(), session: SessionSchema }),
  close_prompt_helper: empty,
  archive_session: empty,
};

// ---------------------------------------------------------------------------------------------
// client → daemon (commands). Strict where the daemon is strict (required fields, known enums):
// used by the contract tests to prove `T.Command` mirrors codado-core's `Command` (every
// `cmd-*.json` fixture parses without losing a field) and by the mock daemon in tests.

const sid = z.string();
const nullable = <S extends z.ZodType>(s: S) => s.nullable().optional();
const effortStrict = z.enum(['off', 'low', 'high', 'max']);
const modeStrict = z.enum(['auto', 'accept_edits', 'ask_writes', 'read_only']);

const COMMAND_SCHEMAS = {
  hello: z.object({ type: z.literal('hello'), protocol_version: z.number(), client: z.string(), token: z.string().optional() }),
  list_sessions: z.object({ type: z.literal('list_sessions') }),
  create_session: z.object({
    type: z.literal('create_session'),
    cwd: z.string(),
    model: nullable(z.string()),
    title: nullable(z.string()),
    effort: nullable(effortStrict),
    permission_mode: nullable(modeStrict),
    parent_id: nullable(z.string()),
    group_id: nullable(z.string()),
    tags: z.array(z.string()).optional(),
  }),
  get_session: z.object({ type: z.literal('get_session'), session_id: sid }),
  delete_session: z.object({ type: z.literal('delete_session'), session_id: sid }),
  rename_session: z.object({ type: z.literal('rename_session'), session_id: sid, title: z.string() }),
  subscribe: z.object({ type: z.literal('subscribe'), session_id: sid }),
  unsubscribe: z.object({ type: z.literal('unsubscribe'), session_id: sid }),
  send_message: z.object({
    type: z.literal('send_message'),
    session_id: sid,
    text: z.string(),
    attachments: z.array(z.string()).optional(),
    delivery: z.enum(['queue', 'steer', 'interrupt']).optional(),
    origin: nullable(z.string()),
    client_msg_id: z.string().min(1).max(128).optional(),
  }),
  abort: z.object({ type: z.literal('abort'), session_id: sid, keep_agents: z.boolean().optional() }),
  respond_permission: z.object({ type: z.literal('respond_permission'), request_id: z.string(), decision: z.enum(['allow_once', 'allow_always', 'deny']), note: nullable(z.string()) }),
  set_model: z.object({ type: z.literal('set_model'), session_id: sid, model: z.string(), effort: nullable(effortStrict) }),
  set_permission_mode: z.object({ type: z.literal('set_permission_mode'), session_id: sid, mode: modeStrict }),
  list_models: z.object({ type: z.literal('list_models') }),
  refresh_models: z.object({ type: z.literal('refresh_models') }),
  scrub_store: z.object({ type: z.literal('scrub_store') }),
  shutdown: z.object({ type: z.literal('shutdown'), mode: z.enum(['graceful', 'handoff', 'now']).optional() }),
  list_files: z.object({ type: z.literal('list_files'), session_id: nullable(z.string()), cwd: nullable(z.string()), query: z.string(), limit: nullable(z.number()) }),
  get_config: z.object({ type: z.literal('get_config') }),
  update_config: z.object({ type: z.literal('update_config'), patch: z.looseObject({}) as unknown as z.ZodType<T.ConfigPatch> }),
  set_api_key: z.object({ type: z.literal('set_api_key'), provider: z.string(), key: z.string().nullable() }),
  test_provider: z.object({ type: z.literal('test_provider'), provider: z.string() }),
  list_search_engines: z.object({ type: z.literal('list_search_engines') }),
  set_search_key: z.object({ type: z.literal('set_search_key'), engine: z.string(), key: z.string().nullable() }),
  test_search_engine: z.object({ type: z.literal('test_search_engine'), engine: z.string() }),
  list_provider_presets: z.object({ type: z.literal('list_provider_presets') }),
  add_provider: z.object({
    type: z.literal('add_provider'),
    id: z.string(),
    preset: z.string().nullable(),
    base_url: z.string().nullable(),
    api_key: z.string().nullable(),
    force: z.boolean(),
  }),
  remove_provider: z.object({ type: z.literal('remove_provider'), id: z.string() }),
  update_provider: z.object({
    type: z.literal('update_provider'),
    id: z.string(),
    base_url: nullable(z.string()),
    headers: nullable(z.record(z.string(), z.string().nullable())),
    model_filter: nullable(z.array(z.string())),
    curate_models: nullable(z.boolean()),
    discover_models: nullable(z.boolean()),
    api_key: nullable(z.string()),
    force: z.boolean().optional(),
  }),
  search_sessions: z.object({ type: z.literal('search_sessions'), query: z.string(), limit: nullable(z.number()) }),
  usage_summary: z.object({ type: z.literal('usage_summary'), since: z.number() }),
  list_providers: z.object({ type: z.literal('list_providers') }),
  get_workspace_info: z.object({ type: z.literal('get_workspace_info'), cwd: z.string() }),
  list_allow_rules: z.object({ type: z.literal('list_allow_rules'), session_id: sid }),
  remove_allow_rule: z.object({ type: z.literal('remove_allow_rule'), session_id: sid, rule_id: z.string() }),
  list_jobs: z.object({ type: z.literal('list_jobs'), session_id: z.string().nullable() }),
  update_queued: z.object({ type: z.literal('update_queued'), session_id: sid, message_id: z.string(), text: z.string() }),
  remove_queued: z.object({ type: z.literal('remove_queued'), session_id: sid, message_id: z.string() }),
  promote_queued: z.object({ type: z.literal('promote_queued'), session_id: sid, message_id: z.string() }),
  retry_turn: z.object({ type: z.literal('retry_turn'), session_id: sid }),
  kill_job: z.object({ type: z.literal('kill_job'), job_id: z.string() }),
  set_watch: z.object({
    type: z.literal('set_watch'),
    session_id: sid,
    objective: z.string(),
    settings: z
      .object({
        enabled: z.boolean(),
        trigger: z.enum(['turn_end', 'interval']),
        interval_minutes: z.number(),
        max_nudges: z.number(),
        model: z.string().nullable(),
        budget_usd: z.number(),
      })
      .partial()
      .optional(),
  }),
  clear_watch: z.object({ type: z.literal('clear_watch'), session_id: sid }),
  get_watch: z.object({ type: z.literal('get_watch'), session_id: sid }),
  compact_session: z.object({ type: z.literal('compact_session'), session_id: sid, focus: nullable(z.string()) }),
  fork_session: z.object({
    type: z.literal('fork_session'),
    session_id: sid,
    message_id: z.string(),
    position: z.enum(['before', 'after']).optional(),
    title: nullable(z.string()),
    model: nullable(z.string()),
    effort: nullable(z.string()) as z.ZodType<T.Effort | null | undefined>,
  }),
  discard_messages: z.object({
    type: z.literal('discard_messages'),
    session_id: sid,
    message_id: z.string(),
    scope: z.enum(['turn', 'from_here', 'answer']),
    allow_summary_reset: z.boolean().optional(),
  }),
  restore_messages: z.object({
    type: z.literal('restore_messages'),
    session_id: sid,
    message_ids: z.array(z.string()),
    allow_summary_reset: z.boolean().optional(),
  }),
  erase_messages: z.object({ type: z.literal('erase_messages'), session_id: sid, message_ids: z.array(z.string()) }),
  start_prompt_helper: z.object({
    type: z.literal('start_prompt_helper'),
    session_id: nullable(z.string()),
    cwd: nullable(z.string()),
    draft: z.string(),
    attachments: z.array(z.string()).optional(),
    model: nullable(z.string()),
  }),
  close_prompt_helper: z.object({ type: z.literal('close_prompt_helper'), helper_id: z.string() }),
  archive_session: z.object({ type: z.literal('archive_session'), session_id: sid, archived: z.boolean() }),
} satisfies { [K in T.CommandType]: z.ZodType<T.CommandOf<K>> };

/** Every command type (the keys of the command schemas: a missing one fails to compile above). */
export const COMMAND_TYPES = Object.keys(COMMAND_SCHEMAS) as T.CommandType[];

export const CommandSchema: z.ZodType<T.Command> = z.discriminatedUnion('type', Object.values(COMMAND_SCHEMAS) as unknown as [
  (typeof COMMAND_SCHEMAS)['hello'],
  ...Array<(typeof COMMAND_SCHEMAS)[T.CommandType]>,
]) as unknown as z.ZodType<T.Command>;

export const ClientFrameSchema: z.ZodType<T.ClientFrame> = z.object({ id: z.number(), cmd: CommandSchema });

/** `<data_dir>/daemon.json` (Electron main only; it holds the token). */
export const DaemonInfoSchema: z.ZodType<T.DaemonInfo> = z.object({
  pid: z.number(),
  port: z.number(),
  token: z.string(),
  version: str(),
  protocol_version: num(),
  started_at: num(),
});

/** Validate a command result. Throws a `ProtocolError` (code `bad_result`) when it does not match. */
export function parseResult<K extends T.CommandType>(type: K, result: unknown): T.CommandResults[K] {
  const r = RESULT_SCHEMAS[type].safeParse(result);
  if (!r.success) throw new ProtocolError({ code: 'bad_result', message: `invalid ${type} result: ${r.error.message}` });
  return r.data;
}

/** Error thrown by `Connection.request` for `ok: false` responses and transport failures. */
export class ProtocolError extends Error {
  readonly code: string;
  readonly info: T.ErrorInfo;
  constructor(info: T.ErrorInfo) {
    super(info.message);
    this.name = 'ProtocolError';
    this.code = info.code;
    this.info = info;
  }
}
