import { Check, CircleDashed, Server } from 'lucide-react';
import { useConnection, useNow } from '@/lib/api';
import { formatDuration } from '@/lib/format';
import { Spinner } from '../common';
import { SettingsCard } from './SettingsCard';

/**
 * Settings › Daemon & SSH (DESIGN.md §6.19): the local daemon (version, pid, uptime, address) and
 * SSH hosts. Sessions live in the daemon, so they survive closing the window and daemon upgrades.
 */
export function DaemonSection() {
  const { status, info } = useConnection();
  const now = useNow(60_000);
  const d = info.daemon;
  const connected = status === 'connected';
  return (
    <SettingsCard id="daemon" icon={<Server size={16} strokeWidth={1.75} />} title="Daemon & SSH" description="Sessions survive closing the window and daemon upgrades.">
      <div className="tnum flex items-center gap-2.5 border-t border-border-subtle px-4 py-2.5 text-xs text-fg-3">
        <span className="flex w-4 shrink-0 justify-center">
          {connected ? <Check size={14} strokeWidth={2} className="text-ok" aria-label="Connected" /> : <Spinner size={12} label={status} />}
        </span>
        <span className="min-w-0">
          <b className="block text-sm font-semibold text-fg">Local daemon</b>
          {d ? (
            <span className="block truncate">
              v{d.version} · pid {d.pid} · {connected && d.started_at ? `up ${formatDuration(now - d.started_at)} · ` : ''}127.0.0.1:{d.port} · protocol {d.protocol_version}
            </span>
          ) : (
            <span className="block">{status === 'connecting' ? 'Connecting…' : info.error ? `Not reachable · ${info.error}` : 'Not reachable'}</span>
          )}
        </span>
      </div>
      <div className="flex items-center gap-2.5 border-t border-border-subtle px-4 py-2.5 text-xs text-fg-3">
        <span className="flex w-4 shrink-0 justify-center">
          <CircleDashed size={13} strokeWidth={1.75} aria-hidden />
        </span>
        <span className="min-w-0">
          <b className="block text-sm font-semibold text-fg">SSH hosts</b>
          <span className="block">Remote workspaces (ssh://host/path) arrive in a later version; sessions show the host in the status bar.</span>
        </span>
      </div>
    </SettingsCard>
  );
}
