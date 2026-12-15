import { ChevronRight, FileText, KeyRound, LogIn, LogOut, MoreHorizontal, Pencil, Plus, RotateCw, ShieldCheck, ShieldX, Trash2, Undo2, Wrench, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react';
import { useActiveSessionId, useConnection, useServerEvents, useSession } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { displayPath } from '@/lib/format';
import {
  addMcpServer,
  fetchMcpServers,
  isRemote,
  joinArgs,
  looksSecret,
  mcpKey,
  mcpServerLog,
  mcpSignIn,
  mcpSignOut,
  mcpStateLabel,
  mcpTarget,
  patternList,
  removeMcpServer,
  restartMcpServer,
  rowsOf,
  rowsProblem,
  serverNameProblem,
  splitArgs,
  toggledPattern,
  trustMcpServer,
  updateMcpServer,
  valuesEdit,
  visibleText,
  withServer,
  type Tone,
  type ValueRow,
} from '@/lib/mcp';
import type { ListMcpServersResult, McpServerEdit, McpServerStatus, McpToolInfo, McpTransportKind } from '@/lib/protocol/types';
import { Button, ConfirmDialog, IconButton, Input, Menu, Modal, Segmented, Spinner, Switch, Tag, cx, type MenuItem } from '../common';
import { pushToast } from '../app/toastStore';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

const TOOL_SEARCH_HELP: Record<string, string> = {
  auto: 'When the tools of all servers would take more than a tenth of the context window, the model gets mcp_search instead and loads tools as it needs them.',
  on: 'The model always finds MCP tools with mcp_search and loads them as it needs them.',
  off: 'Every MCP tool is in every request.',
};

/**
 * Settings › MCP: the Model Context Protocol servers whose tools sessions can use. Your servers
 * live in config.toml (secret values in the daemon's .env, never shown again); a project's
 * `.mcp.json` servers never start before you approve them here (or with `/mcp trust` in the TUI).
 */
export function McpSection() {
  const connected = useConnection().status === 'connected';
  const activeSid = useActiveSessionId();
  const cwd = useSession(activeSid)?.cwd ?? null;
  /** undefined while unknown, null on a daemon without MCP. */
  const [result, setResult] = useState<ListMcpServersResult | null | undefined>(undefined);
  const refresh = useCallback(async () => {
    const r = await fetchMcpServers(cwd).catch(() => undefined);
    if (r !== undefined) setResult(r);
  }, [cwd]);
  useEffect(() => {
    if (connected) void refresh();
  }, [connected, refresh]);
  useServerEvents((ev) => {
    if (ev.type !== 'mcp_status') return;
    const s = ev.server;
    setResult((r) => {
      if (!r) return r;
      // Another project's server is not on this page.
      if (s.scope === 'project' && !r.servers.some((x) => mcpKey(x) === mcpKey(s))) return r;
      return { ...r, servers: withServer(r.servers, s) };
    });
  });
  const [adding, setAdding] = useState(false);
  const put = (s: McpServerStatus) => setResult((r) => (r ? { ...r, servers: withServer(r.servers, s) } : r));

  if (result === null) {
    return (
      <SettingsCard id="mcp">
        <p className="m-0 px-4 py-4 text-sm text-fg-3">This daemon has no MCP support yet. Update it to add MCP servers.</p>
      </SettingsCard>
    );
  }
  if (result === undefined) {
    return (
      <SettingsCard id="mcp">
        <p className="m-0 px-4 py-4 text-sm text-fg-3">Waiting for the daemon's server list…</p>
      </SettingsCard>
    );
  }
  const mine = result.servers.filter((s) => s.scope !== 'project');
  const project = result.servers.filter((s) => s.scope === 'project');
  return (
    <div className="grid gap-4">
      <SettingsCard
        id="mcp-servers"
        title="Your servers"
        description="In config.toml. Every session can use their tools; each tool asks before it runs unless the session is in Auto."
        action={
          <Button variant="secondary" icon={<Plus size={14} strokeWidth={1.75} />} onClick={() => setAdding(true)}>
            Add server
          </Button>
        }
      >
        <div id="settings-row-add-mcp-server" data-settings-row="add-mcp-server">
          {mine.length ? (
            mine.map((s) => <ServerRow key={mcpKey(s)} server={s} onChanged={put} onRemoved={refresh} />)
          ) : (
            <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">No servers yet. Add one to give your sessions its tools: GitHub, a database, a browser, your own.</p>
          )}
        </div>
        <SetRow row="mcp-tool-search" label="Tool search" help={`${TOOL_SEARCH_HELP[result.tool_search] ?? ''} Set [mcp] tool_search in config.toml to change it.`}>
          <Tag tone="outline">{result.tool_search === 'unknown' ? 'auto' : result.tool_search}</Tag>
        </SetRow>
      </SettingsCard>
      {cwd ? (
        <SettingsCard
          id="mcp-project"
          title="This project's servers"
          description={
            <>
              From <code className="font-mono text-code-sm">.mcp.json</code> in {displayPath(cwd)} or above it. They never start until you approve them, and only the exact entry you approved: a changed entry asks again.
            </>
          }
        >
          {project.length ? (
            project.map((s) => <ServerRow key={mcpKey(s)} server={s} onChanged={put} onRemoved={refresh} />)
          ) : (
            <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">This project has no .mcp.json servers.</p>
          )}
        </SettingsCard>
      ) : null}
      <ServerDialog open={adding} onOpenChange={setAdding} onSaved={put} />
    </div>
  );
}

function toneClass(tone: Tone): string {
  return tone === 'ok' ? 'bg-ok' : tone === 'warn' ? 'bg-st-attn' : tone === 'danger' ? 'bg-st-error' : 'border-[1.5px] border-st-idle';
}

function ServerRow({ server: s, onChanged, onRemoved }: { server: McpServerStatus; onChanged(s: McpServerStatus): void; onRemoved(): Promise<void> }) {
  const projectServer = s.scope === 'project';
  const remote = isRemote(s);
  const [editing, setEditing] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [showTools, setShowTools] = useState(false);
  const [log, setLog] = useState<string[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const status = mcpStateLabel(s);

  const run = async (what: string, f: () => Promise<McpServerStatus | void>) => {
    setBusy(what);
    try {
      const r = await f();
      if (r) onChanged(r);
    } catch (e) {
      pushToast({ kind: 'error', title: `Couldn't ${what}`, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
    } finally {
      setBusy(null);
    }
  };
  const restart = () => run(`restart ${s.name}`, () => restartMcpServer(s.name, s.project));
  const showLog = async () => {
    try {
      setLog(await mcpServerLog(s.name, s.project));
    } catch (e) {
      pushToast({ kind: 'error', title: `Couldn't read the log of ${s.name}`, body: e instanceof Error ? e.message : String(e), ttl: 8000 });
    }
  };
  const signIn = () =>
    run(`sign in to ${s.name}`, async () => {
      const url = await mcpSignIn(s.name, s.project);
      await getBridge().openExternal(url);
      pushToast({ kind: 'info', title: `Signing in to ${s.name}`, body: 'Finish in your browser; the server starts again when you are back.', ttl: 6000 });
    });
  const signOut = () => run(`sign out of ${s.name}`, () => mcpSignOut(s.name, s.project));
  // Bound to the entry on screen: when the file changed since, the daemon refuses and the list is
  // read again, so the new entry is what the user decides on.
  const trust = (allow: boolean | null) =>
    run(allow ? `approve ${s.name}` : allow === false ? `refuse ${s.name}` : `forget the decision on ${s.name}`, async () => {
      try {
        return await trustMcpServer(s.project!, s.name, allow, s.fingerprint);
      } catch (e) {
        void onRemoved();
        throw e;
      }
    });
  const setEnabled = (on: boolean) => void saveSetting(`${s.name}`, () => updateMcpServer(s.name, { enabled: on })).then((r) => r && onChanged(r));

  const items: Array<MenuItem | 'separator'> = [];
  const canRestart = !['pending', 'denied', 'shadowed', 'disabled'].includes(s.state);
  if (canRestart) items.push({ label: 'Restart', icon: <RotateCw size={14} />, onSelect: () => void restart() });
  items.push({ label: 'Show log', icon: <FileText size={14} />, onSelect: () => void showLog() });
  if (remote && s.signed_in) items.push({ label: 'Sign out', icon: <LogOut size={14} />, onSelect: () => void signOut() });
  if (remote && s.signed_in === false && s.state !== 'pending') items.push({ label: 'Sign in', icon: <LogIn size={14} />, onSelect: () => void signIn() });
  if (projectServer && (s.state === 'denied' || (s.state !== 'pending' && s.state !== 'shadowed'))) {
    items.push('separator');
    items.push({ label: 'Forget my decision', icon: <Undo2 size={14} />, onSelect: () => void trust(null) });
  }
  if (!projectServer) {
    items.push({ label: 'Edit…', icon: <Pencil size={14} />, onSelect: () => setEditing(true) });
    items.push('separator');
    items.push({ label: 'Remove…', icon: <Trash2 size={14} />, destructive: true, onSelect: () => setConfirmRemove(true) });
  }

  const visibleTools = s.tools.length;
  return (
    <div id={`settings-row-mcp-${s.name}`} data-mcp-server={s.name} className="grid grid-cols-1 gap-2 border-t border-border-subtle px-4 py-3">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
          <Wrench size={16} strokeWidth={1.75} aria-hidden />
        </span>
        <span className="min-w-0">
          <span className="flex items-center gap-2 font-semibold text-fg">
            {s.name}
            {remote ? <Tag>{s.config.transport === 'sse' ? 'SSE' : 'HTTP'}</Tag> : null}
            {s.server_version ? <span className="text-xs font-normal text-fg-3">{s.server_name ? `${s.server_name} ${s.server_version}` : s.server_version}</span> : null}
          </span>
          <span className="block truncate font-mono text-code-sm leading-[1.3] text-fg-3" title={visibleText(mcpTarget(s))}>
            {visibleText(mcpTarget(s))}
          </span>
        </span>
        <span className={cx('tnum ml-auto inline-flex min-w-0 items-center gap-1.5 text-xs whitespace-nowrap', status.tone === 'warn' ? 'text-warn' : status.tone === 'danger' ? 'text-danger' : 'text-fg-3')}>
          {busy || s.state === 'starting' ? <Spinner size={11} decorative /> : <span aria-hidden className={cx('size-1.5 shrink-0 rounded-full', toneClass(status.tone))} />}
          <span className="truncate" data-mcp-state={s.state}>
            {status.text}
            {s.state === 'ready' && visibleTools ? ` · ${visibleTools} tool${visibleTools === 1 ? '' : 's'}` : ''}
          </span>
        </span>
        {!projectServer ? <Switch label={`Use ${s.name}`} checked={s.config.enabled} onChange={setEnabled} /> : null}
        <Menu
          align="end"
          label={`${s.name} options`}
          trigger={
            <IconButton label={`${s.name} options`}>
              <MoreHorizontal size={16} strokeWidth={1.75} />
            </IconButton>
          }
          items={items}
        />
      </div>
      {s.error && s.state !== 'needs_auth' ? (
        <p role="note" className="m-0 ml-10.5 rounded-md border border-danger-border bg-danger-soft px-3 py-2 text-xs leading-[1.5] text-fg-2 selectable">
          {visibleText(s.error)}
        </p>
      ) : null}
      {s.state === 'pending' ? <ApprovalPanel server={s} busy={!!busy} onAnswer={(allow) => void trust(allow)} /> : null}
      {s.state === 'needs_auth' ? (
        <div className="flex items-center gap-2 pl-10.5">
          <span className="text-xs text-fg-3">{s.name} wants you to sign in. Your browser opens; codado keeps the token, never the app.</span>
          <Button variant="primary" size="sm" icon={<LogIn size={13} strokeWidth={1.75} />} disabled={!!busy} onClick={() => void signIn()}>
            Sign in
          </Button>
        </div>
      ) : null}
      {s.tools.length ? (
        <div className="pl-10.5">
          <button type="button" className="inline-flex items-center gap-1 text-xs text-fg-3 hover:text-fg" aria-expanded={showTools} onClick={() => setShowTools((v) => !v)}>
            <ChevronRight size={12} strokeWidth={1.75} className={cx('transition-transform', showTools && 'rotate-90')} aria-hidden />
            Tools ({s.tools.length}){s.tools.some((t) => t.read_only) ? ` · ${s.tools.filter((t) => t.read_only).length} marked read-only` : ''}
          </button>
          {showTools ? <ToolList server={s} onChanged={onChanged} /> : null}
        </div>
      ) : null}
      {log ? (
        <div className="ml-10.5 grid gap-1">
          <div className="flex items-center gap-2 text-xs text-fg-3">
            <span className="font-semibold text-fg-2">Log of {s.name}</span>
            <span>(its stderr and codado's notes, newest last)</span>
            <span className="flex-1" />
            <Button variant="ghost" size="sm" onClick={() => void showLog()}>
              Refresh
            </Button>
            <IconButton label="Close the log" onClick={() => setLog(null)}>
              <X size={14} strokeWidth={1.75} />
            </IconButton>
          </div>
          <pre aria-label={`Log of ${s.name}`} className="m-0 max-h-60 overflow-auto rounded-md border border-border bg-sunken px-3 py-2 font-mono text-code-sm leading-[1.45] whitespace-pre-wrap text-fg-2 selectable">
            {log.length ? log.join('\n') : 'Nothing logged yet.'}
          </pre>
        </div>
      ) : null}
      {!projectServer ? <ServerDialog open={editing} onOpenChange={setEditing} server={s} onSaved={onChanged} /> : null}
      <ConfirmDialog
        open={confirmRemove}
        onOpenChange={setConfirmRemove}
        title={`Remove ${s.name}?`}
        body={`Sessions lose its tools. Its entry leaves config.toml and its secret values leave the daemon's .env.`}
        confirmLabel="Remove server"
        destructive
        onConfirm={() => void saveSetting(s.name, () => removeMcpServer(s.name)).then(() => void onRemoved())}
      />
    </div>
  );
}

/** The entry of a project server as approving it would take it, one line per field. */
export function approvalLines(s: McpServerStatus): Array<[string, string]> {
  const c = s.config;
  const shown = (v: { text: string | null; is_set: boolean }) => v.text ?? (v.is_set ? '(hidden)' : '(not set)');
  const out: Array<[string, string]> = [];
  if (isRemote(s)) {
    out.push(['Transport', c.transport === 'sse' ? 'SSE (a server on the network)' : 'HTTP (a server on the network)']);
    out.push(['URL', c.url ?? '']);
  } else {
    out.push(['Transport', 'stdio (a program on this computer)']);
    out.push(['Command', c.command ?? '']);
    c.args.forEach((a, i) => out.push([`Argument ${i + 1}`, a === '' || /[\s"']/.test(a) ? JSON.stringify(a) : a]));
    out.push(['Working directory', c.cwd ?? 'the project directory']);
  }
  for (const [k, v] of Object.entries(c.env)) out.push([`env ${k}`, shown(v)]);
  for (const [k, v] of Object.entries(c.headers)) out.push([`header ${k}`, shown(v)]);
  return out.map(([k, v]) => [visibleText(k), visibleText(v)]);
}

/** A project server waiting for the user: exactly what would run, and Approve / Refuse. */
function ApprovalPanel({ server: s, busy, onAnswer }: { server: McpServerStatus; busy: boolean; onAnswer(allow: boolean): void }) {
  const remote = isRemote(s);
  const vars = s.config.variables;
  return (
    <div role="group" aria-label={`Approve ${s.name}?`} className="ml-10.5 grid gap-2 rounded-md border border-warn-border bg-warn-soft px-3 py-2.5">
      <p className="m-0 text-xs leading-[1.5] text-fg-2">
        This project's <code className="font-mono">.mcp.json</code> wants codado to {remote ? 'connect to this server' : 'run this program on your computer'}. Approve it only if you trust the repository: a server runs with your permissions.
      </p>
      <pre data-mcp-entry className="m-0 overflow-x-auto rounded-sm bg-sunken px-2.5 py-1.5 font-mono text-code-sm whitespace-pre-wrap text-fg selectable">
        {approvalLines(s)
          .map(([k, v]) => `${k}: ${v}`)
          .join('\n')}
      </pre>
      {vars.length ? (
        <p role="note" className="m-0 text-xs leading-[1.5] text-warn">
          It is given these variables of your environment: <span className="font-mono">{vars.map(visibleText).join(', ')}</span>. Approve it only if this project may have their values.
        </p>
      ) : null}
      {!remote ? <p className="m-0 text-xs leading-[1.5] text-fg-3">Approval covers this entry's text, not the code it runs: files in the repository can change without asking again.</p> : null}
      <div className="flex items-center gap-2">
        <Button variant="primary" size="sm" icon={<ShieldCheck size={13} strokeWidth={1.75} />} disabled={busy || !s.fingerprint} onClick={() => onAnswer(true)}>
          Approve and start
        </Button>
        <Button variant="ghost" size="sm" icon={<ShieldX size={13} strokeWidth={1.75} />} disabled={busy} onClick={() => onAnswer(false)}>
          Refuse
        </Button>
      </div>
    </div>
  );
}

function hintTags(t: McpToolInfo): string[] {
  const out: string[] = [];
  if (t.hints.read_only === true) out.push('says read-only');
  if (t.hints.destructive === true) out.push('says destructive');
  if (t.hints.open_world === true) out.push('reaches outside');
  return out;
}

/**
 * A server's tools. "Read-only" is the user's mark (read-only mode and explore agents may then run
 * the tool); a server's own read-only claim is only shown, never trusted.
 */
function ToolList({ server: s, onChanged }: { server: McpServerStatus; onChanged(s: McpServerStatus): void }) {
  const editable = s.scope !== 'project';
  const mark = (t: McpToolInfo, what: 'read_only_tools' | 'disabled_tools', on: boolean) => {
    const edit: McpServerEdit = { [what]: toggledPattern(s.config[what], t.name, on) };
    void saveSetting(`${s.name}'s tools`, () => updateMcpServer(s.name, edit)).then((r) => r && onChanged(r));
  };
  return (
    <ul aria-label={`Tools of ${s.name}`} className="m-0 mt-1.5 grid list-none gap-1 p-0">
      {s.tools.map((t) => (
        <li key={t.name} data-mcp-tool={t.name} className={cx('grid grid-cols-[minmax(0,1fr)_auto] items-start gap-x-3 rounded-md px-2 py-1.5 hover:bg-hover', t.disabled && 'opacity-60')}>
          <span className="min-w-0">
            <span className="flex flex-wrap items-center gap-1.5">
              <code className="font-mono text-code-sm text-fg">{visibleText(t.name)}</code>
              {hintTags(t).map((h) => (
                <Tag key={h} tone="dashed" title="The server's own claim; codado does not rely on it">
                  {h}
                </Tag>
              ))}
            </span>
            <span className="line-clamp-2 block text-xs text-fg-3">{visibleText(t.description)}</span>
          </span>
          {editable ? (
            <span className="flex items-center gap-3 text-xs text-fg-2">
              <label className="inline-flex items-center gap-1.5">
                <input type="checkbox" checked={t.read_only} onChange={(e) => mark(t, 'read_only_tools', e.target.checked)} aria-label={`${t.name} only reads`} />
                Read-only
              </label>
              <label className="inline-flex items-center gap-1.5">
                <input type="checkbox" checked={!t.disabled} onChange={(e) => mark(t, 'disabled_tools', !e.target.checked)} aria-label={`Offer ${t.name}`} />
                On
              </label>
            </span>
          ) : (
            <span className="text-xs text-fg-3">{t.disabled ? 'Off' : ''}</span>
          )}
        </li>
      ))}
    </ul>
  );
}

type Kind = 'stdio' | 'remote';

/** Add a server, or edit one of the user's. Secret values are sent once and never shown again. */
export function ServerDialog({ open, onOpenChange, server, onSaved }: { open: boolean; onOpenChange(open: boolean): void; server?: McpServerStatus; onSaved(s: McpServerStatus): void }) {
  const editing = !!server;
  const [name, setName] = useState('');
  const [kind, setKind] = useState<Kind>('stdio');
  const [command, setCommand] = useState('');
  const [args, setArgs] = useState('');
  const [cwd, setCwd] = useState('');
  const [url, setUrl] = useState('');
  const [transport, setTransport] = useState<McpTransportKind>('http');
  const [env, setEnv] = useState<ValueRow[]>([]);
  const [headers, setHeaders] = useState<ValueRow[]>([]);
  const [readOnly, setReadOnly] = useState('');
  const [timeout, setTimeoutSecs] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [tried, setTried] = useState(false);

  useEffect(() => {
    if (!open) return;
    const c = server?.config;
    setName(server?.name ?? '');
    setKind(server && isRemote(server) ? 'remote' : 'stdio');
    setCommand(c?.command ?? '');
    setArgs(joinArgs(c?.args ?? []));
    setCwd(c?.cwd ?? '');
    setUrl(c?.url ?? '');
    setTransport(c?.transport === 'sse' ? 'sse' : 'http');
    setEnv(rowsOf(c?.env ?? {}));
    setHeaders(rowsOf(c?.headers ?? {}));
    setReadOnly((c?.read_only_tools ?? []).join(', '));
    setTimeoutSecs(c && c.tool_timeout_secs !== 300 ? String(c.tool_timeout_secs) : '');
    setError(null);
    setTried(false);
  }, [open, server]);

  const nameProblem = editing ? null : serverNameProblem(name.trim());
  const targetProblem = kind === 'stdio' ? (command.trim() ? null : 'The program to run.') : /^https?:\/\/\S+$/.test(url.trim()) ? null : 'An http:// or https:// address.';
  const valuesProblem = kind === 'stdio' ? rowsProblem(env, 'variable') : rowsProblem(headers, 'header');
  const timeoutProblem = timeout.trim() && !(/^\d+$/.test(timeout.trim()) && Number(timeout) >= 1 && Number(timeout) <= 86_400) ? 'Seconds, 1 to 86400.' : null;
  const problem = nameProblem ?? targetProblem ?? valuesProblem ?? timeoutProblem;

  const onSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setTried(true);
    if (problem || busy) return;
    const stdio = kind === 'stdio';
    const edit: McpServerEdit = {
      command: stdio ? command.trim() : '',
      args: stdio ? splitArgs(args) : [],
      cwd: stdio ? cwd.trim() : '',
      url: stdio ? '' : url.trim(),
      transport: stdio ? 'stdio' : transport,
      env: stdio ? valuesEdit(env) : {},
      headers: stdio ? {} : valuesEdit(headers),
      read_only_tools: patternList(readOnly),
      tool_timeout_secs: timeout.trim() ? Number(timeout) : 300,
    };
    setBusy(true);
    setError(null);
    try {
      const saved = editing ? await updateMcpServer(server!.name, edit) : await addMcpServer(name.trim(), edit);
      onSaved(saved);
      onOpenChange(false);
      pushToast({ kind: 'info', title: editing ? `${saved.name} saved` : `${saved.name} added`, body: mcpStateLabel(saved).text, ttl: 3000 });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const rows = kind === 'stdio' ? env : headers;
  const setRows = kind === 'stdio' ? setEnv : setHeaders;
  return (
    <Modal open={open} onOpenChange={onOpenChange} title={editing ? `Edit ${server!.name}` : 'Add an MCP server'} className="top-1/2 left-1/2 w-[min(600px,calc(100vw-32px))] -translate-x-1/2 -translate-y-1/2">
      <form onSubmit={(e) => void onSubmit(e)} className="grid max-h-[min(80vh,720px)] gap-3 overflow-y-auto px-4 pt-2 pb-4" aria-label={editing ? `Edit ${server!.name}` : 'Add an MCP server'}>
        {!editing ? (
          <Field label="Name" hint={(tried && nameProblem) || 'Its tools are called mcp__<name>__<tool>.'} danger={tried && !!nameProblem}>
            <Input value={name} onChange={(e) => setName(e.target.value)} aria-label="Server name" spellCheck={false} autoComplete="off" disabled={busy} placeholder="github" />
          </Field>
        ) : null}
        <Segmented<Kind>
          label="How codado reaches it"
          value={kind}
          items={[
            { value: 'stdio', label: 'Run a command' },
            { value: 'remote', label: 'Connect to a URL' },
          ]}
          onChange={setKind}
        />
        {kind === 'stdio' ? (
          <>
            <Field label="Command" hint={(tried && targetProblem) || 'Started in its own process group; it stops with the daemon.'} danger={tried && !!targetProblem}>
              <Input value={command} onChange={(e) => setCommand(e.target.value)} aria-label="Command" spellCheck={false} autoComplete="off" disabled={busy} placeholder="npx" className="font-mono text-code" />
            </Field>
            <Field label="Arguments" hint='Separated by spaces; "quote" one that has spaces.'>
              <Input value={args} onChange={(e) => setArgs(e.target.value)} aria-label="Arguments" spellCheck={false} autoComplete="off" disabled={busy} placeholder="-y @modelcontextprotocol/server-github" className="font-mono text-code" />
            </Field>
            <Field label="Working directory (optional)" hint="Where it runs; your home folder when empty.">
              <Input value={cwd} onChange={(e) => setCwd(e.target.value)} aria-label="Working directory" spellCheck={false} autoComplete="off" disabled={busy} className="font-mono text-code" />
            </Field>
          </>
        ) : (
          <>
            <Field label="URL" hint={(tried && targetProblem) || 'If the server wants you to sign in, codado opens your browser after you save.'} danger={tried && !!targetProblem}>
              <Input value={url} onChange={(e) => setUrl(e.target.value)} aria-label="Server URL" spellCheck={false} autoComplete="off" disabled={busy} placeholder="https://mcp.example.com/mcp" className="font-mono text-code" />
            </Field>
            <Segmented<McpTransportKind>
              label="Transport"
              value={transport}
              items={[
                { value: 'http', label: 'Streamable HTTP' },
                { value: 'sse', label: 'SSE (older servers)' },
              ]}
              onChange={setTransport}
            />
          </>
        )}
        <ValueRows
          title={kind === 'stdio' ? 'Environment variables' : 'Headers'}
          what={kind === 'stdio' ? 'variable' : 'header'}
          rows={rows}
          setRows={setRows}
          disabled={busy}
          problem={tried ? valuesProblem : null}
        />
        <Field label="Read-only tools (optional)" hint="Tools that only read (patterns like get_*, comma-separated): read-only sessions and explore agents may use them. A server's own claim is never enough.">
          <Input value={readOnly} onChange={(e) => setReadOnly(e.target.value)} aria-label="Read-only tools" spellCheck={false} autoComplete="off" disabled={busy} className="font-mono text-code" />
        </Field>
        <Field label="Tool timeout in seconds (optional)" hint={(tried && timeoutProblem) || 'A call that takes longer is cancelled. 300 when empty.'} danger={tried && !!timeoutProblem}>
          <Input value={timeout} onChange={(e) => setTimeoutSecs(e.target.value)} aria-label="Tool timeout" inputMode="numeric" disabled={busy} placeholder="300" />
        </Field>
        {error ? (
          <p role="alert" className="m-0 text-xs text-danger">
            {error}
          </p>
        ) : null}
        <div className="flex items-center justify-end gap-2 pt-1">
          <Button variant="ghost" onClick={() => onOpenChange(false)} disabled={busy}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" disabled={busy}>
            {busy ? <Spinner size={13} decorative className="text-on-accent" /> : null}
            {editing ? 'Save' : 'Add server'}
          </Button>
        </div>
      </form>
    </Modal>
  );
}

function ValueRows({ title, what, rows, setRows, disabled, problem }: { title: string; what: 'variable' | 'header'; rows: ValueRow[]; setRows(r: ValueRow[]): void; disabled: boolean; problem: string | null }) {
  const update = (i: number, patch: Partial<ValueRow>) => setRows(rows.map((r, j) => (j === i ? { ...r, ...patch } : r)));
  return (
    <div className="grid gap-1.5">
      <span className="flex items-center gap-2 text-xs font-semibold text-fg-2">
        {title}
        <Button variant="ghost" size="sm" icon={<Plus size={13} strokeWidth={1.75} />} disabled={disabled} onClick={() => setRows([...rows, { key: '', value: '', secret: false, keep: false }])}>
          Add {what}
        </Button>
      </span>
      {rows.map((r, i) => (
        <div key={i} className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)_auto_auto] items-center gap-2" data-mcp-value-row={r.key || i}>
          <Input
            value={r.key}
            onChange={(e) => update(i, { key: e.target.value, secret: r.keep ? r.secret : r.secret || looksSecret(e.target.value) })}
            aria-label={`${what === 'variable' ? 'Variable' : 'Header'} ${i + 1} name`}
            spellCheck={false}
            autoComplete="off"
            disabled={disabled || r.keep}
            className="font-mono text-code"
          />
          <Input
            type={r.secret ? 'password' : 'text'}
            value={r.value}
            onChange={(e) => update(i, { value: e.target.value })}
            aria-label={`${r.key || `${what} ${i + 1}`} value`}
            placeholder={r.keep && r.secret ? 'Saved (type to replace)' : ''}
            icon={r.secret ? <KeyRound size={13} strokeWidth={1.75} /> : undefined}
            spellCheck={false}
            autoComplete="off"
            disabled={disabled}
            className="font-mono text-code"
          />
          <label className="inline-flex items-center gap-1 text-xs text-fg-2" title="Kept in the daemon's .env and never shown again">
            <input type="checkbox" checked={r.secret} onChange={(e) => update(i, { secret: e.target.checked, keep: r.keep && e.target.checked === r.secret })} disabled={disabled} aria-label={`${r.key || what} is secret`} />
            Secret
          </label>
          <IconButton label={`Remove ${r.key || what}`} onClick={() => setRows(rows.filter((_, j) => j !== i))} disabled={disabled}>
            <X size={14} strokeWidth={1.75} />
          </IconButton>
        </div>
      ))}
      <span className={cx('text-xs', problem ? 'text-danger' : 'text-fg-3')}>
        {problem ?? (rows.some((r) => r.secret) ? "Secret values go to the daemon's .env and are never shown again, not even here." : `Values may use \${VAR} for a variable of codado's environment.`)}
      </span>
    </div>
  );
}

function Field({ label, hint, danger, children }: { label: string; hint: ReactNode; danger?: boolean; children: ReactNode }) {
  return (
    <div className="grid gap-1">
      <span className="text-xs font-semibold text-fg-2">{label}</span>
      {children}
      <span className={cx('text-xs', danger ? 'text-danger' : 'text-fg-3')}>{hint}</span>
    </div>
  );
}

/** MCP servers' names for "Search settings". */
export function useMcpServerNames(): ReadonlyArray<string> {
  const connected = useConnection().status === 'connected';
  const [names, setNames] = useState<ReadonlyArray<string>>([]);
  useEffect(() => {
    if (!connected) return;
    let live = true;
    fetchMcpServers(null)
      .then((r) => live && r && setNames(r.servers.map((s) => s.name)))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [connected]);
  return useMemo(() => names, [names]);
}
