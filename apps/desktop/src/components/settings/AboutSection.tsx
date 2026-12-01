import { Info } from 'lucide-react';
import { useConnection } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { BrandMark } from '../common';
import { SettingsCard } from './SettingsCard';

const PLATFORM: Record<string, string> = { win32: 'Windows', linux: 'Linux', darwin: 'macOS', browser: 'Browser preview' };

/** " (58c627e)", " (58c627e, modified)", or nothing for a daemon that does not say. */
function daemonBuild(build: { commit: string; dirty?: boolean } | null | undefined): string {
  if (!build?.commit || build.commit === 'unknown') return '';
  return ` (${build.commit.slice(0, 7)}${build.dirty ? ', modified' : ''})`;
}

/** Settings › About: app + daemon versions (with the daemon's commit), protocol, platform. */
export function AboutSection() {
  const bridge = getBridge();
  const { info } = useConnection();
  return (
    <SettingsCard id="about" icon={<Info size={16} strokeWidth={1.75} />} title="About" description="codado runs coding agents in a daemon; this app is one of its clients.">
      <div className="flex items-center gap-3 border-t border-border-subtle px-4 py-3">
        <BrandMark size={32} />
        <div className="tnum min-w-0 text-xs text-fg-3">
          <b className="block text-sm font-semibold text-fg">codado {bridge.appVersion}</b>
          {PLATFORM[bridge.platform] ?? bridge.platform}
          {bridge.kind === 'mock' ? ' · mock daemon' : ''}
          {info.daemon ? ` · daemon ${info.daemon.version}${daemonBuild(info.daemon.build)} · protocol ${info.daemon.protocol_version}` : ''}
        </div>
      </div>
    </SettingsCard>
  );
}
