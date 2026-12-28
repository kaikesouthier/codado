import { ArrowUpRight, Download, KeyRound, Play, Plus, Trash2, UserRound } from 'lucide-react';
import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from 'react';
import {
  clearBrowserProfile,
  fetchBrowserStatus,
  installBrowser,
  removeBrowserLogin,
  revealBrowserLogin,
  setAppSettings,
  setBrowserLogin,
  setSolverKey,
  testSolver,
  updateConfig,
  useAppSettings,
  useConfig,
  useConnection,
  useFeature,
} from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { displayPath, formatBytes, formatCost } from '@/lib/format';
import type { BrowserLogin, BrowserStatusResult, CaptchaSolver, SolverStatus, TestSolverResult } from '@/lib/protocol/types';
import { formatSolveCost } from '@/lib/tools';
import { setUiValue, useUiValue } from '@/lib/uiState';
import { Button, ConfirmDialog, Input, Modal, Segmented, Spinner, Switch, Tag, cx } from '../common';
import { pushToast } from '../app/toastStore';
import { CopyButton } from '../transcript/CopyButton';
import { ScopeTag, SetRow, SettingsCard, saveSetting } from './SettingsCard';

/** While `install_browser` runs (minutes): kept app-wide so leaving the page does not lose it. */
const INSTALLING_KEY = 'settings:browser-installing';

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** "Chrome" / "Chrome for Testing (downloaded by codado)" / "Edge (from config.toml)". */
export function browserLabel(b: { name: string; source: string }): string {
  const name = b.name || 'A Chromium-family browser';
  if (b.source === 'codado') return `${name} (downloaded by codado)`;
  if (b.source === 'config') return `${name} (from config.toml)`;
  return name;
}

/** The daily cap as typed: dollars, 0 to 100 (the daemon's range). Null when it is not one. */
export function parseCap(text: string): number | null {
  const t = text.trim().replace(/^\$/, '');
  if (!/^\d+(\.\d+)?$|^\.\d+$/.test(t)) return null;
  const v = Number(t);
  return Number.isFinite(v) && v >= 0 && v <= 100 ? v : null;
}

/** "Works · balance $4.12" / "Works" / "Test failed". */
export function solverTestText(r: TestSolverResult): string {
  if (!r.ok) return 'Test failed';
  return r.balance_usd != null ? `Works · balance ${formatCost(r.balance_usd)}` : 'Works';
}

/**
 * Settings › Browser: the `browser` tool. Card Browser tool: the switch (`browser.enabled`), the
 * window (`browser.headless`, inverted) and which browser runs (or the Chrome for Testing
 * download). Card Sign-ins: codado's profile and "Sign out everywhere". Card Paid captcha solving:
 * the service (`browser.solver`), each service's key (`set_solver_key`, never read back; only
 * "…abcd" is known) with a balance test, and the daily cap. Card Saved logins: list, reveal (in a
 * dialog only), remove, add. A daemon without `browser_status` hides it all.
 */
export function BrowserSection() {
  const config = useConfig();
  const connected = useConnection().status === 'connected';
  /** undefined while unknown, null on a daemon that has no browser tool. */
  const [status, setStatus] = useState<BrowserStatusResult | null | undefined>(undefined);
  const refresh = useCallback(async () => {
    const s = await fetchBrowserStatus().catch(() => undefined);
    if (s !== undefined) setStatus(s);
  }, []);
  useEffect(() => {
    if (connected) void refresh();
  }, [connected, config, refresh]);

  if (status === null || status === undefined) {
    return (
      <>
        <PaneCard />
        <SettingsCard id="browser">
          <p className="m-0 border-t border-border-subtle px-4 py-4 text-sm text-fg-3">
            {status === null ? 'This daemon has no browser tool yet. Update it to use it.' : "Waiting for the daemon's browser status…"}
          </p>
        </SettingsCard>
      </>
    );
  }
  const patch = (next: Partial<BrowserStatusResult>) => setStatus((s) => (s ? { ...s, ...next } : s));
  return (
    <>
      <PaneCard />
      <ToolSettingsCard status={status} onStatus={setStatus} />
      <ProfileCard status={status} onStatus={setStatus} />
      <CaptchaCard status={status} onSolver={(s) => patch({ solvers: status.solvers.map((x) => (x.id === s.id ? s : x)) })} />
      <LoginsCard logins={status.logins} onLogins={(logins) => patch({ logins })} />
    </>
  );
}

/**
 * Where this app shows the browser (an app setting, not config.toml): in a pane beside the session,
 * or as the browser's own window. Main tells the daemon (`browser_client`).
 */
function PaneCard() {
  const pane = useAppSettings().browserPane;
  return (
    <SettingsCard id="browser-view" title="In this app" action={<ScopeTag scope="app" />}>
      <SetRow
        row="browser-pane"
        label="Show the browser"
        help={
          pane === 'window'
            ? 'The browser’s own window, on the monitor this app is on.'
            : 'A pane beside the session shows the agent’s pages live, and you can click and type in them. It opens the first time the agent browses; Pop out gives you the real window.'
        }
      >
        <Segmented<'app' | 'window'>
          label="Show the browser"
          value={pane}
          onChange={(browserPane) => void saveSetting('where the browser shows', () => setAppSettings({ browserPane }))}
          items={[
            { value: 'app', label: 'In the app' },
            { value: 'window', label: 'In its own window' },
          ]}
        />
      </SetRow>
    </SettingsCard>
  );
}

function useCanWrite(): boolean {
  const config = useConfig();
  return useFeature('update_config') !== false && !!config;
}

function ToolSettingsCard({ status, onStatus }: { status: BrowserStatusResult; onStatus(s: BrowserStatusResult): void }) {
  const config = useConfig();
  const canWrite = useCanWrite();
  const [installing] = useUiValue<boolean>(INSTALLING_KEY, false);
  const [error, setError] = useState<string | null>(null);
  const b = status.browser;
  const install = async () => {
    if (installing) return;
    setUiValue(INSTALLING_KEY, true);
    setError(null);
    try {
      onStatus(await installBrowser());
      pushToast({ kind: 'info', title: 'Chrome for Testing is installed', body: 'The browser tool uses it from now on.', ttl: 4000 });
    } catch (e) {
      setError(errText(e));
    } finally {
      setUiValue(INSTALLING_KEY, false);
    }
  };
  return (
    <SettingsCard id="browser-tool" title="Browser tool" description="Off unless you turn it on. A change applies from the next call.">
      <SetRow
        row="browser-enabled"
        label="Browser"
        help="A real Chromium browser that models drive: it opens pages, reads them, clicks, fills in forms and takes screenshots. It asks before each new site unless the session is in Auto, and never runs read-only."
      >
        <Switch label="Browser" checked={config?.browser?.enabled ?? false} disabled={!canWrite} onChange={(v) => void saveSetting('the browser setting', () => updateConfig({ browser: { enabled: v } }))} />
      </SetRow>
      <SetRow
        row="browser-window"
        label="Show the window"
        help="Hand-offs (a captcha or a code only you can enter) need the window. Without it the browser runs headless, and sites challenge it more often. Applies when the browser next starts."
      >
        <Switch label="Show the window" checked={!(config?.browser?.headless ?? false)} disabled={!canWrite} onChange={(v) => void saveSetting('the window setting', () => updateConfig({ browser: { headless: !v } }))} />
      </SetRow>
      <SetRow
        row="browser-insecure"
        label="Allow insecure sites"
        help="Opens plain http sites, and sites with a self-signed or expired certificate (a server or panel of your own), without the browser's warning. This counts for every site: while it is on, a faked site looks real, so turn it off when you are done. Applies when the browser next starts."
      >
        <Switch label="Allow insecure sites" checked={config?.browser?.insecure ?? false} disabled={!canWrite} onChange={(v) => void saveSetting('the insecure sites setting', () => updateConfig({ browser: { insecure: v } }))} />
      </SetRow>
      <SetRow
        row="browser-program"
        label="Which browser"
        help={
          b ? (
            <>
              <span className="block text-fg-2">{browserLabel(b)}</span>
              <span className="block truncate font-mono text-code-sm" title={b.path}>
                {displayPath(b.path)}
              </span>
            </>
          ) : (
            <>
              <span className="block text-fg-2">No Chromium-family browser found</span>
              {status.can_install
                ? installing
                  ? 'Downloading Chrome for Testing. This can take a few minutes; you can leave this page.'
                  : 'Install Chrome, Edge, Brave or Chromium, or let codado download Chrome for Testing into its data folder.'
                : 'Install Chrome, Edge, Brave or Chromium, or set [browser] path in config.toml.'}
            </>
          )
        }
      >
        {b ? (
          status.running ? <Tag tone="ok">Running</Tag> : null
        ) : status.can_install ? (
          <Button variant="secondary" disabled={installing} onClick={() => void install()} icon={installing ? <Spinner size={13} decorative /> : <Download size={14} strokeWidth={1.75} />}>
            {installing ? 'Downloading…' : 'Download Chrome for Testing (about 210 MB)'}
          </Button>
        ) : null}
      </SetRow>
      {error ? (
        <p role="alert" className="m-0 px-4 pb-3 text-xs text-danger">
          The download failed: {error}
        </p>
      ) : null}
    </SettingsCard>
  );
}

function ProfileCard({ status, onStatus }: { status: BrowserStatusResult; onStatus(s: BrowserStatusResult): void }) {
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const empty = status.profile_bytes === 0 && !status.running;
  const signOut = async () => {
    setBusy(true);
    const r = await saveSetting('the sign-out', () => clearBrowserProfile());
    setBusy(false);
    if (r) {
      onStatus(r);
      pushToast({ kind: 'info', title: 'Signed out everywhere', body: "codado's browser profile was deleted. Saved logins stay.", ttl: 4000 });
    }
  };
  return (
    <SettingsCard id="browser-profile" title="Sign-ins" description="The browser keeps its own profile, never your everyday browser's: sign in once and later sessions are signed in too.">
      <SetRow
        row="browser-profile"
        label="Signed-in sites"
        help={empty ? 'Nothing stored yet: no site has signed in or saved data.' : `${formatBytes(status.profile_bytes)} of cookies and site data in codado's browser profile.`}
      >
        <Button variant="secondary" disabled={empty || busy} onClick={() => setConfirm(true)} icon={busy ? <Spinner size={13} decorative /> : undefined}>
          Sign out everywhere
        </Button>
      </SetRow>
      <ConfirmDialog
        open={confirm}
        onOpenChange={setConfirm}
        title="Sign out everywhere?"
        body="codado's browser closes and its profile is deleted: every site is signed out, and its cookies and site data are gone. Saved logins stay."
        confirmLabel="Sign out everywhere"
        destructive
        onConfirm={() => void signOut()}
      />
    </SettingsCard>
  );
}

function CaptchaCard({ status, onSolver }: { status: BrowserStatusResult; onSolver(s: SolverStatus): void }) {
  const config = useConfig();
  const canWrite = useCanWrite();
  const solver = config?.browser?.solver ?? '';
  const current = status.solvers.find((s) => s.id === solver);
  return (
    <SettingsCard
      id="browser-captcha"
      title="Paid captcha solving"
      description="Free methods are always tried first. Paid solves ask each time in the ask modes, and run without asking in Auto mode within the daily cap."
    >
      <SetRow
        row="captcha-solver"
        label="Solving service"
        help={
          !current
            ? 'Off: captchas are passed for free, or handed to you in the window.'
            : current.has_api_key
              ? `${current.label} solves what the free methods could not.`
              : `${current.label} needs a key: add it below.`
        }
      >
        <Segmented<string>
          label="Paid captcha solving"
          value={solver}
          items={[{ value: '', label: 'Off' }, ...status.solvers.map((s) => ({ value: s.id, label: s.label }))].map((i) => ({ ...i, disabled: !canWrite }))}
          onChange={(v) => void saveSetting('the solving service', () => updateConfig({ browser: { solver: v as CaptchaSolver } }))}
        />
      </SetRow>
      {status.solvers.map((s) => (
        <SolverRow key={s.id} solver={s} inUse={s.id === solver} onChanged={onSolver} />
      ))}
      <CapRow cap={config?.browser?.daily_cap_usd ?? 1} spent={status.spent_today_usd} disabled={!canWrite} />
    </SettingsCard>
  );
}

function SolverRow({ solver: s, inUse, onChanged }: { solver: SolverStatus; inUse: boolean; onChanged(s: SolverStatus): void }) {
  const [editing, setEditing] = useState(false);
  const [result, setResult] = useState<TestSolverResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const test = async () => {
    setTesting(true);
    try {
      setResult(await testSolver(s.id));
    } catch (e) {
      setResult({ ok: false, balance_usd: null, error: errText(e) });
    } finally {
      setTesting(false);
    }
  };
  const remove = async () => {
    const r = await saveSetting('the key', () => setSolverKey(s.id, null));
    if (r) {
      setResult(null);
      onChanged({ ...s, has_api_key: r.has_api_key, api_key_hint: r.api_key_hint });
    }
  };
  return (
    <div id={`settings-row-solver-${s.id}`} data-solver={s.id} className="grid grid-cols-1 gap-2 border-t border-border-subtle px-4 py-3">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
          <KeyRound size={16} strokeWidth={1.75} aria-hidden />
        </span>
        <span className="flex min-w-0 flex-1 items-center gap-2 font-semibold text-fg">
          {s.label}
          {inUse ? <Tag tone="accent">In use</Tag> : null}
        </span>
        {testing ? (
          <span className="inline-flex items-center gap-1.5 text-xs text-fg-3">
            <Spinner size={11} decorative /> Testing…
          </span>
        ) : result ? (
          <span className={cx('tnum text-xs whitespace-nowrap', result.ok ? 'text-ok' : 'text-danger')}>{solverTestText(result)}</span>
        ) : null}
      </div>
      <p className="m-0 pl-10.5 text-xs text-fg-3">{s.note}</p>
      {result && !result.ok && result.error && !testing ? (
        <p role="alert" className="m-0 pl-10.5 text-xs text-danger">
          {result.error}
        </p>
      ) : null}
      {editing || !s.has_api_key ? (
        <SolverKeyField
          solver={s}
          autoFocus={editing}
          onCancel={s.has_api_key ? () => setEditing(false) : undefined}
          onSaved={(saved, r) => {
            setEditing(false);
            setResult(r);
            onChanged(saved);
          }}
        />
      ) : (
        <div className="flex items-center gap-2 pl-10.5">
          <span className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border border-border bg-sunken px-2.5 font-mono text-code leading-none text-fg-2" title="Keys are never sent back to the app; only the last four characters are known.">
            <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
            <span className="truncate" aria-label={`Key ending in ${(s.api_key_hint ?? '').replace(/^…/, '')}`}>
              {'•'.repeat(18)}
              {(s.api_key_hint ?? '').replace(/^…/, '')}
            </span>
          </span>
          <Button variant="secondary" disabled={testing} onClick={() => void test()} icon={<Play size={14} strokeWidth={1.75} />}>
            Test
          </Button>
          <Button variant="secondary" onClick={() => setEditing(true)}>
            Replace
          </Button>
          <Button variant="ghost" onClick={() => setConfirmRemove(true)} icon={<Trash2 size={14} strokeWidth={1.75} />}>
            Remove
          </Button>
        </div>
      )}
      <ConfirmDialog
        open={confirmRemove}
        onOpenChange={setConfirmRemove}
        title={`Remove the ${s.label} key?`}
        body={`Paid solves through ${s.label} stop. The key is deleted from the daemon's .env.`}
        confirmLabel="Remove key"
        destructive
        onConfirm={() => void remove()}
      />
    </div>
  );
}

function SolverKeyField({ solver: s, autoFocus, onCancel, onSaved }: { solver: SolverStatus; autoFocus: boolean; onCancel?(): void; onSaved(s: SolverStatus, r: TestSolverResult): void }) {
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (autoFocus) ref.current?.focus({ preventScroll: true });
  }, [autoFocus]);
  const save = async () => {
    const k = key.trim();
    if (!k || busy) return;
    setBusy(true);
    setError(null);
    try {
      const r = await setSolverKey(s.id, k);
      setKey('');
      const t = await testSolver(s.id).catch((e: unknown): TestSolverResult => ({ ok: false, balance_usd: null, error: errText(e) }));
      if (t.ok) pushToast({ kind: 'info', title: `${s.label} key saved`, body: solverTestText(t), ttl: 3000 });
      onSaved({ ...s, has_api_key: r.has_api_key, api_key_hint: r.api_key_hint }, t);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  const onKeyDown = (ev: KeyboardEvent<HTMLInputElement>) => {
    if (ev.key === 'Enter') {
      ev.preventDefault();
      void save();
    } else if (ev.key === 'Escape' && onCancel) {
      ev.preventDefault();
      ev.stopPropagation();
      onCancel();
    }
  };
  return (
    <div className="grid grid-cols-1 gap-1.5 pl-10.5">
      <div className="flex items-center gap-2">
        <label
          className={cx(
            'flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md border bg-sunken px-2.5 text-sm focus-within:outline-2 focus-within:outline-offset-1 focus-within:outline-focus',
            error ? 'border-danger-border' : 'border-border',
          )}
        >
          <KeyRound size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
          <input
            ref={ref}
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-label={`New ${s.label} API key`}
            value={key}
            onChange={(ev) => setKey(ev.target.value)}
            onKeyDown={onKeyDown}
            placeholder="Paste a key"
            className="min-w-0 flex-1 bg-transparent font-mono text-code text-fg outline-none placeholder:font-ui placeholder:text-sm placeholder:text-fg-3"
          />
        </label>
        <Button variant="primary" disabled={!key.trim() || busy} onClick={() => void save()}>
          {busy ? <Spinner size={13} decorative className="text-on-accent" /> : null}
          Save and test
        </Button>
        {onCancel ? (
          <Button variant="ghost" onClick={onCancel}>
            Cancel
          </Button>
        ) : s.key_url ? (
          <Button variant="ghost" onClick={() => void getBridge().openExternal(s.key_url)}>
            Get a key <ArrowUpRight size={13} strokeWidth={1.75} aria-hidden />
          </Button>
        ) : null}
      </div>
      {error ? (
        <span role="alert" className="text-xs text-danger">
          {error}
        </span>
      ) : null}
    </div>
  );
}

function CapRow({ cap, spent, disabled }: { cap: number; spent: number; disabled: boolean }) {
  const [text, setText] = useState(String(cap));
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setText(String(cap)), [cap]);
  const save = () => {
    const v = parseCap(text);
    if (v == null) {
      setError('A daily cap is $0 to $100.');
      return;
    }
    setError(null);
    if (v !== cap) void saveSetting('the daily cap', () => updateConfig({ browser: { daily_cap_usd: v } }));
  };
  return (
    <SetRow
      row="captcha-cap"
      label="Daily cap"
      htmlFor="browser-daily-cap"
      help={
        <>
          Paid solves stop for the day (UTC) once this much was spent. Spent today: <span className="tnum text-fg-2">{spent > 0 ? formatSolveCost(spent) : '$0'}</span>.
          {error ? (
            <span role="alert" className="block text-danger">
              {error}
            </span>
          ) : null}
        </>
      }
    >
      <Input
        id="browser-daily-cap"
        boxClassName={cx('w-28 shrink-0', error ? 'border-danger-border' : undefined)}
        icon={<span className="text-sm">$</span>}
        inputMode="decimal"
        disabled={disabled}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={save}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            save();
          }
        }}
        className="tnum"
      />
    </SetRow>
  );
}

function LoginsCard({ logins, onLogins }: { logins: BrowserLogin[]; onLogins(l: BrowserLogin[]): void }) {
  const [revealing, setRevealing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<BrowserLogin | null>(null);
  const remove = async (name: string) => {
    const r = await saveSetting('the saved login', () => removeBrowserLogin(name));
    if (r) onLogins(r.logins);
  };
  return (
    <SettingsCard id="browser-logins" title="Saved logins" description="The browser tool fills them by name, on their own site only: the password never reaches the model or the transcript.">
      {logins.length === 0 ? (
        <p className="m-0 border-t border-border-subtle px-4 py-3 text-xs text-fg-3">None yet. The tool saves one when it signs up for an account; you can add your own below.</p>
      ) : (
        logins.map((l) => (
          <div key={l.name} id={`settings-row-login-${l.name}`} data-browser-login={l.name} className="flex min-w-0 items-center gap-2.5 border-t border-border-subtle px-4 py-3">
            <span className="grid size-8 shrink-0 place-items-center rounded-md bg-sunken-2 text-fg-3">
              <UserRound size={16} strokeWidth={1.75} aria-hidden />
            </span>
            <span className="min-w-0 flex-1">
              <span className="flex items-center gap-2 font-semibold text-fg">
                {l.name}
                {l.generated ? (
                  <Tag tone="accent" title="Made up by the browser tool for a sign-up">
                    generated
                  </Tag>
                ) : null}
              </span>
              <span className="block truncate text-xs text-fg-3">
                <span className="font-mono text-code-sm">{l.site}</span>
                {l.username ? ` · ${l.username}` : null}
              </span>
            </span>
            <Button variant="secondary" size="sm" onClick={() => setRevealing(l.name)} aria-label={`Reveal the ${l.name} password`}>
              Reveal
            </Button>
            <Button variant="ghost" size="sm" onClick={() => setRemoving(l)} aria-label={`Remove the ${l.name} login`}>
              Remove
            </Button>
          </div>
        ))
      )}
      <AddLoginRow logins={logins} onLogins={onLogins} />
      {revealing ? <RevealDialog name={revealing} onClose={() => setRevealing(null)} /> : null}
      <ConfirmDialog
        open={!!removing}
        onOpenChange={(o) => !o && setRemoving(null)}
        title={`Remove the ${removing?.name ?? ''} login?`}
        body={`The browser tool can no longer fill it on ${removing?.site ?? 'its site'}. The password is deleted from codado; the account itself stays.`}
        confirmLabel="Remove login"
        destructive
        onConfirm={() => removing && void remove(removing.name)}
      />
    </SettingsCard>
  );
}

/**
 * A saved login's password, asked for when the dialog opens and held only by it: closing the
 * dialog ("Hide") drops it.
 */
function RevealDialog({ name, onClose }: { name: string; onClose(): void }) {
  const [shown, setShown] = useState<{ username: string; password: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    revealBrowserLogin(name)
      .then((r) => live && setShown({ username: r.username, password: r.password }))
      .catch((e: unknown) => live && setError(errText(e)));
    return () => {
      live = false;
    };
  }, [name]);
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title={`The ${name} login`} className="top-[24vh] left-1/2 w-110 max-w-[calc(100vw-32px)] -translate-x-1/2 pb-4">
      <div className="grid gap-3 px-4 pt-3 text-sm">
        {error ? (
          <p role="alert" className="m-0 text-danger">
            {error}
          </p>
        ) : !shown ? (
          <p className="m-0 inline-flex items-center gap-2 text-fg-3">
            <Spinner size={13} decorative /> Asking the daemon…
          </p>
        ) : (
          <>
            <div>
              <span className="block text-xs text-fg-3">Username</span>
              <span className="block truncate text-fg">{shown.username || '—'}</span>
            </div>
            <div>
              <span className="block text-xs text-fg-3">Password</span>
              <span className="flex items-center gap-2">
                <code aria-label={`The ${name} password`} className="selectable min-w-0 flex-1 rounded-md border border-border bg-sunken px-2.5 py-1.5 font-mono text-code break-all text-fg">
                  {shown.password}
                </code>
                <CopyButton text={() => shown.password} label="Copy password" />
              </span>
            </div>
          </>
        )}
      </div>
      <div className="flex justify-end px-4 pt-5">
        <Button variant="primary" autoFocus onClick={onClose}>
          Hide
        </Button>
      </div>
    </Modal>
  );
}

const EMPTY_LOGIN = { name: '', site: '', username: '', password: '' };

function AddLoginRow({ logins, onLogins }: { logins: BrowserLogin[]; onLogins(l: BrowserLogin[]): void }) {
  const [open, setOpen] = useState(false);
  const [form, setForm] = useState(EMPTY_LOGIN);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const name = form.name.trim();
  const replaces = logins.find((l) => l.name === name);
  // A login that exists keeps its password when none is typed.
  const ready = !!name && !!form.site.trim() && (!!form.password || !!replaces);
  const close = () => {
    setForm(EMPTY_LOGIN);
    setError(null);
    setOpen(false);
  };
  const save = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    try {
      const r = await setBrowserLogin({ name, site: form.site.trim(), username: form.username.trim(), password: form.password || null });
      onLogins(r.logins);
      pushToast({ kind: 'info', title: replaces ? `Login “${name}” replaced` : `Login “${name}” saved`, ttl: 3000 });
      close();
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  const field = (key: keyof typeof EMPTY_LOGIN) => ({
    value: form[key],
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => setForm((f) => ({ ...f, [key]: e.target.value })),
    onKeyDown: (e: KeyboardEvent<HTMLInputElement>) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        void save();
      } else if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close();
      }
    },
    spellCheck: false,
  });
  return (
    <SetRow
      row="browser-add-login"
      column={open}
      label="Add a login"
      help="Stored by the daemon like the keys, and filled only on its site. A name already saved is replaced."
    >
      {!open ? (
        <Button variant="secondary" icon={<Plus size={14} strokeWidth={1.75} />} onClick={() => setOpen(true)}>
          Add login
        </Button>
      ) : (
        <div className="grid gap-2">
          <div className="grid grid-cols-2 gap-2">
            <Input aria-label="Login name" placeholder="Name, such as github" autoFocus {...field('name')} />
            <Input aria-label="Site" placeholder="Site, such as github.com" {...field('site')} className="font-mono text-code" />
            <Input aria-label="Username" placeholder="Username or email" autoComplete="off" {...field('username')} />
            <Input
              aria-label="Password"
              type="password"
              autoComplete="new-password"
              placeholder={replaces ? 'Password (empty: keep the saved one)' : 'Password'}
              {...field('password')}
            />
          </div>
          {error ? (
            <span role="alert" className="text-xs text-danger">
              {error}
            </span>
          ) : null}
          <div className="flex items-center justify-end gap-2">
            {replaces ? <span className="mr-auto text-xs text-fg-3">Replaces the saved login “{replaces.name}”.</span> : null}
            <Button variant="ghost" onClick={close}>
              Cancel
            </Button>
            <Button variant="primary" disabled={!ready || busy} onClick={() => void save()}>
              {busy ? <Spinner size={13} decorative className="text-on-accent" /> : null}
              Save login
            </Button>
          </div>
        </div>
      )}
    </SetRow>
  );
}
