import { Copy, Download, ExternalLink, FolderOpen, RefreshCw, RotateCw } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { getBridge, type UpdateState } from '@/lib/bridge';
import { setAppSettings, useAppSettings, useNow } from '@/lib/api';
import { formatBytes, formatRelativeTime } from '@/lib/format';
import { checkForUpdates, downloadPercent, installLabel, installUpdate, relaunchApp, useUpdateState } from '@/lib/updates';
import { Button, Spinner, Switch, Tag, cx } from '../common';
import { pushToast } from '../app/toastStore';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

/** "Dec 14" of a release. */
function day(ts: number | null): string {
  return ts ? new Date(ts).toLocaleDateString('en-US', { month: 'short', day: 'numeric' }) : '';
}

/** "just now", "5m ago", "3h ago", "yesterday", "on Fri", "on Dec 14". */
function ago(ts: number, now: number): string {
  const rel = formatRelativeTime(ts, now);
  if (rel === 'now') return 'just now';
  if (/^\d+[mh]$/.test(rel)) return `${rel} ago`;
  return rel === 'Yesterday' ? 'yesterday' : `on ${rel}`;
}

/** The status line under "Updates". */
function statusLine(s: UpdateState, now: number): string {
  const a = s.available;
  switch (s.phase) {
    case 'checking':
      return 'Checking for a newer version…';
    case 'downloading': {
      const pct = downloadPercent(s.progress);
      return `Downloading codado ${a?.version ?? ''}${pct === null ? '' : ` · ${pct} %`}${s.progress ? ` · ${formatBytes(s.progress.received)}` : ''}`;
    }
    case 'verifying':
      return 'Checking the release’s signature and the download…';
    case 'installing':
      return s.method === 'deb' ? 'Finishing…' : `Installing ${a?.version ?? ''}. codado restarts in a moment; sessions keep running.`;
  }
  if (a) {
    const released = a.publishedAt ? ` · released ${day(a.publishedAt)}` : '';
    return `codado ${a.version} is available${released}. You have ${s.current}.`;
  }
  if (s.checkedAt) return `You're on the latest version, ${s.current} · checked ${ago(s.checkedAt, now)}`;
  return s.automatic ? `codado ${s.current} · not checked yet` : `codado ${s.current} · automatic checks are off`;
}

/** What happens on the click, per kind of install (one sentence under the button). */
function installNote(s: UpdateState): string {
  switch (s.method) {
    case 'nsis':
      return 'The installer runs silently and codado restarts. Sessions keep running in the daemon, which then moves to the new version: running turns pause for a few seconds.';
    case 'appimage':
      return 'The AppImage is replaced in place and codado restarts. Sessions keep running in the daemon, which then moves to the new version.';
    case 'deb':
      return 'The package is downloaded to Downloads and checked; you install it with the command shown (it checks the file again), then restart codado.';
    default:
      return 'This copy of codado cannot update itself (installs for all users update from the release page until installers are code-signed): the release page has the download.';
  }
}

/**
 * Settings › Daemon & about › Updates (docs/UPDATES_PLAN.md): the state in one line, the install
 * button for this kind of install (nothing is installed without that click), "Check now", the
 * release notes link, a `.deb`'s apt command, failures, and the automatic-checks switch (saved on
 * this computer). Without an updater (the browser preview) the rows say so.
 */
export function UpdatesCard() {
  const s = useUpdateState();
  const settings = useAppSettings();
  const now = useNow(60_000);
  const [checking, setChecking] = useState(false);
  const bridge = getBridge();

  const busy = !!s && s.phase !== 'idle';
  const check = async () => {
    setChecking(true);
    try {
      await checkForUpdates();
    } finally {
      setChecking(false);
    }
  };
  const install = async () => {
    if (!s?.available) return;
    if (s.method === 'manual') {
      if (s.available.page) void bridge.openExternal(s.available.page);
      return;
    }
    const r = await installUpdate();
    if (r.ok && s.method !== 'deb') pushToast({ kind: 'info', title: r.message, ttl: 6000 });
  };

  const checkButton = (
    <Button
      variant={s?.available ? 'ghost' : 'secondary'}
      icon={checking || s?.phase === 'checking' ? <Spinner size={12} decorative /> : <RefreshCw size={14} strokeWidth={1.75} aria-hidden />}
      disabled={!s || busy || checking}
      onClick={() => void check()}
    >
      Check now
    </Button>
  );

  return (
    <SettingsCard id="updates" title="Updates" description="Saved on this computer. Nothing is installed until you click.">
      {!s ? (
        <SetRow row="update-status" label="Updates" help="Not available in the browser preview.">
          <Button disabled icon={<RefreshCw size={14} strokeWidth={1.75} aria-hidden />}>
            Check now
          </Button>
        </SetRow>
      ) : (
        <SetRow
          row="update-status"
          column={!!s.available || !!s.error || !!s.downloaded}
          label={
            <span className="inline-flex items-center gap-2">
              Updates {s.available ? <Tag tone="accent">Update available</Tag> : null}
            </span>
          }
          help={
            <span aria-live="polite" className="tnum">
              {statusLine(s, now)}
            </span>
          }
        >
          {s.available || s.error || s.downloaded ? (
            <UpdateDetails s={s} now={now} onInstall={() => void install()} checkButton={checkButton} />
          ) : (
            checkButton
          )}
        </SetRow>
      )}
      <SetRow row="update-auto" label="Check for updates automatically" help="At start-up and every 6 hours. Asks GitHub for the latest release and sends nothing but this app's version.">
        <Switch
          label="Check for updates automatically"
          checked={settings.checkForUpdates}
          onChange={(v) => void saveSetting('automatic update checks', () => setAppSettings({ checkForUpdates: v }))}
        />
      </SetRow>
    </SettingsCard>
  );
}

function UpdateDetails({ s, now, onInstall, checkButton }: { s: UpdateState; now: number; onInstall(): void; checkButton: ReactNode }) {
  const a = s.available;
  const pct = downloadPercent(s.progress);
  const busy = s.phase !== 'idle';
  return (
    <div className="grid gap-2.5">
      {a ? (
        <div className="tnum grid gap-1 rounded-lg border border-border-subtle bg-sunken px-3 py-2.5 text-xs text-fg-2">
          <div className="flex items-baseline gap-3">
            <b className="text-sm font-semibold text-fg">{a.name}</b>
            <span className="text-fg-3">{[day(a.publishedAt), a.file ? `${a.file.name}${a.file.size ? ` · ${formatBytes(a.file.size)}` : ''}` : null].filter(Boolean).join(' · ')}</span>
            <span className="flex-1" />
            {a.page ? (
              <Button variant="ghost" size="sm" icon={<ExternalLink size={12} strokeWidth={1.75} aria-hidden />} onClick={() => void getBridge().openExternal(a.page!)}>
                Release notes
              </Button>
            ) : null}
          </div>
          {s.phase === 'downloading' ? (
            <div
              role="progressbar"
              aria-label={`Downloading codado ${a.version}`}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={pct ?? undefined}
              className="mt-1 h-1.5 overflow-hidden rounded-full bg-active"
            >
              <div className={cx('h-full rounded-full bg-accent transition-[width] duration-(--dur-base)', pct === null && 'w-1/3 animate-pulse')} style={pct === null ? undefined : { width: `${pct}%` }} />
            </div>
          ) : null}
        </div>
      ) : null}
      {s.error ? (
        <div role="alert" className="grid gap-1 rounded-lg border border-danger-border bg-danger-soft px-3 py-2.5 text-xs text-fg-2">
          <span className="break-words">{s.error}</span>
          {s.checkedAt ? <span className="text-fg-3">Last answer {ago(s.checkedAt, now)}.</span> : null}
        </div>
      ) : null}
      {s.downloaded ? <DebReady path={s.downloaded.path} command={s.downloaded.command} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        {a && !s.downloaded ? (
          <Button
            variant="primary"
            disabled={busy}
            icon={busy ? <Spinner size={12} decorative /> : s.method === 'manual' ? <ExternalLink size={14} strokeWidth={1.75} aria-hidden /> : <Download size={14} strokeWidth={1.75} aria-hidden />}
            onClick={onInstall}
          >
            {s.phase === 'downloading' ? 'Downloading…' : s.phase === 'verifying' ? 'Checking…' : s.phase === 'installing' ? 'Installing…' : installLabel(s)}
          </Button>
        ) : null}
        {checkButton}
      </div>
      {a && !s.downloaded ? <span className="text-xs text-fg-3">{installNote(s)}</span> : null}
    </div>
  );
}

/** A `.deb` downloaded and checked: the apt command (Copy), Show in folder, and Restart codado. */
function DebReady({ path, command }: { path: string; command: string }) {
  const bridge = getBridge();
  return (
    <div className="grid gap-2 rounded-lg border border-border-subtle bg-sunken px-3 py-2.5 text-xs text-fg-2">
      <span>Downloaded and checked against the release’s signed SHA256SUMS.txt. Install it in a terminal (the command checks it again first):</span>
      <code className="block font-mono text-code-sm break-all whitespace-pre-wrap text-fg">{command}</code>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          icon={<Copy size={12} strokeWidth={1.75} aria-hidden />}
          onClick={() => {
            void navigator.clipboard?.writeText(command).then(
              () => pushToast({ kind: 'info', title: 'Command copied', ttl: 2500 }),
              () => {},
            );
          }}
        >
          Copy command
        </Button>
        <Button size="sm" variant="ghost" icon={<FolderOpen size={12} strokeWidth={1.75} aria-hidden />} onClick={() => void bridge.revealPath(path)}>
          Show in folder
        </Button>
        <span className="flex-1" />
        <Button size="sm" icon={<RotateCw size={12} strokeWidth={1.75} aria-hidden />} onClick={() => relaunchApp()}>
          Restart codado
        </Button>
      </div>
      <span className="text-fg-3">After apt has installed it, restart codado: the new version hands the daemon over and sessions keep running.</span>
    </div>
  );
}
