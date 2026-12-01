/**
 * Which codado build the running daemon is, compared with the CLI this app ships. An app upgrade
 * leaves running the daemon an older app started (on purpose: sessions survive app restarts), and
 * both report the same version, so main compares their build stamps and replaces an older daemon
 * through `codado upgrade` (a live hand-off: running turns pause and resume on the new daemon).
 */
import type { CodadoBuildView, DaemonRestartPlan, RestartBinarySource } from '../src/lib/ipc-contract';
import type { BuildInfo, DaemonPublicInfo } from '../src/lib/protocol/types';

/** A `BuildInfo` from untrusted JSON (hello, `codado version --json`), or null. */
export function asBuildInfo(v: unknown): BuildInfo | null {
  if (!v || typeof v !== 'object') return null;
  const o = v as Record<string, unknown>;
  if (typeof o.commit !== 'string' || !o.commit || typeof o.commit_time !== 'number' || !Number.isFinite(o.commit_time)) return null;
  return { commit: o.commit.slice(0, 64), commit_time: o.commit_time, dirty: o.dirty === true };
}

/** The last JSON line of a CLI's output, parsed, or null. */
function lastJsonLine(output: string): unknown {
  const line = output
    .split(/\r?\n/)
    .map((l) => l.trim())
    .reverse()
    .find((l) => l.startsWith('{'));
  if (!line) return null;
  try {
    return JSON.parse(line);
  } catch {
    return null;
  }
}

/** The build in `codado version --json` output (its last JSON line), or null (older CLI, error). */
export function parseCliBuildInfo(output: string): BuildInfo | null {
  return asBuildInfo(lastJsonLine(output));
}

/** Version and build from `codado version --json`, or null (older CLI, error). */
export function parseCliVersion(output: string): CodadoBuildView | null {
  const v = lastJsonLine(output) as { version?: unknown } | null;
  if (!v || typeof v.version !== 'string' || !v.version) return null;
  return { version: v.version.slice(0, 64), build: asBuildInfo(v) };
}

/** The codado CLI the app would start a daemon with, and what `version --json` said about it. */
export interface InstalledCli extends CodadoBuildView {
  path: string;
  source: Exclude<RestartBinarySource, 'daemon'>;
}

/**
 * What "Restart daemon" does (Settings › Daemon), from the running daemon's hello and the installed
 * CLI (null: none found, or it would not say its version):
 * 1. the installed CLI is a later build (`shouldUpgradeDaemon`, the rule of the start-up check):
 *    restart onto it (`newer`);
 * 2. else the daemon's own file (`hello.exe`, still there): restart on the same build (`same`);
 * 3. else an installed CLI of the very same commit (a daemon older than `hello.exe`): `same`;
 * 4. else `unavailable`, with the reason. A daemon newer than the installed CLI is never restarted
 *    onto the older one.
 */
export function planDaemonRestart(running: DaemonPublicInfo | null, installed: InstalledCli | null, exeExists: (path: string) => boolean): DaemonRestartPlan {
  if (!running) return { kind: 'unavailable', running: null, reason: 'The app is not connected to a daemon.' };
  const now = { version: running.version, build: running.build ?? null, pid: running.pid };
  if (installed && shouldUpgradeDaemon(running.build, installed.build)) return { kind: 'newer', running: now, target: installed };
  if (running.exe && exeExists(running.exe)) {
    return { kind: 'same', running: now, target: { version: running.version, build: now.build, path: running.exe, source: 'daemon' } };
  }
  if (installed?.build && now.build && installed.build.commit !== 'unknown' && installed.build.commit === now.build.commit) {
    return { kind: 'same', running: now, target: installed };
  }
  return {
    kind: 'unavailable',
    running: now,
    reason: installed
      ? `This daemon doesn't say which file it runs from, and the installed codado (${installed.path}) is a different build.`
      : 'The codado program was not found (reinstall the app, or set CODADO_BIN).',
  };
}

/**
 * Whether the running daemon should be replaced by the bundled CLI: it predates build stamps (no
 * `build`), or the bundled build comes from a later commit. An identical build, or a newer daemon
 * (a developer's own build, say), is left alone; so is everything when the bundled build is unknown.
 */
export function shouldUpgradeDaemon(running: BuildInfo | null | undefined, bundled: BuildInfo | null): boolean {
  if (!bundled || bundled.commit === 'unknown' || bundled.commit_time <= 0) return false;
  if (!running) return true;
  if (running.commit === bundled.commit) return false;
  return bundled.commit_time > running.commit_time;
}
