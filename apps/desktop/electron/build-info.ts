/**
 * Which codado build the running daemon is, compared with the CLI this app ships. An app upgrade
 * leaves running the daemon an older app started (on purpose: sessions survive app restarts), and
 * both report the same version, so main compares their build stamps and replaces an older daemon
 * through `codado upgrade` (a live hand-off: running turns pause and resume on the new daemon).
 */
import type { BuildInfo } from '../src/lib/protocol/types';

/** A `BuildInfo` from untrusted JSON (hello, `codado version --json`), or null. */
export function asBuildInfo(v: unknown): BuildInfo | null {
  if (!v || typeof v !== 'object') return null;
  const o = v as Record<string, unknown>;
  if (typeof o.commit !== 'string' || !o.commit || typeof o.commit_time !== 'number' || !Number.isFinite(o.commit_time)) return null;
  return { commit: o.commit.slice(0, 64), commit_time: o.commit_time, dirty: o.dirty === true };
}

/** The build in `codado version --json` output (its last JSON line), or null (older CLI, error). */
export function parseCliBuildInfo(output: string): BuildInfo | null {
  const line = output
    .split(/\r?\n/)
    .map((l) => l.trim())
    .reverse()
    .find((l) => l.startsWith('{'));
  if (!line) return null;
  try {
    return asBuildInfo(JSON.parse(line));
  } catch {
    return null;
  }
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
