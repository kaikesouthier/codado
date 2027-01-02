/**
 * MCP servers in the mock daemon: the commands of Settings › MCP over an in-memory list that
 * behaves like the daemon's (docs/MCP_PLAN.md). Secrets set here are kept apart and only their
 * last four characters are ever answered; a project server waits for approval before it "runs".
 */
import { ProtocolError } from '../protocol/schemas';
import type {
  AttachmentMeta,
  Command,
  CommandResults,
  Event,
  ListMcpServersResult,
  McpPromptInfo,
  McpResourceInfo,
  McpServerEdit,
  McpServerStatus,
  McpServerView,
  McpTemplateInfo,
  McpToolInfo,
  McpValueView,
} from '../protocol/types';
import { PROJECTS } from './fixtures';

type McpCommand = Extract<
  Command,
  { type: 'list_mcp_servers' | 'add_mcp_server' | 'update_mcp_server' | 'remove_mcp_server' | 'restart_mcp_server' | 'mcp_server_log' | 'trust_mcp_server' | 'mcp_sign_in' | 'mcp_sign_out' | 'list_mcp_context' | 'get_mcp_prompt' | 'read_mcp_resource' | 'complete_mcp_argument' }
>;

export function isMcpCommand(cmd: Command): cmd is McpCommand {
  return /^(list_mcp_servers|add_mcp_server|update_mcp_server|remove_mcp_server|restart_mcp_server|mcp_server_log|trust_mcp_server|mcp_sign_in|mcp_sign_out|list_mcp_context|get_mcp_prompt|read_mcp_resource|complete_mcp_argument)$/.test(cmd.type);
}

const clone = <T>(v: T): T => structuredClone(v);

function tool(server: string, name: string, description: string, readOnlyHint: boolean | null, over: Partial<McpToolInfo> = {}): McpToolInfo {
  return {
    name,
    qualified: `mcp__${server}__${name}`,
    title: null,
    description,
    read_only: false,
    disabled: false,
    hints: { read_only: readOnlyHint, destructive: readOnlyHint === false ? true : null, idempotent: null, open_world: true },
    ...over,
  };
}

function view(over: Partial<McpServerView>): McpServerView {
  return {
    command: null,
    args: [],
    cwd: null,
    url: null,
    transport: 'stdio',
    env: {},
    headers: {},
    enabled: true,
    startup_timeout_secs: 30,
    tool_timeout_secs: 300,
    read_only_tools: [],
    disabled_tools: [],
    variables: [],
    ...over,
  };
}

function status(over: Partial<McpServerStatus> & Pick<McpServerStatus, 'name' | 'config'>): McpServerStatus {
  return {
    scope: 'user',
    project: null,
    state: 'stopped',
    error: null,
    tools: [],
    resources: 0,
    prompts: 0,
    server_name: null,
    server_version: null,
    protocol_version: null,
    instructions: null,
    pid: null,
    started_at: null,
    restarts: 0,
    signed_in: null,
    fingerprint: null,
    ...over,
  };
}

/** The servers a new mock world starts with. */
export function seedMcpServers(now: number): McpServerStatus[] {
  return [
    status({
      name: 'github',
      state: 'ready',
      config: view({
        command: 'npx',
        args: ['-y', '@modelcontextprotocol/server-github'],
        env: { GITHUB_PERSONAL_ACCESS_TOKEN: { text: '${CODADO_MCP_GITHUB_GITHUB_PERSONAL_ACCESS_TOKEN}', secret: true, is_set: true, hint: '…9f2a' } },
        read_only_tools: ['get_*', 'list_*', 'search_*'],
      }),
      tools: [
        tool('github', 'list_issues', 'List issues in a GitHub repository.', true, { read_only: true }),
        tool('github', 'get_pull_request', 'Get the details of a pull request.', true, { read_only: true }),
        tool('github', 'search_code', 'Search code across GitHub repositories.', true, { read_only: true }),
        tool('github', 'create_issue', 'Create a new issue in a GitHub repository.', false),
        tool('github', 'merge_pull_request', 'Merge a pull request.', false),
      ],
      prompts: 2,
      server_name: 'github-mcp-server',
      server_version: '0.6.0',
      protocol_version: '2025-06-18',
      pid: 18_420,
      started_at: now - 42 * 60_000,
    }),
    status({
      name: 'linear',
      state: 'needs_auth',
      error: 'The server wants you to sign in.',
      config: view({ url: 'https://mcp.linear.app/mcp', transport: 'http' }),
      signed_in: false,
    }),
    status({
      name: 'docs',
      scope: 'project',
      project: PROJECTS.codado,
      state: 'pending',
      config: view({
        command: 'node',
        args: ['tools/docs-mcp.js', '--stdio'],
        env: { DOCS_ROOT: { text: './docs', secret: false, is_set: true, hint: null }, DOCS_TOKEN: { text: '${DOCS_TOKEN}', secret: false, is_set: true, hint: null } },
        variables: ['DOCS_TOKEN'],
      }),
      fingerprint: 'mock-docs-entry-1',
    }),
  ];
}

/** What the mock's `github` offers the composer. */
const PROMPTS: McpPromptInfo[] = [
  {
    server: 'github',
    name: 'review_pr',
    title: 'Review a pull request',
    description: 'Reads the changes and looks for problems.',
    arguments: [
      { name: 'number', title: null, description: 'The number of the pull request.', required: true },
      { name: 'focus', title: null, description: 'What to look at first, for example security.', required: false },
    ],
    completes: true,
  },
  { server: 'github', name: 'triage', title: null, description: 'Sorts the open issues by what matters most.', arguments: [], completes: true },
];
const RESOURCES: McpResourceInfo[] = [
  { server: 'github', uri: 'repo://codado/README.md', name: 'README.md', title: null, description: 'The readme of this repository', mime: 'text/markdown', size: 6_240 },
  { server: 'github', uri: 'repo://codado/releases', name: 'Releases', title: null, description: 'Every release with its notes', mime: 'application/json', size: null },
];
const TEMPLATES: McpTemplateInfo[] = [
  { server: 'github', uri_template: 'issue://codado/{number}', name: 'Issue', title: null, description: 'One issue with its comments', mime: 'text/markdown', completes: true },
];

const sameDir = (a: string, b: string) => a.replace(/[\\/]+$/, '').toLowerCase() === b.replace(/[\\/]+$/, '').toLowerCase();

export class MockMcp {
  private servers: McpServerStatus[];
  /** Secret values by server and entry: never answered, only their hints. */
  private readonly secrets = new Map<string, string>();
  private readonly logs = new Map<string, string[]>();

  constructor(
    private readonly emit: (ev: Event) => void,
    now: number,
    /** Keeps an attachment of the mock world. */
    private readonly store: (name: string, mime: string, text: string, source: string) => AttachmentMeta,
  ) {
    this.servers = seedMcpServers(now);
    this.logs.set('github', ['[codado] starting npx -y @modelcontextprotocol/server-github', 'GitHub MCP Server running on stdio']);
  }

  private find(name: string, project: string | null | undefined): McpServerStatus {
    const s = this.servers.find((x) => x.name === name && (project ? x.project !== null && sameDir(x.project, project) : x.project === null));
    if (!s) throw new ProtocolError({ code: project ? 'invalid' : 'not_found', message: `there is no MCP server \`${name}\`` });
    return s;
  }

  private changed(s: McpServerStatus): McpServerStatus {
    // A project server of the same name as a user server is shadowed.
    for (const p of this.servers) {
      if (p.scope !== 'project') continue;
      const shadow = this.servers.some((u) => u.scope === 'user' && u.name === p.name);
      if (shadow && p.state !== 'shadowed') p.state = 'shadowed';
    }
    this.emit({ type: 'mcp_status', server: clone(s) });
    return clone(s);
  }

  private values(server: string, current: Record<string, McpValueView>, edit: McpServerEdit['env'], header: boolean): Record<string, McpValueView> {
    const out: Record<string, McpValueView> = {};
    for (const [k, e] of Object.entries(edit ?? {})) {
      if (header ? !/^[A-Za-z0-9!#$%&'*+\-.^_`|~]+$/.test(k) : !/^[A-Za-z_][A-Za-z0-9_]*$/.test(k)) {
        throw new ProtocolError({ code: 'invalid', message: `\`${k}\` is not a ${header ? 'header' : 'variable'} name` });
      }
      if (e.value === undefined || e.value === null) {
        const cur = current[k];
        if (!cur) throw new ProtocolError({ code: 'invalid', message: `\`${k}\` has no value yet` });
        out[k] = cur;
      } else if (e.secret) {
        const v = `CODADO_MCP_${server.toUpperCase().replace(/[^A-Z0-9]/g, '_')}_${header ? 'H_' : ''}${k.toUpperCase().replace(/[^A-Z0-9]/g, '_')}`;
        this.secrets.set(v, e.value);
        out[k] = { text: `\${${v}}`, secret: true, is_set: e.value.length > 0, hint: e.value.length >= 8 ? `…${e.value.slice(-4)}` : null };
      } else {
        out[k] = { text: e.value, secret: false, is_set: e.value.length > 0, hint: null };
      }
    }
    return out;
  }

  private apply(name: string, base: McpServerView, e: McpServerEdit): McpServerView {
    const t = (v: string | null | undefined, cur: string | null) => (v === undefined || v === null ? cur : v.trim() || null);
    const next: McpServerView = {
      ...base,
      command: t(e.command, base.command),
      args: e.args ?? base.args,
      cwd: t(e.cwd, base.cwd),
      url: t(e.url, base.url),
      transport: e.transport ?? base.transport,
      env: e.env ? this.values(name, base.env, e.env, false) : base.env,
      headers: e.headers ? this.values(name, base.headers, e.headers, true) : base.headers,
      enabled: e.enabled ?? base.enabled,
      startup_timeout_secs: e.startup_timeout_secs ?? base.startup_timeout_secs,
      tool_timeout_secs: e.tool_timeout_secs ?? base.tool_timeout_secs,
      read_only_tools: e.read_only_tools ?? base.read_only_tools,
      disabled_tools: e.disabled_tools ?? base.disabled_tools,
    };
    if (next.command && next.url) throw new ProtocolError({ code: 'invalid', message: 'a server has either a `command` (stdio) or a `url` (remote), not both' });
    if (!next.command && !next.url) throw new ProtocolError({ code: 'invalid', message: 'a server needs a `command` (stdio) or a `url` (remote)' });
    if (next.url && !/^https?:\/\//.test(next.url)) throw new ProtocolError({ code: 'invalid', message: 'url: only http and https addresses' });
    if (next.command) next.transport = 'stdio';
    else if (next.transport === 'stdio') next.transport = 'http';
    return next;
  }

  /** Marks tools as the user's lists say. */
  private marked(s: McpServerStatus): McpServerStatus {
    const match = (ps: readonly string[], n: string) => ps.some((p) => new RegExp(`^${p.split('*').map((x) => x.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*')}$`).test(n));
    s.tools = s.tools.map((t) => ({ ...t, read_only: match(s.config.read_only_tools, t.name), disabled: match(s.config.disabled_tools, t.name) }));
    return s;
  }

  private start(s: McpServerStatus): void {
    if (!s.config.enabled) {
      s.state = 'disabled';
      s.pid = null;
      return;
    }
    if (s.config.url && !s.signed_in && s.signed_in !== null) {
      s.state = 'needs_auth';
      return;
    }
    s.state = 'ready';
    s.error = null;
    s.pid = s.config.command ? 20_000 + Math.floor(Math.random() * 9_000) : null;
    s.started_at = Date.now();
    if (!s.tools.length) s.tools = [tool(s.name, 'echo', 'Returns the text it is given.', true)];
    this.marked(s);
    const log = this.logs.get(s.name) ?? [];
    log.push(`[codado] starting ${s.config.command ?? s.config.url}`);
    this.logs.set(s.name, log.slice(-1000));
  }

  handle(cmd: McpCommand): CommandResults[McpCommand['type']] {
    // The daemon refuses a frame that lacks a field (serde): so does the mock.
    const need = (...fields: string[]) => {
      for (const f of fields) {
        if (typeof (cmd as unknown as Record<string, unknown>)[f] !== (f === 'server' && /_mcp_server$/.test(cmd.type) ? 'object' : 'string')) throw new ProtocolError({ code: 'bad_request', message: `missing field \`${f}\`` });
      }
    };
    if (cmd.type === 'add_mcp_server' || cmd.type === 'update_mcp_server') need('name', 'server');
    else if (cmd.type === 'trust_mcp_server') need('project', 'name');
    else if (cmd.type === 'get_mcp_prompt') need('server', 'name');
    else if (cmd.type === 'read_mcp_resource') need('server', 'uri');
    else if (cmd.type === 'complete_mcp_argument') need('server', 'argument', 'value');
    else if (/^mcp_|_mcp_server$/.test(cmd.type)) need('name');
    const github = () => this.servers.find((s) => s.name === 'github' && s.state === 'ready');
    switch (cmd.type) {
      case 'list_mcp_context':
        return clone(github() ? { prompts: PROMPTS, resources: RESOURCES, templates: TEMPLATES, starting: [] } : { prompts: [], resources: [], templates: [], starting: [] });
      case 'get_mcp_prompt': {
        const p = github() && PROMPTS.find((x) => x.server === cmd.server && x.name === cmd.name);
        if (!p) throw new ProtocolError({ code: 'invalid', message: `There is no MCP server ${cmd.server} here.` });
        const number = cmd.arguments?.number;
        if (number === '404') throw new ProtocolError({ code: 'invalid', message: 'github could not fill in review_pr: there is no pull request 404' });
        const text =
          p.name === 'triage'
            ? 'List the open issues of this repository and sort them by what matters most.'
            : `Review pull request ${number}.${cmd.arguments?.focus ? ` Look at ${cmd.arguments.focus} first.` : ''}\n\nRead every changed file, then list the problems you find, the worst first.`;
        return { text, attachments: [], notes: [] };
      }
      case 'read_mcp_resource': {
        if (cmd.uri.endsWith('/404')) throw new ProtocolError({ code: 'invalid', message: `${cmd.server} could not read 404: not found` });
        const name = RESOURCES.find((r) => r.uri === cmd.uri)?.name ?? cmd.uri.split('/').pop()!;
        const text = `# ${name}\n\nFrom ${cmd.uri}.\n`;
        return { attachments: [this.store(name, cmd.uri.endsWith('releases') ? 'application/json' : 'text/markdown', text, `mcp-resource:${cmd.server}:${cmd.uri}`)], notes: [] };
      }
      case 'complete_mcp_argument':
        return { values: cmd.argument === 'number' ? ['128', '131', '140'].filter((v) => v.startsWith(cmd.value)) : [] };
      case 'list_mcp_servers': {
        const cwd = cmd.cwd ?? null;
        const servers = this.servers.filter((s) => s.scope === 'user' || (cwd !== null && s.project !== null && sameDir(s.project, cwd)));
        return { servers: clone(servers), tool_search: 'auto' } satisfies ListMcpServersResult;
      }
      case 'add_mcp_server': {
        if (!/^[A-Za-z0-9_-]{1,32}$/.test(cmd.name) || cmd.name.includes('__') || /^_|_$/.test(cmd.name)) {
          throw new ProtocolError({ code: 'invalid', message: 'server names are 1 to 32 characters of a-z, A-Z, 0-9, - and _ (no __, no _ at either end)' });
        }
        if (this.servers.some((s) => s.scope === 'user' && s.name === cmd.name)) throw new ProtocolError({ code: 'invalid', message: `there is already an MCP server \`${cmd.name}\`` });
        const config = this.apply(cmd.name, view({ transport: cmd.server.url ? 'http' : 'stdio' }), cmd.server);
        const s = status({ name: cmd.name, config, signed_in: config.url ? true : null });
        this.start(s);
        this.servers.push(s);
        return { server: this.changed(s) };
      }
      case 'update_mcp_server': {
        const s = this.find(cmd.name, null);
        s.config = this.apply(cmd.name, s.config, cmd.server);
        this.start(s);
        return { server: this.changed(s) };
      }
      case 'remove_mcp_server': {
        this.find(cmd.name, null);
        this.servers = this.servers.filter((s) => !(s.scope === 'user' && s.name === cmd.name));
        for (const p of this.servers) if (p.scope === 'project' && p.name === cmd.name && p.state === 'shadowed') p.state = 'pending';
        return {};
      }
      case 'restart_mcp_server': {
        const s = this.find(cmd.name, cmd.project);
        if (s.state === 'pending' || s.state === 'denied') throw new ProtocolError({ code: 'invalid', message: `approve the project server \`${s.name}\` first` });
        if (!s.config.enabled) throw new ProtocolError({ code: 'invalid', message: `the MCP server \`${s.name}\` is disabled` });
        s.restarts = 0;
        this.start(s);
        return { server: this.changed(s) };
      }
      case 'mcp_server_log':
        this.find(cmd.name, cmd.project);
        return { lines: [...(this.logs.get(cmd.name) ?? [])] };
      case 'trust_mcp_server': {
        const s = this.find(cmd.name, cmd.project);
        if (s.state === 'shadowed') throw new ProtocolError({ code: 'invalid', message: `a server of yours is also named \`${s.name}\`; yours is used instead` });
        // Like the daemon: a decision is about the entry the user saw.
        if (cmd.fingerprint ? cmd.fingerprint !== s.fingerprint : cmd.allow === true) {
          throw new ProtocolError({ code: 'invalid', message: `the entry of \`${s.name}\` in .mcp.json changed since it was shown; look at the new entry before deciding` });
        }
        if (cmd.allow === true) this.start(s);
        else {
          s.state = cmd.allow === false ? 'denied' : 'pending';
          s.pid = null;
        }
        return { server: this.changed(s) };
      }
      case 'mcp_sign_in': {
        const s = this.find(cmd.name, cmd.project);
        if (!s.config.url) throw new ProtocolError({ code: 'invalid', message: `\`${s.name}\` is not a remote server` });
        // The mock "browser" comes back at once.
        setTimeout(() => {
          s.signed_in = true;
          this.start(s);
          this.changed(s);
        }, 50);
        return { url: `${new URL(s.config.url).origin}/authorize?response_type=code&client_id=codado-mock` };
      }
      case 'mcp_sign_out': {
        const s = this.find(cmd.name, cmd.project);
        s.signed_in = s.config.url ? false : null;
        if (s.config.url) {
          s.state = 'needs_auth';
          s.pid = null;
        }
        this.changed(s);
        return {};
      }
    }
  }
}
