/**
 * Realistic fixture generator for the mock bridge: 12 sessions across 3 projects in mixed states,
 * a long transcript with thinking, markdown, code, tables, Read/Edit(diff)/Shell/Grep tool calls in
 * every state, a pending permission, queued messages, todos, image attachments, a model catalog
 * with DeepSeek + OpenRouter GLM 5.3 pricing, provider health, jobs, allow rules, config.
 * Mirrors the reference mockups (docs/design/reference/content.js). Owner: data lane.
 */
import { emptyUsageTotals } from '../protocol/schemas';
import type { ProviderPreset,
  AllowRule,
  AttachmentMeta,
  ConfigView,
  FileEntry,
  Job,
  Message,
  ModelInfo,
  Part,
  PermissionRequest,
  ProviderStatus,
  QueuedMessage,
  Session,
  SessionId,
  TodoItem,
  ToolCallPart,
  ToolOutput,
  ToolState,
  UsageSummary,
  UsageTotals,
  WorkspaceInfo,
} from '../protocol/types';
import { countDiff } from '../tools';
import { fakeScreenshot } from './png';

export type Scenario = 'main' | 'empty' | 'long' | 'idle' | 'permission' | 'states' | 'fresh' | 'quick';

export interface MockSessionState {
  session: Session;
  messages: Message[];
  permissions: PermissionRequest[];
}

export interface MockAttachment {
  meta: AttachmentMeta;
  bytes: () => Uint8Array;
}

export interface MockWorld {
  now: number;
  sessions: Map<SessionId, MockSessionState>;
  models: ModelInfo[];
  config: ConfigView;
  providers: ProviderStatus[];
  jobs: Job[];
  allowRules: Map<SessionId, AllowRule[]>;
  workspaces: Map<string, WorkspaceInfo>;
  files: Map<string, FileEntry[]>;
  attachments: Map<string, MockAttachment>;
  usage: UsageSummary;
  /** Session to open on launch (null = Home). */
  activeSessionId: SessionId | null;
  /** The session the scripted live stream continues (null = none). */
  liveSessionId: SessionId | null;
}

// ---------------------------------------------------------------------------------------------
// ids and builders

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

export const PROJECTS = {
  codado: 'C:\\Users\\alice\\Documents\\codado',
  tidepool: 'C:\\Users\\alice\\work\\tidepool-web',
  ledger: 'ssh://build-01/srv/ledger-api',
} as const;

export const S = {
  mention: 'ses_01JMOCK00000000000000S01',
  compaction: 'ses_01JMOCK00000000000000S02',
  retry: 'ses_01JMOCK00000000000000S03',
  fts: 'ses_01JMOCK00000000000000S04',
  windowState: 'ses_01JMOCK00000000000000S05',
  passkeys: 'ses_01JMOCK00000000000000S06',
  checkout: 'ses_01JMOCK00000000000000S07',
  darkAudit: 'ses_01JMOCK00000000000000S08',
  reconcile: 'ses_01JMOCK00000000000000S09',
  sqlx: 'ses_01JMOCK00000000000000S10',
  idempotency: 'ses_01JMOCK00000000000000S11',
  gallery: 'ses_01JMOCK00000000000000S12',
  /** A parent session with two agents (child sessions): one running, one finished. */
  agentsParent: 'ses_01JMOCK00000000000000S13',
  agentRetries: 'ses_01JMOCK00000000000000S14',
  agentPermissions: 'ses_01JMOCK00000000000000S15',
} as const;

let seq = 0;
/** Presets the mock daemon offers (a subset of codado-provider's list). */
export const MOCK_PRESETS: ProviderPreset[] = [
  { id: 'openai', name: 'OpenAI', base_url: 'https://api.openai.com/v1', api_key_env: 'OPENAI_API_KEY', key_url: 'https://platform.openai.com/api-keys', requires_key: true, local: false, note: 'GPT models' },
  { id: 'gemini', name: 'Google Gemini', base_url: 'https://generativelanguage.googleapis.com/v1beta/openai', api_key_env: 'GEMINI_API_KEY', key_url: 'https://aistudio.google.com/apikey', requires_key: true, local: false, note: "Gemini models through Google's OpenAI-compatible endpoint" },
  { id: 'groq', name: 'Groq', base_url: 'https://api.groq.com/openai/v1', api_key_env: 'GROQ_API_KEY', key_url: 'https://console.groq.com/keys', requires_key: true, local: false, note: 'Open models on very fast inference' },
  { id: 'mistral', name: 'Mistral', base_url: 'https://api.mistral.ai/v1', api_key_env: 'MISTRAL_API_KEY', key_url: 'https://console.mistral.ai/api-keys', requires_key: true, local: false, note: 'Mistral and Codestral models' },
  { id: 'ollama', name: 'Ollama', base_url: 'http://localhost:11434/v1', api_key_env: null, key_url: null, requires_key: false, local: true, note: 'Models running in Ollama on this computer' },
  { id: 'lmstudio', name: 'LM Studio', base_url: 'http://localhost:1234/v1', api_key_env: null, key_url: null, requires_key: false, local: true, note: "Models loaded in LM Studio's local server" },
];

export function mockId(prefix: 'msg' | 'att' | 'req' | 'job' | 'call' | 'rule' | 'ses' | 'rwd'): string {
  seq += 1;
  return `${prefix}_01JMOCK${String(seq).padStart(16, '0')}`;
}

export function usageTotals(p: Partial<UsageTotals>): UsageTotals {
  return { ...emptyUsageTotals(), ...p };
}

export function mkSession(p: Partial<Session> & Pick<Session, 'id' | 'title' | 'cwd'>, now: number): Session {
  return {
    model: 'deepseek/deepseek-v4.1-flash',
    effort: 'high',
    permission_mode: 'ask_writes',
    status: 'idle',
    created_at: now - DAY,
    updated_at: now,
    parent_id: null,
    group_id: null,
    tags: [],
    meta: null,
    usage: emptyUsageTotals(),
    message_count: 0,
    queued: [],
    todos: [],
    ...p,
    // The fixtures' order is their `updated_at`.
    last_user_at: p.last_user_at ?? p.updated_at ?? now,
  };
}

export const text = (t: string): Part => ({ type: 'text', text: t });
export const reasoning = (t: string, durationMs: number | null = null): Part => ({ type: 'reasoning', text: t, duration_ms: durationMs });

export function output(content: string, metadata: Record<string, unknown> = {}, extra: Partial<ToolOutput> = {}): ToolOutput {
  return { content, is_error: false, truncated: false, metadata: metadata as ToolOutput['metadata'], attachments: [], full_output_blob: null, ...extra };
}

export function tool(
  name: string,
  input: Record<string, unknown>,
  state: ToolState,
  opts: { title?: string | null; output?: ToolOutput | null; started?: number | null; ended?: number | null; rawInput?: string } = {},
): ToolCallPart {
  return {
    type: 'tool_call',
    call_id: mockId('call'),
    name,
    input: opts.rawInput ?? JSON.stringify(input),
    state,
    title: opts.title ?? null,
    output: opts.output ?? null,
    started_at: opts.started ?? null,
    ended_at: opts.ended ?? null,
  };
}

/**
 * When a fixture message finished, the way the daemon fills `finished_at`: a user message at its
 * creation; an assistant message at the latest time its parts carry (reasoning duration, tool end);
 * a message still streaming (no `finish`) never.
 */
export function fixtureFinishedAt(m: Pick<Message, 'role' | 'created_at' | 'finish' | 'parts'>): number | null {
  if (m.role === 'user') return m.created_at;
  if (m.finish === null) return null;
  let t = m.created_at;
  for (const p of m.parts) {
    if (p.type === 'reasoning' && p.duration_ms) t += p.duration_ms;
    else if (p.type === 'tool_call' && p.ended_at != null) t = Math.max(t, p.ended_at);
  }
  return t;
}

export function mkMessage(sid: SessionId, n: number, role: 'user' | 'assistant', parts: Part[], at: number, extra: Partial<Message> = {}): Message {
  const m: Message = {
    id: mockId('msg'),
    session_id: sid,
    seq: n,
    role,
    origin: role === 'user' ? 'user' : 'assistant',
    created_at: at,
    model: role === 'assistant' ? 'deepseek/deepseek-v4.1-flash' : null,
    parts,
    usage: null,
    finish: role === 'assistant' ? 'stop' : null,
    error: null,
    discarded: false,
    ...extra,
  };
  if (extra.finished_at === undefined) m.finished_at = fixtureFinishedAt(m);
  return m;
}

// ---------------------------------------------------------------------------------------------
// models, providers, config

export function mockModels(): ModelInfo[] {
  const m = (p: Partial<ModelInfo> & Pick<ModelInfo, 'provider' | 'id' | 'display_name'>): ModelInfo => ({
    context_window: 1_048_576,
    max_output_tokens: 393_216,
    supports_images: false,
    supports_reasoning: true,
    supports_tools: true,
    effort_levels: ['off', 'low', 'high', 'max'],
    pricing: null,
    source: 'builtin',
    ...p,
  });
  return [
    m({ provider: 'deepseek', id: 'deepseek-v4.1-flash', display_name: 'DeepSeek V4.1 Flash', supports_images: true, pricing: { input_per_mtok: 0.28, cache_hit_per_mtok: 0.028, output_per_mtok: 1.1 } }),
    m({ provider: 'deepseek', id: 'deepseek-v4-pro', display_name: 'DeepSeek V4 Pro', effort_levels: ['low', 'high', 'max'], pricing: { input_per_mtok: 0.55, cache_hit_per_mtok: 0.055, output_per_mtok: 2.19 } }),
    m({ provider: 'glm', id: 'glm-5.3', display_name: 'GLM-5.3', context_window: 205_000, max_output_tokens: 131_072, effort_levels: ['off', 'high'], pricing: { input_per_mtok: 0.6, cache_hit_per_mtok: 0.11, output_per_mtok: 2.2 } }),
    m({ provider: 'glm', id: 'glm-5.3v', display_name: 'GLM-5.3V', context_window: 131_072, context_source: 'assumed', max_output_tokens: 32_768, supports_images: true, effort_levels: ['off', 'high'], pricing: { input_per_mtok: 0.6, cache_hit_per_mtok: 0.11, output_per_mtok: 1.8 } }),
    m({ provider: 'openrouter', id: 'z-ai/glm-5.3', display_name: 'GLM 5.3', context_window: 205_000, max_output_tokens: 131_072, effort_levels: ['off', 'high'], source: 'discovered', pricing: { input_per_mtok: 0.65, cache_hit_per_mtok: 0.13, output_per_mtok: 2.4 } }),
    m({ provider: 'openrouter', id: 'deepseek/deepseek-v4.1-flash', display_name: 'DeepSeek V4.1 Flash', supports_images: true, source: 'discovered', pricing: { input_per_mtok: 0.3, cache_hit_per_mtok: 0.03, output_per_mtok: 1.2 } }),
    m({ provider: 'openrouter', id: 'z-ai/glm-5.2', display_name: 'GLM 5.2', context_window: 205_000, max_output_tokens: 131_072, effort_levels: ['off', 'high'], source: 'discovered', pricing: { input_per_mtok: 0.55, cache_hit_per_mtok: 0.11, output_per_mtok: 2.2 } }),
    m({ provider: 'openrouter', id: 'z-ai/glm-4.7', display_name: 'GLM 4.7', context_window: 131_072, max_output_tokens: 98_304, effort_levels: [], supports_reasoning: false, source: 'discovered', pricing: { input_per_mtok: 0.38, cache_hit_per_mtok: 0.07, output_per_mtok: 1.6 } }),
  ];
}

export function mockProviders(now: number): ProviderStatus[] {
  return [
    { id: 'deepseek', profile: 'deepseek', has_api_key: true, connected: true, latency_ms: 182, rate_limited_until: null, last_error: null, models: 2 },
    { id: 'glm', profile: 'glm', has_api_key: true, connected: true, latency_ms: 640, rate_limited_until: now + 4 * MIN, last_error: { code: '429', message: 'rate limited', at: now - MIN }, models: 2 },
    { id: 'openrouter', profile: 'openrouter', has_api_key: true, connected: false, latency_ms: null, rate_limited_until: null, last_error: { code: '401', message: 'key rejected', at: now - 20 * MIN }, models: 4 },
  ];
}

export function mockConfig(models: ModelInfo[]): ConfigView {
  const prov = (profile: 'deepseek' | 'glm' | 'openrouter', base_url: string, env: string, hint: string, filter: string[] = []) => ({
    preset: null,
    profile,
    base_url,
    api_key_env: env,
    headers: {},
    max_retries: 5,
    connect_timeout_secs: 15,
    idle_timeout_secs: 300,
    models: models.filter((m) => m.provider === profile),
    discover_models: true,
    model_filter: filter,
    curate_models: true,
    max_concurrent: null,
    requests_per_minute: null,
    has_api_key: true,
    api_key_hint: hint,
  });
  return {
    default_model: 'deepseek/deepseek-v4.1-flash',
    default_effort: 'high',
    permission_mode: 'ask_writes',
    resume_on_start: true,
    quick_reply: true,
    providers: {
      deepseek: prov('deepseek', 'https://api.deepseek.com', 'DEEPSEEK_API_KEY', '…3f9a'),
      glm: prov('glm', 'https://api.z.ai/api/coding/paas/v4', 'ZAI_API_KEY', '…71c2'),
      openrouter: prov('openrouter', 'https://openrouter.ai/api/v1', 'OPENROUTER_API_KEY', '…b1a0', ['z-ai/glm-5', 'deepseek/deepseek-v4']),
    },
    shell: { program: 'auto', extra_args: [], env_deny: [], env_passthrough: [] },
    limits: {
      tool_output_chars: 30_000,
      read_default_lines: 2_000,
      read_max_line_chars: 2_000,
      shell_timeout_ms: 120_000,
      shell_max_timeout_ms: 600_000,
      max_steps: 500,
      glob_max_results: 1_000,
      grep_max_results: 500,
      max_attachment_bytes: 20 * 1024 * 1024,
      delta_flush_ms: 8,
      checkpoint_ms: 500,
      max_output_tokens: null,
      max_subagents: 32,
      max_agent_depth: 3,
      agent_wakes: 200,
      outage_wait_secs: 43_200,
    memory_guard: true,
    },
    ui: { collapse_reasoning: true, fps: 60, mouse: true, inline_images: true, theme: 'dark', font_size: 14, notifications: true },
    permissions: { network: 'ask', ask_outside_reads: false },
    webfetch: { enabled: true, allow_private_hosts: [], use_system_proxy: false },
    search: { mode: 'all', order: ['serper', 'deepseek', 'brave', 'tavily', 'exa', 'searxng'], disabled: ['duckduckgo'], max_results: 8, cache_minutes: 15, searxng_url: '' },
    git: { trusted_dirs: [] },
    desktop: { enabled: false, deny_apps: [], allow_apps: [], signal: 'turn', whole_screen: true },
    browser: { enabled: false, headless: false, path: '', idle_minutes: 10, solver: '', daily_cap_usd: 1, insecure: false },
    lsp: { enabled: true, trusted_dirs: [], warnings: false, wait_ms: 2500, idle_minutes: 10, max_servers: 4, servers: {} },
    memory: { enabled: true },
    agent_models: [],
    revision: 1,
  };
}

// ---------------------------------------------------------------------------------------------
// transcript content (s1: "Fast @-mention file search")

const FILES_RS_DIFF = `--- a/crates/codado-daemon/src/files.rs
+++ b/crates/codado-daemon/src/files.rs
@@ -36,6 +36,15 @@ impl FilesService {
     /// Fuzzy file search for the @-mention popover.
-    pub fn list_files(&self, req: ListFiles) -> Result<Vec<FileMatch>> {
-        let walk = WalkBuilder::new(&req.cwd).hidden(false).build();
-        let paths: Vec<_> = walk.flatten().map(|e| e.into_path()).collect();
-        Ok(rank(&paths, &req.query, req.limit))
+    pub fn list_files(&self, req: &ListFiles) -> Result<Vec<FileMatch>> {
+        let index = match self.indexes.get(&req.cwd) {
+            Some(index) => index.clone(),
+            None => {
+                let index = Arc::new(FileIndex::build(&req.cwd)?);
+                self.indexes.insert(req.cwd.clone(), index.clone());
+                index
+            }
+        };
+        Ok(index.rank(&req.query, req.limit))
+    }
+
+    pub fn invalidate(&self, cwd: &Path) {
+        self.indexes.remove(cwd);
     }
 }`;

const CARGO_DIFF = `--- a/crates/codado-daemon/Cargo.toml
+++ b/crates/codado-daemon/Cargo.toml
@@ -21,6 +21,8 @@ ignore = "0.4"
 serde = { workspace = true }
 serde_json = { workspace = true }
+nucleo-matcher = "0.3"
+notify = "8"
 tokio = { workspace = true }
 tracing = { workspace = true }`;

const CARGO_TEST_OUTPUT = `   Compiling codado-daemon v0.4.2 (C:\\Users\\alice\\Documents\\codado\\crates\\codado-daemon)
    Finished \`test\` profile [unoptimized + debuginfo] target(s) in 3.84s
     Running unittests src\\lib.rs (target\\debug\\deps\\codado_daemon-5f2c9a1e7b3d4c60.exe)

running 9 tests
test files::tests::builds_index_once_per_root ... ok
test files::tests::empty_query_returns_recent_files ... ok
test files::tests::ignores_gitignored_paths ... ok
test files::tests::index_updates_on_create_and_remove ... ok
test files::tests::invalidate_drops_the_index ... ok
test files::tests::limit_is_respected ... ok
test files::tests::query_ranks_basename_matches_first ... ok
test files::tests::smart_case_matches_uppercase_needle ... ok
test files::tests::subsequence_matches_across_segments ... ok

test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 212 filtered out; finished in 0.31s`;

function numbered(lines: string[], start = 1): string {
  return lines.map((l, i) => `${String(start + i).padStart(6)}\t${l}`).join('\n');
}

const FILES_RS_HEAD = numbered([
  'use std::path::{Path, PathBuf};',
  'use std::sync::Arc;',
  '',
  'use dashmap::DashMap;',
  'use ignore::WalkBuilder;',
  'use serde::{Deserialize, Serialize};',
  '',
  '/// One `@` mention candidate.',
  '#[derive(Debug, Clone, Serialize, Deserialize)]',
  'pub struct FileMatch {',
  '    pub path: String,',
  '    pub is_dir: bool,',
  '    pub size: u64,',
  '}',
  '',
  '#[derive(Debug, Clone, Deserialize)]',
  'pub struct ListFiles {',
  '    pub cwd: PathBuf,',
  '    pub query: String,',
  '    pub limit: usize,',
  '}',
]);

export const S1_ANSWER_1 = `The time goes into the walk, not the matching. Every keystroke sends \`list_files\`, and the handler rebuilds an ignore-aware \`WalkBuilder\` over all **48,213** files before it scores anything. Your trace shows 310–420 ms per call, 90% of it inside \`ignore::Walk\`.

Nothing in that walk depends on the query, so it can happen once per workspace:

1. Keep a \`FileIndex\` per workspace root, built on first use.
2. Keep it fresh with a debounced \`notify\` watcher instead of re-walking.
3. Rank with \`nucleo-matcher\`, which scores 48k paths in about 2 ms.

\`\`\`rust crates/codado-daemon/src/files.rs
pub struct FileIndex {
    root: PathBuf,
    paths: RwLock<Vec<Utf32String>>,
    _watcher: RecommendedWatcher,  // dropped with the index
}
\`\`\`

Where the 412 ms of a single keystroke goes, from your trace:

| Span | Time | Share |
|---|---:|---:|
| \`ignore::Walk\` over 48,213 entries | 371 ms | 90% |
| \`.gitignore\` matching | 26 ms | 6% |
| Fuzzy scoring (\`strsim\`) | 11 ms | 3% |
| JSON encode + send | 4 ms | 1% |

Want me to implement it? It touches \`files.rs\` and adds \`nucleo-matcher\` and \`notify\` to the daemon.`;

export const S1_LIVE_THINKING =
  'Tests pass and the index rebuild is off the keystroke path. The remaining 150 ms is the popover\'s own debounce, which was masking the slow walk. With responses around 3 ms the debounce can go and results can render in the same frame as the keystroke. Before changing it I want a baseline from the e2e spec on WebKit, since WebKitGTK is where the old popover dropped frames, so the next step is running `mention.spec.ts` with the webkit project and comparing frame times';

/** The scripted continuation of the live message (streamed when `stream` is on). */
export const S1_LIVE_CONTINUATION = {
  thinkingTail: ' before and after removing the debounce. I will keep the previous results visible while a query is in flight so the list never flashes empty.',
  answer: `Baseline captured on WebKit before touching the popover:

| Metric | Before | After |
|---|---:|---:|
| Keystroke → first result | 412 ms | 9 ms |
| Frames over 33 ms while typing | 14 | 0 |
| \`list_files\` p99 | 420 ms | 3.1 ms |

The debounce is gone and the popover keeps the previous results until the new ones arrive:

\`\`\`tsx apps/desktop/src/components/composer/MentionPopover.tsx
const results = useDeferredValue(query ? fresh ?? previous : recent);
\`\`\`

Running the WebKit spec again to confirm.`,
  shellCommand: 'npx playwright test e2e/mention.spec.ts --project=webkit',
  shellOutput: `Running 6 tests using 3 workers

  ✓  1 [webkit] › mention.spec.ts:12:3 › opens on @ (412ms)
  ✓  2 [webkit] › mention.spec.ts:24:3 › filters as you type (388ms)
  ✓  3 [webkit] › mention.spec.ts:41:3 › keeps previous results while loading (290ms)
  ✓  4 [webkit] › mention.spec.ts:58:3 › inserts a mention chip on Enter (305ms)
  ✓  5 [webkit] › mention.spec.ts:70:3 › closes on Escape (122ms)
  ✓  6 [webkit] › mention.spec.ts:83:3 › no frame over 33 ms while typing (1.9s)

  6 passed (4.1s)`,
  finalText: 'All six WebKit checks pass, including the new frame-time assertion. The popover now answers in the same frame as the keystroke.',
};

const EARLIER_TURNS: Array<[string, string]> = [
  ['What does the @ popover call when I type?', 'It sends `list_files { session_id, query, limit: 50 }` on every keystroke after a 150 ms debounce. The daemon walks the session cwd with `ignore::WalkBuilder`, scores every path with `strsim`, and returns the top 50.'],
  ['Is the walk cached anywhere?', 'No. `FilesService::list_files` builds a new walker per call. There is a 10 s cache in the old TUI client, but the desktop popover bypasses it.'],
  ['How many files does this repo have after .gitignore?', '**48,213** entries, most of them under `target-agents/` which is ignored by a nested `.gitignore` that the walker has to read on every call.'],
];

function s1Messages(sid: SessionId, now: number, liveThinking: boolean): Message[] {
  const msgs: Message[] = [];
  let n = 0;
  let t = now - 3 * HOUR;
  for (const [q, a] of EARLIER_TURNS) {
    msgs.push(mkMessage(sid, n++, 'user', [text(q)], t));
    t += 30_000;
    msgs.push(
      mkMessage(sid, n++, 'assistant', [reasoning('The user asks about the popover data path. Check files.rs and the composer.', 3000), text(a)], t, {
        usage: { input_tokens: 120_000 + n * 1000, output_tokens: 600, reasoning_tokens: 180, cache_read_tokens: 118_000, cache_miss_tokens: 2_000 + n * 1000, cost_usd: null },
      }),
    );
    t += 20 * MIN;
  }

  // Turn 1 (reference content.js turn1)
  const img: AttachmentMeta = {
    id: 'att_01JMOCKIMAGE000000000000001',
    name: 'mention-lag.png',
    mime: 'image/png',
    size: 412_118,
    sha256: 'a1'.repeat(32),
    kind: { type: 'image', width: 1280, height: 720 },
    source_path: null,
  };
  const trace: AttachmentMeta = {
    id: 'att_01JMOCKFILE0000000000000001',
    name: 'list-files-trace.json',
    mime: 'application/json',
    size: 1_887_437,
    sha256: 'b2'.repeat(32),
    kind: { type: 'text' },
    source_path: null,
  };
  t = now - 40 * MIN;
  msgs.push(
    mkMessage(
      sid,
      n++,
      'user',
      [
        { type: 'attachment', attachment: img },
        { type: 'attachment', attachment: trace },
        text('Typing in the @ popover lags on this repo — `trans` takes ~400 ms before anything shows (screenshot). Can you find where the time goes? The devtools trace is attached.'),
      ],
      t,
    ),
  );
  const t1 = t + 2_000;
  msgs.push(
    mkMessage(
      sid,
      n++,
      'assistant',
      [
        reasoning(
          'The trace shows a long task on every keystroke. The popover debounce is 150 ms, but the response itself takes 300–420 ms, so the walk must be the cost. Read files.rs to see how list_files is implemented, then search for its callers, and check the composer side to confirm nothing else is slow.',
          8_000,
        ),
        tool('read', { path: 'crates/codado-daemon/src/files.rs' }, 'completed', {
          title: 'crates/codado-daemon/src/files.rs',
          output: output(FILES_RS_HEAD, { path: 'crates/codado-daemon/src/files.rs', start_line: 1, end_line: 186, total_lines: 186 }),
          started: t1 + 9_000,
          ended: t1 + 9_040,
        }),
        tool('grep', { pattern: 'list_files', path: 'crates/' }, 'completed', {
          title: 'list_files in crates/',
          output: output('crates/codado-daemon/src/files.rs:38:    pub fn list_files(&self, req: ListFiles)\ncrates/codado-daemon/src/server.rs:212:        Command::ListFiles { .. } =>', { files: 3, matches: 14, shown: 14 }),
          started: t1 + 9_050,
          ended: t1 + 9_120,
        }),
        tool('read', { path: 'apps/desktop/src/composer/Mention.tsx' }, 'completed', {
          title: 'apps/desktop/src/composer/Mention.tsx',
          output: output(numbered(['import { useEffect, useState } from "react";', '', 'export function Mention({ query }: { query: string }) {', '  const [items, setItems] = useState<FileEntry[]>([]);']), {
            start_line: 1,
            end_line: 92,
            total_lines: 92,
          }),
          started: t1 + 9_130,
          ended: t1 + 9_170,
        }),
        text(S1_ANSWER_1),
      ],
      t1,
      { usage: { input_tokens: 394_000, output_tokens: 2_900, reasoning_tokens: 2_500, cache_read_tokens: 382_180, cache_miss_tokens: 11_820, cost_usd: 0.005 } },
    ),
  );

  // Turn 2 (reference turn2, live)
  t = now - 5 * MIN;
  msgs.push(mkMessage(sid, n++, 'user', [text('Yes, implement it — then run the daemon tests.')], t));
  const t2 = t + 1_500;
  const todos: TodoItem[] = s1Todos();
  const filesStat = countDiff(FILES_RS_DIFF);
  const cargoStat = countDiff(CARGO_DIFF);
  const liveParts: Part[] = [
    reasoning('Plan: add a FileIndex per workspace root, wire notify for invalidation, swap strsim for nucleo-matcher, then run the files tests.', 4_000),
    tool('todo', { items: todos }, 'completed', {
      output: output('Updated the plan: 2 of 6 done.', { todos }),
      started: t2 + 4_200,
      ended: t2 + 4_210,
    }),
    tool('edit', { path: 'crates/codado-daemon/src/files.rs', old_string: '…', new_string: '…' }, 'completed', {
      title: 'crates/codado-daemon/src/files.rs',
      output: output('Edited crates/codado-daemon/src/files.rs (+15 −4).', { path: 'crates/codado-daemon/src/files.rs', diff: FILES_RS_DIFF, added: filesStat.added, removed: filesStat.removed, created: false }),
      started: t2 + 20_000,
      ended: t2 + 21_200,
    }),
    tool('edit', { path: 'crates/codado-daemon/Cargo.toml', old_string: '…', new_string: '…' }, 'completed', {
      title: 'crates/codado-daemon/Cargo.toml',
      output: output('Edited crates/codado-daemon/Cargo.toml (+2).', { path: 'crates/codado-daemon/Cargo.toml', diff: CARGO_DIFF, added: cargoStat.added, removed: cargoStat.removed, created: false }),
      started: t2 + 22_000,
      ended: t2 + 22_300,
    }),
    tool('shell', { command: 'cargo test -p codado-daemon files::' }, 'completed', {
      title: 'cargo test -p codado-daemon files::',
      output: output(CARGO_TEST_OUTPUT, { exit_code: 0, timed_out: false, cancelled: false, duration_ms: 4_200, shell: 'Git Bash', workdir: PROJECTS.codado, output_chars: 1204 }),
      started: t2 + 30_000,
      ended: t2 + 34_200,
    }),
  ];
  if (liveThinking) liveParts.push(reasoning(S1_LIVE_THINKING, null));
  msgs.push(
    mkMessage(sid, n++, 'assistant', liveParts, t2, {
      finish: liveThinking ? null : 'stop',
      usage: liveThinking ? null : { input_tokens: 412_318, output_tokens: 3_400, reasoning_tokens: 1_300, cache_read_tokens: 395_825, cache_miss_tokens: 16_493, cost_usd: 0.006 },
    }),
  );
  return msgs;
}

function s1Todos(): TodoItem[] {
  return [
    { content: 'Find where list_files spends its time', status: 'completed' },
    { content: 'Cache a FileIndex per workspace', status: 'completed' },
    { content: 'Baseline mention.spec.ts on WebKit', status: 'in_progress' },
    { content: 'Drop the 150 ms popover debounce', status: 'pending' },
    { content: 'Keep previous results while a query is in flight', status: 'pending' },
    { content: 'Update DESKTOP.md numbers', status: 'pending' },
  ];
}

// ---------------------------------------------------------------------------------------------
// tool-state gallery (s12)

function galleryMessages(sid: SessionId, now: number, cwd: string): Message[] {
  const t = now - 3 * HOUR;
  const at = (s: number) => t + s * 1000;
  const parts: Part[] = [
    reasoning('Fixture: every tool in every state, for UI development.', 1_200),
    tool('read', { path: 'src/lib/api.ts' }, 'completed', { title: 'src/lib/api.ts', output: output(numbered(['import { store } from "./store";', 'export const x = 1;']), { start_line: 1, end_line: 420, total_lines: 420 }), started: at(1), ended: at(1.1) }),
    tool('read', { path: 'src/lib/huge.ts' }, 'running', { title: 'src/lib/huge.ts', started: at(2) }),
    tool('read', { path: 'src/missing.ts' }, 'error', { title: 'src/missing.ts', output: output('Error: file not found: src/missing.ts', {}, { is_error: true }), started: at(3), ended: at(3.01) }),
    tool('read', { path: 'docs/design/reference/shots/main-dark.png' }, 'completed', {
      title: 'docs/design/reference/shots/main-dark.png',
      output: output('Image docs/design/reference/shots/main-dark.png (PNG, 1440×900, 270 KB) is attached below.', { image: true, mime: 'image/png', attachment_id: 'att_01JMOCKIMAGE000000000000002' }, {
        attachments: [{ id: 'att_01JMOCKIMAGE000000000000002', name: 'main-dark.png', mime: 'image/png', size: 270_492, sha256: 'c3'.repeat(32), kind: { type: 'image', width: 1440, height: 900 }, source_path: `${cwd}\\docs\\design\\reference\\shots\\main-dark.png` }],
      }),
      started: at(4),
      ended: at(4.2),
    }),
    tool('grep', { pattern: 'useSyncExternalStore', path: 'src/' }, 'completed', { title: 'useSyncExternalStore in src/', output: output('src/lib/api.ts:12:import { useSyncExternalStore } from "react";', { files: 1, matches: 7, shown: 7 }), started: at(5), ended: at(5.05) }),
    tool('grep', { pattern: 'TODO' }, 'pending', { title: 'TODO' }),
    tool('glob', { pattern: 'src/**/*.tsx' }, 'completed', { title: 'src/**/*.tsx', output: output('src/App.tsx\nsrc/main.tsx', { count: 212, shown: 100 }), started: at(6), ended: at(6.02) }),
    tool('list', { path: 'src' }, 'completed', { title: 'src', output: output('src/\n  components/\n  lib/\n  styles/', { directories: 3, files: 2, depth: 1 }), started: at(6.5), ended: at(6.51) }),
    tool('webfetch', { url: 'https://shiki.style/guide/regex-engines' }, 'completed', { title: 'https://shiki.style/guide/regex-engines', output: output('Regex engines … JavaScript engine is recommended for browsers.', { url: 'https://shiki.style/guide/regex-engines', status: 200, content_type: 'text/html', kind: 'html', chars: 18_200 }), started: at(7), ended: at(7.8) }),
    tool('edit', {}, 'streaming', { rawInput: '{"path":"src/lib/store/store.ts","old_string":"const NOTICE_CAP = 20;","new_str', title: null }),
    tool('edit', { path: 'src/lib/format.ts', old_string: 'a', new_string: 'b' }, 'pending', { title: 'src/lib/format.ts' }),
    tool('edit', { path: 'crates/codado-daemon/src/files.rs', old_string: '…', new_string: '…' }, 'completed', {
      title: 'crates/codado-daemon/src/files.rs',
      output: output(
        'Edited.\n\nrust-analyzer: 1 error in crates/codado-daemon/src/files.rs\ncrates/codado-daemon/src/files.rs:44:21: error[E0425]: cannot find value `limit` in this scope',
        {
          path: 'crates/codado-daemon/src/files.rs',
          diff: FILES_RS_DIFF,
          ...countDiff(FILES_RS_DIFF),
          created: false,
          diagnostics: {
            server: 'rust-analyzer',
            language: 'rust',
            root: PROJECTS.codado,
            path: 'crates/codado-daemon/src/files.rs',
            status: 'ok',
            elapsed_ms: 840,
            errors: 1,
            warnings: 1,
            items: [
              { path: 'crates/codado-daemon/src/files.rs', line: 44, column: 21, severity: 'error', code: 'E0425', source: 'rustc', message: 'cannot find value `limit` in this scope' },
              { path: 'crates/codado-daemon/src/files.rs', line: 3, column: 5, severity: 'warning', code: 'unused_imports', source: 'rustc', message: 'unused import: `std::fs`' },
            ],
            other_files: [],
            truncated: false,
          },
        },
      ),
      started: at(8),
      ended: at(9.4),
    }),
    tool('edit', { path: 'src/lib/tools.ts', old_string: 'x', new_string: 'y' }, 'error', { title: 'src/lib/tools.ts', output: output('Error: old_string not found in src/lib/tools.ts. Read the file again; it changed since you last read it.', {}, { is_error: true }), started: at(10), ended: at(10.02) }),
    tool('edit', { path: '.env', old_string: 'A=1', new_string: 'A=2' }, 'denied', { title: '.env', output: output('Denied by the user: "never touch .env"', {}, { is_error: true }), started: at(11), ended: at(15) }),
    tool('edit', { path: 'src/App.tsx', old_string: 'a', new_string: 'b' }, 'aborted', { title: 'src/App.tsx', started: at(16), ended: at(17) }),
    tool('write', { path: 'src/lib/new-file.ts', content: 'export const answer = 42;\n' }, 'completed', {
      title: 'src/lib/new-file.ts',
      output: output('Created src/lib/new-file.ts.', { path: 'src/lib/new-file.ts', diff: '--- /dev/null\n+++ b/src/lib/new-file.ts\n@@ -0,0 +1,3 @@\n+// New module\n+export const answer = 42;\n+export default answer;', added: 3, removed: 0, created: true }),
      started: at(18),
      ended: at(18.1),
    }),
    tool('shell', { command: 'npm run build' }, 'running', { title: 'npm run build', output: output('> codado-desktop@0.1.0 build\n> vite build\n\nvite v8.3.4 building for production...\ntransforming (412) src/components/transcript/Transcript.tsx'), started: now - 40_000 }),
    tool('shell', { command: 'cargo test -p codado-daemon files::' }, 'completed', { title: 'cargo test -p codado-daemon files::', output: output(CARGO_TEST_OUTPUT, { exit_code: 0, duration_ms: 4_200, output_chars: 1204 }), started: at(20), ended: at(24.2) }),
    tool('shell', { command: 'cargo build -p codado-bench --release' }, 'error', {
      title: 'cargo build -p codado-bench --release',
      output: output('error[E0425]: cannot find value `sessions` in this scope\n  --> crates/codado-bench/src/live.rs:88:17\n   |\n88 |     for s in sessions {\n   |              ^^^^^^^^ not found in this scope\n\nerror: could not compile `codado-bench` (bin "codado-bench") due to 1 previous error', { exit_code: 101, duration_ms: 12_400 }, { is_error: true }),
      started: at(30),
      ended: at(42.4),
    }),
    tool('shell', { command: 'rm -rf target' }, 'denied', { title: 'rm -rf target', output: output('Denied by the user.', {}, { is_error: true }), started: at(50), ended: at(52) }),
    tool('shell', { command: 'cargo bench -p codado-store' }, 'aborted', { title: 'cargo bench -p codado-store', output: output('Benchmarking insert_parts/1000: Collecting 100 samples', { cancelled: true, duration_ms: 372_000 }), started: at(60), ended: at(432) }),
    tool('shell', { command: 'pnpm dev' }, 'completed', { title: 'pnpm dev', output: output('Started background job job_01JMOCKJOB00000000000001 (pid 18432).', { job_id: 'job_01JMOCKJOB00000000000001', pid: 18432, background: true }), started: at(440), ended: at(440.5) }),
    tool('job_output', { job_id: 'job_01JMOCKJOB00000000000001' }, 'completed', { title: 'job_01JMOCKJOB00000000000001', output: output('  VITE v8.3.4  ready in 412 ms\n\n  ➜  Local:   http://localhost:5173/', { job_id: 'job_01JMOCKJOB00000000000001', running: true, exit_code: null }), started: at(445), ended: at(445.1) }),
    text('That is every tool state. Errors expand by default; completed read-only calls fold into "Explored …".'),
  ];
  return [
    mkMessage(sid, 0, 'user', [text('Show me every tool card state.')], t - 5_000),
    mkMessage(sid, 1, 'assistant', parts, t, { usage: { input_tokens: 52_000, output_tokens: 1_900, reasoning_tokens: 300, cache_read_tokens: 40_000, cache_miss_tokens: 12_000, cost_usd: null } }),
    mkMessage(sid, 2, 'user', [text('Now fail.')], t + 500_000, { origin: 'watchguard' }),
    mkMessage(sid, 3, 'assistant', [text('Starting the retry loop…')], t + 501_000, { finish: 'error', error: 'provider 429, retries exhausted.' }),
  ];
}

/**
 * The newer tools in the gallery (scenario `states` only, so the other scenarios keep their ids and
 * goldens): web_search, file_outline, find_symbol, git, ask_user (answered, dismissed, waiting for
 * an answer) and task (done, and a subagent waiting for approval of an edit). Shapes follow
 * codado-tools / the daemon (metadata, `[subagent: …]` titles, ask_user detail JSON).
 */
function galleryNewTools(sid: SessionId, now: number, cwd: string, firstSeq: number): { messages: Message[]; permissions: PermissionRequest[] } {
  const t = now - 2 * HOUR;
  const at = (s: number) => t + s * 1000;
  const outlineText = [
    'Outline of src/lib/store/store.ts (1318 lines):',
    '',
    '- L184  type      StoreKey',
    '- L203  interface UiState',
    '- L246  class     AppStore',
    '  - L282  fn        subscribeMany',
    '  - L299  fn        notify',
    '  - L740  fn        setFeature',
    '- L1290 fn        messagesOf',
  ].join('\n');
  const symbolDefs = [{ file: 'src/lib/api.ts', line: 1580, text: 'export function useLocalImage(src: string | null | undefined, cwd?: string | null): LocalImage | null {' }];
  const symbolRefs = [
    { file: 'src/lib/api.ts', line: 1620, text: 'return useLocalImage(src, cwd)?.url ?? null;' },
    { file: 'src/components/transcript/Markdown.tsx', line: 312, text: 'const local = useLocalImage(isWeb ? null : src, cwd);' },
  ];
  const subDiff = '--- a/src/lib/format.ts\n+++ b/src/lib/format.ts\n@@ -85,3 +85,3 @@\n export function formatDuration(ms: number): string {\n-  if (!Number.isFinite(ms) || ms < 0) return \'0s\';\n+  if (!Number.isFinite(ms) || ms <= 0) return \'0s\';\n   if (ms < 10_000) return `${trim1(ms / 1000)}s`;';
  const taskWaiting = tool('task', { description: 'Fix the flaky duration test', prompt: 'formatDuration(0) fails on CI; find out why and fix it.', agent: 'general' }, 'awaiting_permission', {
    title: 'Fix the flaky duration test',
    output: output('Read src/lib/format.ts and format.test.ts.\nThe test passes -0 on CI; proposing a one-line fix.'),
    started: now - 95_000,
  });
  const askWaiting = tool('ask_user', { question: 'Which package manager should the new script use?', options: ['npm', 'pnpm', 'bun'], allow_custom: true }, 'awaiting_permission', {
    title: 'Ask: "Which package manager should the new script use?"',
    started: now - 20_000,
  });
  const parts: Part[] = [
    tool('web_search', { query: 'electron realpath symlink unc network' }, 'completed', {
      title: 'electron realpath symlink unc network',
      output: output('Found 3 web search results for "electron realpath symlink unc network":\n\n1. [fs.realpath | Node.js](https://nodejs.org/api/fs.html#fsrealpathpath-options-callback)', {
        query: 'electron realpath symlink unc network',
        count: 3,
        results: [
          { title: 'File system | Node.js v24 Documentation', url: 'https://nodejs.org/api/fs.html#fspromisesrealpathpath-options', snippet: 'Determines the actual location of path using the same semantics as the fs.realpath.native() function.' },
          { title: 'Security | Electron', url: 'https://www.electronjs.org/docs/latest/tutorial/security', snippet: 'Do not enable Node.js integration for remote content. Validate the sender of all IPC messages.' },
          { title: 'Internal wiki page (not a web link)', url: 'file:///C:/notes/symlinks.html', snippet: 'Shown as plain text: only http(s) results open in the browser.' },
        ],
      }),
      started: at(1),
      ended: at(2.4),
    }),
    tool('file_outline', { path: 'src/lib/store/store.ts' }, 'completed', {
      title: 'src/lib/store/store.ts',
      output: output(outlineText, { path: 'src/lib/store/store.ts', total_lines: 1318, symbols_count: 7 }),
      started: at(3),
      ended: at(3.05),
    }),
    tool('find_symbol', { query: 'useLocalImage' }, 'completed', {
      title: 'useLocalImage',
      output: output(['Symbol search results for "useLocalImage":', '', '### Definitions', ...symbolDefs.map((d) => `- ${d.file}:${d.line}: ${d.text}`), '', '### References', ...symbolRefs.map((d) => `- ${d.file}:${d.line}: ${d.text}`)].join('\n'), {
        query: 'useLocalImage',
        definitions: symbolDefs,
        references: symbolRefs,
      }),
      started: at(4),
      ended: at(4.3),
    }),
    tool('git', { action: 'status' }, 'completed', {
      title: 'status',
      output: output('On branch master\nChanges not staged for commit:\n  modified:   apps/desktop/src/lib/api.ts\n  modified:   apps/desktop/electron/native.ts', { action: 'status', path: null }),
      started: at(5),
      ended: at(5.1),
    }),
    tool('ask_user', { question: 'Keep the 15 MB image cap?', options: ['Yes', 'Lower it to 5 MB'] }, 'completed', {
      title: 'Ask: "Keep the 15 MB image cap?"',
      output: output('The user chose: "Yes"', { question: 'Keep the 15 MB image cap?', answer: 'Yes', option: 'Yes' }),
      started: at(6),
      ended: at(14),
    }),
    tool('ask_user', { question: 'Rename the setting to "Reduce motion"?' }, 'denied', {
      title: 'Ask: "Rename the setting to \"Reduce motion\"?"',
      output: output('Permission denied by the user. The user said: The user declined to answer.', {}, { is_error: true }),
      started: at(15),
      ended: at(19),
    }),
    tool('task', { description: 'Find the image readers', prompt: 'List every place that reads image files from disk.', agent: 'explore' }, 'completed', {
      title: 'Find the image readers',
      output: output('Two readers:\n- electron/native.ts readImage (markdown images)\n- electron/attachments.ts uploadAttachment (dialog and drop)\nNeither follows symlinks to network paths after the fix.', { agent: 'explore', steps: 6, session_id: 'ses_01JMOCKSUBAGENT0000000001' }),
      started: at(20),
      ended: at(48),
    }),
    taskWaiting,
    askWaiting,
  ];
  const user = mkMessage(sid, firstSeq, 'user', [text('Now show the new tools.')], t - 5_000);
  const assistant = mkMessage(sid, firstSeq + 1, 'assistant', parts, t, { finish: null });
  const permissions: PermissionRequest[] = [
    {
      id: 'req_01JMOCKPERMSUBAGENT0000001',
      session_id: sid,
      message_id: assistant.id,
      call_id: taskWaiting.call_id,
      tool: 'edit',
      title: '[subagent: Fix the flaky duration test] Edit src/lib/format.ts',
      detail: subDiff,
      pattern: `${cwd}\\src\\lib\\format.ts`,
      created_at: now - 30_000,
    },
    {
      id: 'req_01JMOCKPERMASKUSER00000001',
      session_id: sid,
      message_id: assistant.id,
      call_id: askWaiting.call_id,
      tool: 'ask_user',
      title: 'Which package manager should the new script use?',
      detail: JSON.stringify({ question: 'Which package manager should the new script use?', options: ['npm', 'pnpm', 'bun'], allow_custom: true }),
      pattern: null,
      created_at: now - 20_000,
    },
  ];
  return { messages: [user, assistant], permissions };
}

// ---------------------------------------------------------------------------------------------
// agents (child sessions, docs/SUBAGENTS_PLAN.md): a parent that started two agents, one still
// running (with activity), one finished whose report reached the parent

/** `meta.agent` of a fixture agent (daemon-owned on a real daemon). */
export function agentMeta(kind: 'explore' | 'general', description: string, parentCallId: string | null, reportedSeq: number | null): Session['meta'] {
  return { agent: { kind, description, spawned_by: 'model', parent_call_id: parentCallId, depth: 1, reported_seq: reportedSeq } };
}

function agentBrief(kind: 'explore' | 'general', parentTitle: string, prompt: string): string {
  const job = kind === 'explore' ? 'Work with your tools, then end with a concise report' : 'Complete the task end to end and verify it, then end with a concise report';
  return `<agent_brief kind="${kind}" parent="${parentTitle}">\nYou are an \`${kind}\` agent started by another codado session. You have a fresh context: everything you need is below. ${job} (findings, exact paths and line numbers, what you changed and verified). Your final message is your report; the parent can also read your progress and may send you messages while you work.\n</agent_brief>\n\n${prompt}`;
}

const AGENT_PERM_REPORT = `Every tool call goes through one gate before it runs:

1. \`turn::recheck_call\` (crates/codado-daemon/src/turn.rs:1184) asks \`permissions::verdict\` with the session's mode and its allow rules.
2. \`ask_writes\` lets reads through and asks for \`edit\`, \`write\` and \`shell\`; \`read_only\` denies them; \`accept_edits\` asks only for \`shell\`.
3. A prompt becomes a \`permission_requested\` event; the answer comes back through \`respond_permission\`, and \`allow_always\` stores a rule (\`AllowRule\`) for the session.

Nothing changed; \`cargo test -p codado-daemon permissions::\` passes (14 tests).`;

function agentsFixture(now: number, cwd: string): MockSessionState[] {
  const parentTitle = 'Audit the permission prompts';
  const t0 = now - 30 * MIN;
  const started = now - 3.5 * MIN;
  const retriesDesc = 'Find where retries are configured';
  const permsDesc = 'Map the permission flow';
  const startedText = (id: string, desc: string, kind: string) =>
    `Started agent ${id} (\`${desc}\`, ${kind}). It runs on its own; its report reaches this session when it finishes. Use agent_read to check on it, agent_send to give it more instructions, agent_wait to wait for it, agent_stop to stop it.`;
  const taskRetries = tool('task', { description: retriesDesc, prompt: 'Find every place provider retries (count, backoff, 429 handling) are configured or hard-coded.', kind: 'explore' }, 'completed', {
    title: retriesDesc,
    output: output(startedText(S.agentRetries, retriesDesc, 'explore'), { agent_id: S.agentRetries, kind: 'explore', description: retriesDesc, background: true }),
    started: started,
    ended: started + 300,
  });
  const taskPerms = tool('task', { description: permsDesc, prompt: 'Map how each tool asks for permission before it runs, from the call to the answer.', kind: 'general' }, 'completed', {
    title: permsDesc,
    output: output(startedText(S.agentPermissions, permsDesc, 'general'), { agent_id: S.agentPermissions, kind: 'general', description: permsDesc, background: true }),
    started: started + 400,
    ended: started + 700,
  });
  const readRetries = tool('agent_read', { agent_id: S.agentRetries }, 'completed', {
    output: output(`${retriesDesc} (explore) · running · Search max_retries in crates/ · 186k tokens · $0.02 · 3m\n\nRead crates/codado-provider/src/retry.rs: \`RetryPolicy::default()\` (5 tries, 0.5 s → 8 s with jitter).\nSearching the profiles for overrides next.`, {
      agent_id: S.agentRetries,
      status: 'running',
      next: 4,
    }),
    started: now - 4.2 * MIN,
    ended: now - 4.2 * MIN + 40,
  });
  const parentMsgs: Message[] = [
    mkMessage(S.agentsParent, 0, 'user', [text('Before we change the permission prompts: find where provider retries are configured, and map how each tool asks for permission. Use agents so we can keep talking.')], t0),
    mkMessage(
      S.agentsParent,
      1,
      'assistant',
      [
        reasoning('Two independent questions: a read-only search for the retry settings, and a walk through the permission code. Two agents, then summarize.', 2_400),
        text('I will split this between two agents: an explore agent for the retry settings and a general agent that maps the permission flow.'),
        taskRetries,
        taskPerms,
        text('Both are working on their own. Their reports come back here; ask me anything meanwhile.'),
      ],
      started - 4_000,
      { usage: { input_tokens: 38_000, output_tokens: 620, reasoning_tokens: 140, cache_read_tokens: 30_000, cache_miss_tokens: 8_000, cost_usd: 0.011 } },
    ),
    mkMessage(
      S.agentsParent,
      2,
      'user',
      [text(`Agent \`${permsDesc}\` finished (general · $0.05 · 2m 10s).\n\n${AGENT_PERM_REPORT}\n\nUse agent_read ${S.agentPermissions} for the full transcript.`)],
      now - 4.5 * MIN,
      { origin: `subagent:${S.agentPermissions}` },
    ),
    mkMessage(
      S.agentsParent,
      3,
      'assistant',
      [
        readRetries,
        text('The permission map is in: every call passes `turn::recheck_call`, which asks `permissions::verdict` for the mode and the allow rules, and a prompt round-trips as `permission_requested` → `respond_permission`. The retry search is still running; so far the defaults live in `RetryPolicy::default()` (5 tries, 0.5 s → 8 s).'),
      ],
      now - 4.3 * MIN,
      { usage: { input_tokens: 52_000, output_tokens: 410, reasoning_tokens: 0, cache_read_tokens: 47_000, cache_miss_tokens: 5_000, cost_usd: 0.009 } },
    ),
  ];
  const parent = mkSession(
    {
      id: S.agentsParent,
      title: parentTitle,
      cwd,
      status: 'idle',
      created_at: t0,
      updated_at: now - 4 * MIN,
      usage: usageTotals({ input_tokens: 290_000, output_tokens: 3_100, reasoning_tokens: 600, cache_read_tokens: 250_000, cache_miss_tokens: 40_000, cost_usd: 0.04, last_context_tokens: 58_000, requests: 7 }),
    },
    now,
  );

  const retriesMsgs: Message[] = [
    mkMessage(S.agentRetries, 0, 'user', [text(agentBrief('explore', parentTitle, 'Find every place provider retries (count, backoff, 429 handling) are configured or hard-coded.'))], started + 300, { origin: `session:${S.agentsParent}` }),
    mkMessage(
      S.agentRetries,
      1,
      'assistant',
      [
        reasoning('Start with the provider crate: a retry policy type, then the profiles and config for overrides.', 1_800),
        tool('grep', { pattern: 'RetryPolicy', path: 'crates/' }, 'completed', {
          title: 'RetryPolicy in crates/',
          output: output('crates/codado-provider/src/retry.rs:12:pub struct RetryPolicy {\ncrates/codado-provider/src/retry.rs:31:impl Default for RetryPolicy {\ncrates/codado-provider/src/client.rs:88:    retry: RetryPolicy,', { files: 2, matches: 3, shown: 3 }),
          started: started + 5_000,
          ended: started + 5_080,
        }),
        tool('read', { path: 'crates/codado-provider/src/retry.rs' }, 'completed', {
          title: 'crates/codado-provider/src/retry.rs',
          output: output(numbered(['pub struct RetryPolicy {', '    pub max_retries: u32,', '    pub base: Duration,', '    pub cap: Duration,', '}']), { start_line: 1, end_line: 64, total_lines: 64 }),
          started: started + 9_000,
          ended: started + 9_040,
        }),
        tool('grep', { pattern: 'max_retries', path: 'crates/' }, 'running', { title: 'max_retries in crates/', started: now - 12_000 }),
      ],
      started + 1_500,
      { finish: null },
    ),
  ];
  const retries = mkSession(
    {
      id: S.agentRetries,
      title: retriesDesc,
      cwd,
      status: 'running',
      permission_mode: 'read_only',
      parent_id: S.agentsParent,
      meta: agentMeta('explore', retriesDesc, taskRetries.call_id, null),
      created_at: started + 300,
      updated_at: now - 8_000,
      usage: usageTotals({ input_tokens: 183_600, output_tokens: 2_400, reasoning_tokens: 700, cache_read_tokens: 160_000, cache_miss_tokens: 23_600, cost_usd: 0.02, last_context_tokens: 31_000, requests: 6 }),
    },
    now,
  );

  const permsMsgs: Message[] = [
    mkMessage(S.agentPermissions, 0, 'user', [text(agentBrief('general', parentTitle, 'Map how each tool asks for permission before it runs, from the call to the answer.'))], started + 700, { origin: `session:${S.agentsParent}` }),
    mkMessage(
      S.agentPermissions,
      1,
      'assistant',
      [
        reasoning('Follow a tool call from the turn loop to the permission check and the prompt round trip.', 2_200),
        tool('find_symbol', { query: 'recheck_call' }, 'completed', {
          title: 'recheck_call',
          output: output('Symbol search results for "recheck_call":\n\n### Definitions\n- crates/codado-daemon/src/turn.rs:1184: pub(crate) fn recheck_call(', { query: 'recheck_call', definitions: [{ file: 'crates/codado-daemon/src/turn.rs', line: 1184, text: 'pub(crate) fn recheck_call(' }], references: [] }),
          started: started + 6_000,
          ended: started + 6_300,
        }),
        tool('read', { path: 'crates/codado-daemon/src/permissions.rs' }, 'completed', {
          title: 'crates/codado-daemon/src/permissions.rs',
          output: output(numbered(['pub enum Verdict {', '    Allow,', '    Ask,', '    Deny,', '}']), { start_line: 1, end_line: 220, total_lines: 220 }),
          started: started + 10_000,
          ended: started + 10_060,
        }),
        tool('shell', { command: 'cargo test -p codado-daemon permissions::' }, 'completed', {
          title: 'cargo test -p codado-daemon permissions::',
          output: output('running 14 tests\n..............\ntest result: ok. 14 passed; 0 failed; 0 ignored', { exit_code: 0, duration_ms: 6_100 }),
          started: started + 40_000,
          ended: started + 46_100,
        }),
      ],
      started + 2_000,
      { finish: 'tool_calls' },
    ),
    mkMessage(S.agentPermissions, 2, 'assistant', [text(AGENT_PERM_REPORT)], started + 120_000, {
      usage: { input_tokens: 64_000, output_tokens: 900, reasoning_tokens: 200, cache_read_tokens: 58_000, cache_miss_tokens: 6_000, cost_usd: 0.012 },
    }),
  ];
  const perms = mkSession(
    {
      id: S.agentPermissions,
      title: permsDesc,
      cwd,
      status: 'idle',
      parent_id: S.agentsParent,
      meta: agentMeta('general', permsDesc, taskPerms.call_id, 2),
      created_at: started + 700,
      updated_at: started + 130_700,
      usage: usageTotals({ input_tokens: 262_000, output_tokens: 4_100, reasoning_tokens: 900, cache_read_tokens: 236_000, cache_miss_tokens: 26_000, cost_usd: 0.05, last_context_tokens: 64_000, requests: 9 }),
    },
    now,
  );
  return [
    { session: parent, messages: parentMsgs, permissions: [] },
    { session: retries, messages: retriesMsgs, permissions: [] },
    { session: perms, messages: permsMsgs, permissions: [] },
  ];
}

// ---------------------------------------------------------------------------------------------
// short transcripts for the other sessions

function shortTranscript(sid: SessionId, now: number, at: number, q: string, a: string, extra: Partial<Message> = {}): Message[] {
  return [
    mkMessage(sid, 0, 'user', [text(q)], at - 60_000),
    mkMessage(sid, 1, 'assistant', [reasoning('Look at the relevant files first.', 2_000), text(a)], at, {
      usage: { input_tokens: 80_000, output_tokens: 900, reasoning_tokens: 200, cache_read_tokens: 70_000, cache_miss_tokens: 10_000, cost_usd: null },
      ...extra,
    }),
  ];
}

function longTranscript(sid: SessionId, now: number, count: number): Message[] {
  const out: Message[] = [];
  let t = now - count * 30_000;
  for (let i = 0; i < count; i += 2) {
    out.push(mkMessage(sid, i, 'user', [text(`Step ${i / 2 + 1}: continue with the next item in the plan.`)], t));
    t += 10_000;
    const parts: Part[] = [reasoning(`Working on step ${i / 2 + 1}. Check the previous output and decide the next edit.`, 1_500)];
    if (i % 6 === 0) parts.push(tool('read', { path: `src/module_${i}.rs` }, 'completed', { title: `src/module_${i}.rs`, output: output(numbered(['fn main() {}']), { start_line: 1, end_line: 40, total_lines: 40 }), started: t, ended: t + 30 }));
    if (i % 10 === 0) parts.push(tool('shell', { command: 'cargo check' }, 'completed', { title: 'cargo check', output: output('    Checking codado v0.4.2\n    Finished in 1.2s', { exit_code: 0, duration_ms: 1_200 }), started: t, ended: t + 1_200 }));
    parts.push(text(i % 4 === 0 ? `Done with step ${i / 2 + 1}. The change compiles and the tests for this module pass.\n\n- updated \`module_${i}\`\n- no API changes` : `Step ${i / 2 + 1} finished.`));
    out.push(mkMessage(sid, i + 1, 'assistant', parts, t));
    t += 20_000;
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// world

function withoutKeys(c: ConfigView): ConfigView {
  return { ...c, providers: Object.fromEntries(Object.entries(c.providers).map(([id, p]) => [id, { ...p, has_api_key: false, api_key_hint: null }])) };
}

export function buildWorld(scenario: Scenario = 'main', now: number = Date.now()): MockWorld {
  const models = mockModels();
  const sessions = new Map<SessionId, MockSessionState>();
  const add = (session: Session, messages: Message[] = [], permissions: PermissionRequest[] = []) => {
    session.message_count = messages.length;
    sessions.set(session.id, { session, messages, permissions });
  };

  if (scenario !== 'fresh') {
    const live = scenario === 'main' || scenario === 'long' || scenario === 'permission' || scenario === 'quick';
    const queued: QueuedMessage[] = [
      { id: 'msg_01JMOCKQUEUED00000000000001', text: 'Then update docs/DESKTOP.md with the new latency numbers.', attachments: [], delivery: 'queue', origin: 'user', created_at: now - 40_000 },
    ];
    if (scenario === 'quick') queued[0]!.quick_reply = "Will do, once the search is fast: I'll take the numbers from the last bench run.";
    const s1 = mkSession(
      {
        id: S.mention,
        title: 'Fast @-mention file search',
        cwd: PROJECTS.codado,
        status: scenario === 'idle' || scenario === 'empty' || scenario === 'states' ? 'idle' : 'running',
        updated_at: now - 5_000,
        created_at: now - 3 * HOUR,
        usage: usageTotals({ input_tokens: 9_412_000, output_tokens: 41_200, reasoning_tokens: 12_400, cache_read_tokens: 9_020_000, cache_miss_tokens: 392_000, cost_usd: 0.17, last_context_tokens: 412_318, requests: 38 }),
        queued: live ? queued : [],
        todos: s1Todos(),
      },
      now,
    );
    const s1Msgs = scenario === 'long' ? [...longTranscript(S.mention, now - HOUR, 5_000), ...s1Messages(S.mention, now, true).map((m, i) => ({ ...m, seq: 5_000 + i }))] : s1Messages(S.mention, now, live);
    if (scenario === 'quick') {
      // Sent during the turn, answered at once, then read by the step that is running.
      const last = s1Msgs.pop()!;
      const asked = mkMessage(S.mention, last.seq, 'user', [text('Does this also work in folders that are not a git repository?'), { type: 'quick_reply', text: "Not yet: right now I only build the index for git repositories. I'll add plain folders next, with the same limits as `list_files`." }], now - 30_000);
      s1Msgs.push(asked, { ...last, seq: last.seq + 1 });
    }
    const s1Perms: PermissionRequest[] = [];
    if (scenario === 'permission') {
      const last = s1Msgs[s1Msgs.length - 1]!;
      const call = tool('shell', { command: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s', timeout_ms: 120_000 }, 'awaiting_permission', {
        title: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
      });
      last.parts = [...last.parts.slice(0, -1), call];
      s1.status = 'awaiting_permission';
      s1Perms.push({
        id: 'req_01JMOCKPERM00000000000000S1',
        session_id: S.mention,
        message_id: last.id,
        call_id: call.call_id,
        tool: 'shell',
        title: 'Run: cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
        detail: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
        pattern: 'cargo run -p codado-bench *',
        created_at: now - 38_000,
      });
    }
    add(s1, s1Msgs, s1Perms);

    add(
      mkSession(
        { id: S.compaction, title: 'Prefix-cache aware compaction', cwd: PROJECTS.codado, status: 'running', updated_at: now - 2 * MIN, usage: usageTotals({ cost_usd: 0.42, last_context_tokens: 211_000, requests: 61 }) },
        now,
      ),
      shortTranscript(S.compaction, now, now - 2 * MIN, 'Make compaction keep the cached prefix intact.', 'Benchmarking the current compaction first.', { finish: null }),
    );

    const s3 = mkSession({ id: S.retry, title: 'Retry backoff for 429s', cwd: PROJECTS.codado, status: 'awaiting_permission', updated_at: now - 2 * MIN, usage: usageTotals({ cost_usd: 0.09, last_context_tokens: 96_000, requests: 12 }) }, now);
    const s3Msgs = shortTranscript(S.retry, now, now - 2 * MIN, 'Add exponential backoff with jitter for provider 429s and prove it with the bench.', 'The backoff is in place. I want to run the live bench to see it under load.', { finish: null });
    const s3Call = tool('shell', { command: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s' }, 'awaiting_permission', {
      title: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
    });
    s3Msgs[1]!.parts.push(s3Call);
    add(s3, s3Msgs, [
      {
        id: 'req_01JMOCKPERM00000000000000S3',
        session_id: S.retry,
        message_id: s3Msgs[1]!.id,
        call_id: s3Call.call_id,
        tool: 'shell',
        title: 'Run: cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
        detail: 'cargo run -p codado-bench --release -- live --provider deepseek --sessions 20 --duration 60s',
        pattern: 'cargo run -p codado-bench *',
        created_at: now - 2 * MIN,
      },
    ]);

    add(
      mkSession({ id: S.fts, title: 'FTS5 search over transcripts', cwd: PROJECTS.codado, status: 'idle', updated_at: now - 41 * MIN, usage: usageTotals({ cost_usd: 1.12, last_context_tokens: 310_000, requests: 88 }) }, now),
      shortTranscript(S.fts, now, now - 41 * MIN, 'Index titles and text parts with SQLite FTS5.', 'Done: a `parts_fts` virtual table, triggers on upsert, a back-fill migration, and `search_sessions` with snippets. 6 files changed.'),
    );
    add(
      mkSession({ id: S.windowState, title: 'Tauri window-state persistence', cwd: PROJECTS.codado, status: 'idle', updated_at: now - 2 * HOUR, usage: usageTotals({ cost_usd: 0.31, last_context_tokens: 120_000, requests: 20 }) }, now),
      shortTranscript(S.windowState, now, now - 2 * HOUR, 'Persist window size and position.', 'Window bounds are saved on move/resize (debounced) and restored on launch, clamped to the visible displays.'),
    );
    for (const st of agentsFixture(now, PROJECTS.codado)) add(st.session, st.messages, st.permissions);
    {
      const msgs = galleryMessages(S.gallery, now, PROJECTS.codado);
      // The newer tools and their prompts only where the gallery is the subject (scenario `states`).
      const extra = scenario === 'states' ? galleryNewTools(S.gallery, now, PROJECTS.codado, msgs.length) : null;
      add(
        mkSession(
          { id: S.gallery, title: 'Tool card states (fixture)', cwd: PROJECTS.codado, status: extra ? 'awaiting_permission' : 'idle', updated_at: now - 3 * HOUR, model: 'glm/glm-5.3', effort: 'high', usage: usageTotals({ cost_usd: 0.04, last_context_tokens: 52_000, requests: 3 }) },
          now,
        ),
        extra ? [...msgs, ...extra.messages] : msgs,
        extra?.permissions ?? [],
      );
    }

    add(
      mkSession({ id: S.passkeys, title: 'Migrate auth to passkeys', cwd: PROJECTS.tidepool, status: 'error', updated_at: now - HOUR, model: 'openrouter/z-ai/glm-5.3', usage: usageTotals({ cost_usd: 0.66, last_context_tokens: 180_000, requests: 40 }) }, now),
      shortTranscript(S.passkeys, now, now - HOUR, 'Replace password login with WebAuthn passkeys.', 'Registering the credential endpoints next.', { finish: 'error', error: 'Provider 429 · retries exhausted' }),
    );
    add(
      mkSession({ id: S.checkout, title: 'Flaky checkout.spec on WebKit', cwd: PROJECTS.tidepool, status: 'running', updated_at: now - 5 * HOUR, model: 'glm/glm-5.3', usage: usageTotals({ cost_usd: 0.58, last_context_tokens: 140_000, requests: 33 }) }, now),
      shortTranscript(S.checkout, now, now - 6 * MIN, 'checkout.spec fails 1 in 5 on WebKit. Find out why.', 'Re-running with tracing on to catch the race.', { finish: null }),
    );
    add(
      mkSession({ id: S.darkAudit, title: 'Dark-mode token audit', cwd: PROJECTS.tidepool, status: 'idle', updated_at: now - DAY - 2 * HOUR, usage: usageTotals({ cost_usd: 0.38, last_context_tokens: 90_000, requests: 14 }) }, now),
      shortTranscript(S.darkAudit, now, now - DAY - 2 * HOUR, 'Audit dark-mode tokens for contrast.', 'Three tokens were below 4.5:1; fixed in `tokens.css`. 3 files changed.'),
    );

    add(
      mkSession({ id: S.reconcile, title: 'Nightly reconcile job OOM', cwd: PROJECTS.ledger, status: 'running', updated_at: now - 20_000, created_at: now - 8 * HOUR, usage: usageTotals({ cost_usd: 3.9, last_context_tokens: 702_000, requests: 214 }) }, now),
      shortTranscript(S.reconcile, now, now - 20_000, 'The nightly reconcile job gets OOM-killed. Fix it.', 'Streaming the ledger in batches of 10k rows now; re-running the job on the staging snapshot.', { finish: null }),
    );
    add(
      mkSession({ id: S.sqlx, title: 'Bump sqlx to 0.9', cwd: PROJECTS.ledger, status: 'interrupted', updated_at: now - 4 * DAY, usage: usageTotals({ cost_usd: 0.22, last_context_tokens: 70_000, requests: 9 }) }, now),
      shortTranscript(S.sqlx, now, now - 4 * DAY, 'Upgrade sqlx to 0.9 and fix the breakage.', 'Migrating the query macros.', { finish: 'aborted' }),
    );
    add(
      mkSession({ id: S.idempotency, title: 'Add idempotency keys to payouts', cwd: PROJECTS.ledger, status: 'idle', updated_at: now - 8 * DAY, usage: usageTotals({ cost_usd: 0.74, last_context_tokens: 150_000, requests: 31 }) }, now),
      shortTranscript(S.idempotency, now, now - 8 * DAY, 'Make payout creation idempotent.', 'Added an `idempotency_key` column with a unique index and a 24 h replay window.'),
    );
  }

  // attachments (lazy PNGs)
  const attachments = new Map<string, MockAttachment>();
  const png = (id: string, name: string, w: number, h: number, seed: number) =>
    attachments.set(id, {
      meta: { id, name, mime: 'image/png', size: 0, sha256: '', kind: { type: 'image', width: w, height: h }, source_path: null },
      bytes: (() => {
        let cached: Uint8Array | null = null;
        return () => (cached ??= fakeScreenshot(Math.round(w / 2), Math.round(h / 2), seed));
      })(),
    });
  png('att_01JMOCKIMAGE000000000000001', 'mention-lag.png', 1280, 720, 7);
  png('att_01JMOCKIMAGE000000000000002', 'main-dark.png', 1440, 900, 3);
  attachments.set('att_01JMOCKFILE0000000000000001', {
    meta: { id: 'att_01JMOCKFILE0000000000000001', name: 'list-files-trace.json', mime: 'application/json', size: 1_887_437, sha256: '', kind: { type: 'text' }, source_path: null },
    bytes: () => new TextEncoder().encode('{"traceEvents":[]}'),
  });

  const codadoFiles = [
    'Cargo.toml',
    'Cargo.lock',
    'README.md',
    'docs/DESKTOP.md',
    'docs/ARCHITECTURE.md',
    'docs/design/DESIGN.md',
    'docs/design/tokens.css',
    'crates/codado-core/src/model.rs',
    'crates/codado-core/src/protocol.rs',
    'crates/codado-core/src/state.rs',
    'crates/codado-daemon/Cargo.toml',
    'crates/codado-daemon/src/files.rs',
    'crates/codado-daemon/src/server.rs',
    'crates/codado-daemon/src/hub.rs',
    'crates/codado-daemon/src/turn.rs',
    'crates/codado-tools/src/shell.rs',
    'crates/codado-tools/src/edit.rs',
    'crates/codado-tui/src/app.rs',
    'apps/desktop/package.json',
    'apps/desktop/src/App.tsx',
    'apps/desktop/src/main.tsx',
    'apps/desktop/src/lib/api.ts',
    'apps/desktop/src/lib/bridge.ts',
    'apps/desktop/src/components/composer/Composer.tsx',
    'apps/desktop/src/components/composer/MentionPopover.tsx',
    'apps/desktop/src/components/transcript/Transcript.tsx',
    'apps/desktop/e2e/mention.spec.ts',
  ].map((path, i) => ({ path, is_dir: false, size: 800 + i * 431 }));

  const world: MockWorld = {
    now,
    sessions,
    models,
    config: scenario === 'fresh' ? withoutKeys(mockConfig(models)) : mockConfig(models),
    // The first start: no provider has a key yet.
    providers: scenario === 'fresh' ? mockProviders(now).map((p) => ({ ...p, has_api_key: false, connected: null, latency_ms: null, rate_limited_until: null, last_error: null })) : mockProviders(now),
    jobs:
      scenario === 'fresh'
        ? []
        : [
            { job_id: 'job_01JMOCKJOB00000000000001', session_id: S.mention, command: 'pnpm --filter @codado/desktop dev', pid: 18432, started_at: now - 72 * MIN, status: 'running', exit_code: null, ended_at: null },
            { job_id: 'job_01JMOCKJOB00000000000002', session_id: S.reconcile, command: 'cargo run --bin reconcile -- --snapshot staging', pid: 9921, started_at: now - 40 * MIN, status: 'running', exit_code: null, ended_at: null },
          ],
    allowRules: new Map([
      [
        S.mention,
        [
          { id: 'rule_01JMOCK0000000000000001', tool: 'shell', pattern: 'cargo test *', created_at: now - 2 * HOUR },
          { id: 'rule_01JMOCK0000000000000002', tool: 'edit', pattern: 'crates/codado-daemon/**', created_at: now - HOUR },
        ],
      ],
    ]),
    workspaces: new Map([
      [PROJECTS.codado, { cwd: PROJECTS.codado, is_git: true, branch: 'perf/mention-index', dirty_count: 3, ahead: 1, behind: 0, remote_host: 'github.com', dirty_known: true, upstream: 'origin/perf/mention-index' }],
      [PROJECTS.tidepool, { cwd: PROJECTS.tidepool, is_git: true, branch: 'main', dirty_count: 0, ahead: 0, behind: 2, remote_host: 'github.com', dirty_known: true, upstream: 'origin/main' }],
      [PROJECTS.ledger, { cwd: PROJECTS.ledger, is_git: true, branch: 'fix/reconcile-oom', dirty_count: 1, ahead: 0, behind: 0, remote_host: null, dirty_known: true, upstream: null }],
    ]),
    files: new Map([[PROJECTS.codado, codadoFiles]]),
    attachments,
    usage: {
      total_usd: 11.86,
      by_provider: [
        { provider: 'deepseek', usd: 4.2, input_tokens: 31_000_000, output_tokens: 410_000, cache_read_tokens: 29_500_000 },
        { provider: 'glm', usd: 3.1, input_tokens: 4_100_000, output_tokens: 160_000, cache_read_tokens: 3_000_000 },
        { provider: 'openrouter', usd: 4.56, input_tokens: 6_000_000, output_tokens: 220_000, cache_read_tokens: 4_100_000 },
      ],
      by_day: [{ day: new Date(now).toISOString().slice(0, 10), usd: 11.86 }],
      sessions_finished: 4,
      sessions_failed: 1,
      estimated_usd: 0,
    },
    activeSessionId: scenario === 'empty' || scenario === 'fresh' ? null : scenario === 'states' ? S.gallery : S.mention,
    liveSessionId: scenario === 'main' || scenario === 'long' ? S.mention : null,
  };
  return world;
}
