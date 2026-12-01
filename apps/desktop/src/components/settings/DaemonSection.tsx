import { FileCog } from 'lucide-react';
import { updateConfig, useConfig, useConnection, useFeature, useNow } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { formatDuration } from '@/lib/format';
import { BrandMark, Button, Spinner, Switch } from '../common';
import { configPathHint, knownConfigPath, openConfigFile } from './configFile';
import { RestartDaemonRow } from './RestartDaemonRow';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

const PLATFORM: Record<string, string> = { win32: 'Windows', linux: 'Linux', darwin: 'macOS', browser: 'Browser preview' };

/** " (58c627e)", " (58c627e, modified)", or nothing for a daemon that does not say. */
function daemonBuild(build: { commit: string; dirty?: boolean } | null | undefined): string {
  if (!build?.commit || build.commit === 'unknown') return '';
  return ` (${build.commit.slice(0, 7)}${build.dirty ? ', modified' : ''})`;
}

/**
 * Settings › Daemon & about (DESIGN.md §6.19). Card Daemon: Status (connected · pid · uptime ·
 * address), Restart daemon (a live hand-off; see RestartDaemonRow), Resume interrupted turns, Config
 * file. Card About: the app and daemon versions, platform and protocol. Sessions live in the daemon,
 * so they keep running when the window closes.
 */
export function DaemonSection() {
  return (
    <>
      <SettingsCard id="daemon-card" title="Daemon" description="Sessions live here, so they keep running when you close the window.">
        <StatusRow />
        <RestartDaemonRow />
        <ResumeRow />
        <ConfigFileRow />
      </SettingsCard>
      <AboutCard />
    </>
  );
}

function StatusRow() {
  const { status, info } = useConnection();
  const now = useNow(60_000);
  const d = info.daemon;
  const connected = status === 'connected';
  return (
    <SetRow
      row="status"
      label="Status"
      help={
        <span className="tnum">
          {connected && d
            ? `pid ${d.pid}${d.started_at ? ` · up ${formatDuration(now - d.started_at)}` : ''}${d.port ? ` · 127.0.0.1:${d.port}` : ''}`
            : status === 'connecting' || status === 'reconnecting'
              ? info.upgrading
                ? 'Handing off to a new daemon…'
                : 'Connecting…'
              : info.error
                ? `Not reachable · ${info.error}`
                : 'Not reachable'}
        </span>
      }
    >
      <span className="inline-flex shrink-0 items-center gap-1.5 text-xs text-fg-3">
        {connected ? (
          <>
            <span aria-hidden className="size-1.75 rounded-full bg-ok" />
            Connected
          </>
        ) : status === 'disconnected' ? (
          <>
            <span aria-hidden className="size-1.75 rounded-full bg-danger" />
            <span className="text-danger">Not connected</span>
          </>
        ) : (
          <>
            <Spinner size={11} decorative /> Reconnecting
          </>
        )}
      </span>
    </SetRow>
  );
}

function ResumeRow() {
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  return (
    <SetRow row="resume" label="Resume interrupted turns" help="After a restart or a crash, turns that were running continue on their own. Off: they wait for you to continue them.">
      <Switch
        label="Resume interrupted turns"
        checked={config?.resume_on_start ?? true}
        disabled={!canWrite}
        onChange={(v) => void saveSetting('resume interrupted turns', () => updateConfig({ resume_on_start: v }))}
      />
    </SetRow>
  );
}

function ConfigFileRow() {
  const bridge = getBridge();
  const path = knownConfigPath() ?? configPathHint(bridge.platform);
  return (
    <SetRow
      row="config-file"
      label="Config file"
      help={
        <>
          Everything under Every client is saved here, plus limits and shell options that have no control yet.
          <code className="mt-0.5 block truncate text-code-sm text-fg-2">{path}</code>
        </>
      }
    >
      <Button icon={<FileCog size={14} strokeWidth={1.75} aria-hidden />} onClick={() => void openConfigFile()}>
        Open config file
      </Button>
    </SetRow>
  );
}

function AboutCard() {
  const bridge = getBridge();
  const { info } = useConnection();
  const d = info.daemon;
  return (
    <SettingsCard id="about" title="About">
      <div id="settings-row-about" className="flex items-center gap-3 border-t border-border-subtle px-4 py-3">
        <BrandMark size={32} />
        <div className="tnum min-w-0 text-xs text-fg-3">
          <b className="block text-sm font-semibold text-fg">codado {bridge.appVersion}</b>
          {[
            bridge.kind === 'electron' ? 'Desktop app' : bridge.kind === 'mock' ? 'Mock daemon' : null,
            PLATFORM[bridge.platform] ?? bridge.platform,
            d ? `daemon ${d.version}${daemonBuild(d.build)}` : null,
            d ? `protocol ${d.protocol_version}` : null,
          ]
            .filter(Boolean)
            .join(' · ')}
        </div>
      </div>
    </SettingsCard>
  );
}
