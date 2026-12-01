import { FileCog, SlidersHorizontal } from 'lucide-react';
import { setAppSettings, useAppSettings } from '@/lib/api';
import { getBridge, type Bridge } from '@/lib/bridge';
import { Button, Switch } from '../common';
import { pushToast } from '../app/toastStore';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

/** Where the daemon keeps config.toml (codado-core paths::config_path; CODADO_HOME overrides it). */
export function configPathHint(platform: Bridge['platform']): string {
  return platform === 'win32' ? '%APPDATA%\\codado\\config.toml' : '~/.config/codado/config.toml';
}

/** The absolute config path when the shell exposes it (optional bridge field), else null. */
function knownConfigPath(): string | null {
  const b = getBridge() as Bridge & { configPath?: string | null };
  return typeof b.configPath === 'string' && b.configPath ? b.configPath : null;
}

/** "Open config file": the OS opener when the shell knows the path, else copy the conventional path. */
export async function openConfigFile(): Promise<void> {
  const bridge = getBridge();
  const path = knownConfigPath();
  if (path) {
    try {
      await bridge.openPath(path);
      return;
    } catch (e) {
      pushToast({ kind: 'error', title: "Couldn't open config.toml", body: e instanceof Error ? e.message : String(e), ttl: 6000 });
      return;
    }
  }
  const hint = configPathHint(bridge.platform);
  try {
    await navigator.clipboard.writeText(hint);
    pushToast({ kind: 'info', title: 'Config path copied', body: hint, ttl: 4000 });
  } catch {
    pushToast({ kind: 'info', title: 'config.toml lives at', body: hint, ttl: 6000 });
  }
}

/**
 * Settings › General: system title bar escape hatch (DESIGN.md §6.1; after restart) and the
 * config file. Daemon-wide settings live in config.toml; this app's own preferences stay local.
 */
export function GeneralSection() {
  const s = useAppSettings();
  const bridge = getBridge();
  const path = knownConfigPath() ?? configPathHint(bridge.platform);
  return (
    <SettingsCard id="general" icon={<SlidersHorizontal size={16} strokeWidth={1.75} />} title="General" description="How this window behaves. Daemon settings below apply to every client.">
      {bridge.kind === 'electron' || bridge.platform === 'linux' || bridge.platform === 'win32' ? (
        <SetRow label="Use system title bar" help="Turns the native window frame back on (takes effect after a restart)">
          <Switch label="Use system title bar" checked={s.useSystemTitleBar} onChange={(useSystemTitleBar) => void saveSetting('the title bar setting', () => setAppSettings({ useSystemTitleBar }))} />
        </SetRow>
      ) : null}
      <SetRow
        label="Config file"
        help={
          <>
            Providers, limits and the shell live in <code className="text-code-sm text-fg-2">{path}</code>
          </>
        }
      >
        <Button variant="secondary" icon={<FileCog size={14} strokeWidth={1.75} aria-hidden />} onClick={() => void openConfigFile()}>
          Open config file
        </Button>
      </SetRow>
    </SettingsCard>
  );
}
