import { Copy, RotateCw } from 'lucide-react';
import { useState } from 'react';
import { busyTerminals, refreshDaemonRestartPlan, restartDaemonWithHandoff, useConfig, useConnection, useDaemonRestartPlan, useJobs, useSessions } from '@/lib/api';
import type { CodadoBuildView, DaemonRestartPlan, RestartBinarySource } from '@/lib/bridge';
import { Button, ConfirmDialog, Spinner, Tag, cx } from '../common';
import { pushToast } from '../app/toastStore';
import { SetRow } from './SettingsCard';

type Ready = Extract<DaemonRestartPlan, { kind: 'newer' | 'same' }>;

/** "05eba1b" from a build, or null when the binary does not say. */
function shortCommit(v: CodadoBuildView): string | null {
  const c = v.build?.commit;
  return c && c !== 'unknown' ? c.slice(0, 7) : null;
}

/** "0.3.0 (05eba1b)", or just the version. */
export function buildLabel(v: CodadoBuildView): string {
  const c = shortCommit(v);
  return c ? `${v.version} (${c}${v.build?.dirty ? ', modified' : ''})` : v.version;
}

/** What a newer restart switches to, as short as it can be said: "0.3.1", or the commit when the versions match. */
export function restartTargetLabel(plan: Ready): string {
  if (plan.target.version !== plan.running.version) return plan.target.version;
  return shortCommit(plan.target) ?? plan.target.version;
}

/** "Nov 30" from a build's commit time, or ''. */
function commitDay(v: CodadoBuildView): string {
  const t = v.build?.commit_time;
  return t && t > 0 ? new Date(t * 1000).toLocaleDateString('en-US', { month: 'short', day: 'numeric' }) : '';
}

const SOURCE: Record<RestartBinarySource, string> = {
  resources: 'shipped with this app',
  CODADO_BIN: 'from CODADO_BIN',
  PATH: 'on your PATH',
  repository: 'built in this repository',
  daemon: "the daemon's own copy",
};

/** "3 sessions", "1 background job", "2 sessions and 1 background job" ('' when nothing runs). */
function runningPhrase(sessions: number, jobs: number, terminals = 0): string {
  const parts = [
    sessions ? `${sessions} ${sessions === 1 ? 'session' : 'sessions'}` : '', jobs ? `${jobs} background ${jobs === 1 ? 'job' : 'jobs'}` : '',
    terminals ? `${terminals} terminal ${terminals === 1 ? 'command' : 'commands'}` : '',
  ].filter(Boolean);
  return parts.length > 2 ? `${parts[0]}, ${parts[1]} and ${parts[2]}` : parts.join(' and ');
}

/** The "from → to" of a finished restart: "0.3.0 → 0.3.1", the commits when the versions match, or the one version. */
function fromTo(plan: Ready): string {
  if (plan.kind === 'same') return plan.running.version;
  if (plan.target.version !== plan.running.version) return `${plan.running.version} → ${plan.target.version}`;
  return `${shortCommit(plan.running) ?? plan.running.version} → ${shortCommit(plan.target) ?? plan.target.version}`;
}

type Phase = { kind: 'idle' } | { kind: 'restarting'; plan: Ready } | { kind: 'failed'; message: string };

/**
 * Settings › Daemon & about › Restart daemon (DESIGN.md §6.19): a live hand-off, the same as
 * `codado upgrade`. Before the click the row says what will happen and on which version: the same
 * build, or (tag "Update ready", a version strip and a primary button) a newer codado that is
 * installed. Asks first only while sessions or background jobs run. Restarting: busy button; done:
 * a toast "Daemon restarted · 0.3.0 → 0.3.1"; failed: what the CLI said, "Try again".
 */
export function RestartDaemonRow() {
  // Asked again whenever the row mounts: a newer codado may have been installed since.
  const plan = useDaemonRestartPlan(true);
  const { status } = useConnection();
  const config = useConfig();
  const sessions = useSessions();
  const jobs = useJobs();
  const [phase, setPhase] = useState<Phase>({ kind: 'idle' });
  const [confirm, setConfirm] = useState(false);
  const [terminals, setTerminals] = useState(0);
  const connected = status === 'connected';
  const busy = sessions.filter((s) => s.status === 'running' || s.status === 'awaiting_permission').length;
  const runningJobs = jobs.filter((j) => j.status === 'running').length;
  const resume = config?.resume_on_start ?? true;
  const running = runningPhrase(busy, runningJobs);

  const turns = resume ? 'Running turns pause for a few seconds and continue' : 'Running turns stop and wait for you (Resume interrupted turns is off)';
  const effects = `${turns}; background jobs that sessions started are stopped, and your terminals close.`;
  const nowRunning = running ? ` ${running[0]!.toUpperCase()}${running.slice(1)} ${busy + runningJobs === 1 ? 'is' : 'are'} running.` : '';

  const run = async (from: Ready) => {
    setPhase({ kind: 'restarting', plan: from });
    const r = await restartDaemonWithHandoff();
    if (r.ok) {
      setPhase({ kind: 'idle' });
      const ran = r.plan.kind === 'unavailable' ? from : r.plan;
      pushToast({ kind: 'info', title: `Daemon restarted · ${fromTo(ran)}`, body: busy && resume ? 'Running turns continue on the new daemon.' : undefined, ttl: 5000 });
    } else {
      setPhase({ kind: 'failed', message: r.message });
      void refreshDaemonRestartPlan();
    }
  };
  const start = async (from: Ready) => {
    const inTerminals = await busyTerminals();
    setTerminals(inTerminals);
    if (running || inTerminals) setConfirm(true);
    else void run(from);
  };

  // What the row says, by state.
  if (phase.kind === 'restarting') {
    return (
      <SetRow row="restart" label="Restart daemon" help={<span aria-live="polite">Handing off to the new daemon… This takes a few seconds.</span>}>
        <Button variant={phase.plan.kind === 'newer' ? 'primary' : 'secondary'} disabled icon={<Spinner size={12} decorative />}>
          Restarting…
        </Button>
      </SetRow>
    );
  }
  if (!connected) {
    return (
      <SetRow row="restart" label="Restart daemon" help="The daemon isn't connected. Use the banner at the top of the window to start it again.">
        <Button disabled icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden />}>
          Restart
        </Button>
      </SetRow>
    );
  }
  if (!plan) {
    return (
      <SetRow
        row="restart"
        label="Restart daemon"
        help={
          <span className="inline-flex items-center gap-1.5">
            <Spinner size={11} decorative /> Checking which codado is installed…
          </span>
        }
      >
        <Button disabled icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden />}>
          Restart
        </Button>
      </SetRow>
    );
  }
  if (plan.kind === 'unavailable') {
    return (
      <SetRow row="restart" label="Restart daemon" help={plan.reason}>
        <Button disabled icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden />}>
          Restart
        </Button>
      </SetRow>
    );
  }

  const failed = phase.kind === 'failed' ? <FailedBox message={phase.message} connected={connected} version={plan.running.version} /> : null;
  const target = restartTargetLabel(plan);
  const dialog = (
    <ConfirmDialog
      open={confirm}
      onOpenChange={setConfirm}
      title={`Restart the daemon with ${runningPhrase(busy, runningJobs, terminals)} running?`}
      body={
        <>
          {busy ? (resume ? 'Their turns pause for a few seconds and continue on the new daemon. ' : 'Their turns stop and wait for you to continue them. ') : ''}
          {runningJobs ? `${runningJobs === 1 ? 'The background job is' : 'Background jobs are'} stopped. ` : ''}
          {terminals ? `${terminals === 1 ? 'The command in your terminal ends' : 'The commands in your terminals end'}. ` : ''}
          {plan.kind === 'newer' ? `The daemon comes back on ${target}.` : `The daemon comes back on ${buildLabel(plan.running)}.`}
        </>
      }
      confirmLabel="Restart"
      onConfirm={() => void run(plan)}
    />
  );

  if (plan.kind === 'same') {
    return (
      <>
        <SetRow
          row="restart"
          label="Restart daemon"
          help={
            <>
              Starts the daemon again on the same version, {buildLabel(plan.running)}. {effects}
              {nowRunning}
            </>
          }
          className={failed ? 'flex-wrap' : undefined}
        >
          <Button icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden />} onClick={() => void start(plan)}>
            {failed ? 'Try again' : 'Restart'}
          </Button>
          {failed ? <div className="basis-full">{failed}</div> : null}
        </SetRow>
        {dialog}
      </>
    );
  }

  return (
    <>
      <SetRow
        row="restart"
        column
        label={
          <span className="inline-flex items-center gap-2">
            Restart daemon <Tag tone="accent">Update ready</Tag>
          </span>
        }
        help={
          <>
            A newer codado is installed. Restarting switches the daemon to it. {effects}
            {nowRunning}
          </>
        }
      >
        <div className="tnum grid gap-1.5 rounded-lg border border-border-subtle bg-sunken px-3 py-2.5 font-mono text-code-sm text-fg-2">
          <div className="grid grid-cols-[max-content_max-content_minmax(0,1fr)_max-content] items-baseline gap-x-4 gap-y-1">
            <span className="text-fg-3">Running</span>
            <span className="font-semibold text-fg">{plan.running.version}</span>
            <span className="truncate">{[shortCommit(plan.running), commitDay(plan.running)].filter(Boolean).join(' · ')}</span>
            <span />
            <span className="text-fg-3">Installed</span>
            <span className="font-semibold text-accent-text">{plan.target.version}</span>
            <span className="truncate">{[shortCommit(plan.target), commitDay(plan.target)].filter(Boolean).join(' · ')}</span>
            <span className="font-ui text-xs text-fg-3">{SOURCE[plan.target.source]}</span>
          </div>
          <div title={plan.target.path} className="truncate border-t border-border-subtle pt-1.5 text-fg-3" style={{ direction: 'rtl', textAlign: 'left' }}>
            <bdi>{plan.target.path}</bdi>
          </div>
        </div>
        {failed}
        <div>
          <Button variant={failed ? 'secondary' : 'primary'} icon={<RotateCw size={14} strokeWidth={1.75} aria-hidden />} onClick={() => void start(plan)}>
            {failed ? 'Try again' : `Restart to ${target}`}
          </Button>
        </div>
      </SetRow>
      {dialog}
    </>
  );
}

/** The inline failure: whether the old daemon still runs, what the CLI said, Copy details. */
function FailedBox({ message, connected, version }: { message: string; connected: boolean; version: string }) {
  return (
    <div role="alert" className={cx('grid gap-1.5 rounded-lg border border-danger-border bg-danger-soft px-3 py-2.5 text-xs text-fg-2')}>
      <span>
        <b className="font-semibold text-danger">The daemon didn't restart.</b>{' '}
        {connected ? `It is still running ${version} and nothing was interrupted.` : 'No daemon is answering now: use Restart in the banner at the top of the window.'}
      </span>
      <code className="block font-mono text-code-sm break-words whitespace-pre-wrap text-fg-2">{message}</code>
      <div>
        <Button
          variant="ghost"
          size="sm"
          icon={<Copy size={12} strokeWidth={1.75} aria-hidden />}
          className="-ml-2"
          onClick={() => {
            void navigator.clipboard?.writeText(message).then(
              () => pushToast({ kind: 'info', title: 'Details copied', ttl: 2500 }),
              () => {},
            );
          }}
        >
          Copy details
        </Button>
      </div>
    </div>
  );
}
