import { getBridge, type Bridge } from '@/lib/bridge';
import { pushToast } from '../app/toastStore';

/** Where the daemon keeps config.toml (codado-core paths::config_path; CODADO_HOME overrides it). */
export function configPathHint(platform: Bridge['platform']): string {
  return platform === 'win32' ? '%APPDATA%\\codado\\config.toml' : '~/.config/codado/config.toml';
}

/** The absolute config path when the shell exposes it (optional bridge field), else null. */
export function knownConfigPath(): string | null {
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
