/**
 * Daemon discovery and start-up, following crates/codado-client exactly:
 *
 * 1. read `<data_dir>/daemon.json` (re-read on every attempt: a live upgrade swaps port and token);
 * 2. prove the listener is the daemon that wrote it before sending it anything secret:
 *    `GET /v1/health?nonce=<hex>` must answer `proof = hex(HMAC-SHA256(token, "codado-daemon-v1" ‖ nonce))`;
 * 3. a daemon must hold `<data_dir>/daemon.lock` (a crash leaves a stale daemon.json behind);
 * 4. then the WebSocket upgrade carries the token in `Authorization: Bearer` (transport.ts) and
 *    `hello` must report the pid daemon.json names.
 *
 * When nothing answers, `codado daemon --detach` is run (binary: $CODADO_BIN, the app's
 * resources/bin, PATH, then the repository's target/release in development) and daemon.json is
 * polled until the new daemon passes the checks. A wedged daemon is ended through the same CLI
 * (`codado stop --now`, `stopDaemonNow`), which checks the pid is a codado process first. No
 * Electron imports (vitest covers this module); the caller passes app paths in. Lane "shell".
 */
import { spawn } from 'node:child_process';
import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { constants as fsConstants, promises as fsp } from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import type { DaemonRestartPlan, DaemonRestartResult } from '../src/lib/ipc-contract';
import type { DaemonInfo } from '../src/lib/protocol/types';
import { sleep } from './backoff';
import { parseCliVersion, type InstalledCli } from './build-info';

// ---------------------------------------------------------------------------------------------
// Paths (crates/codado-core/src/paths.rs)

function userHome(env: NodeJS.ProcessEnv): string {
  return env.USERPROFILE || env.HOME || os.homedir() || '.';
}

/** `data_dir()`: `$CODADO_HOME/data`, else `%LOCALAPPDATA%\codado` / `$XDG_DATA_HOME/codado`. */
export function dataDir(env: NodeJS.ProcessEnv = process.env, platform: NodeJS.Platform = process.platform): string {
  const p = platform === 'win32' ? path.win32 : path.posix;
  if (env.CODADO_HOME) return p.join(env.CODADO_HOME, 'data');
  if (platform === 'win32') return p.join(env.LOCALAPPDATA ?? p.join(userHome(env), 'AppData', 'Local'), 'codado');
  return p.join(env.XDG_DATA_HOME ?? p.join(userHome(env), '.local', 'share'), 'codado');
}

export function logDir(env: NodeJS.ProcessEnv = process.env, platform: NodeJS.Platform = process.platform): string {
  return path.join(dataDir(env, platform), 'logs');
}

export const INFO_FILE = 'daemon.json';
export const LOCK_FILE = 'daemon.lock';

// ---------------------------------------------------------------------------------------------
// Errors

/**
 * `not_running`: nothing (trustworthy) answers — starting a daemon may help.
 * `refused`: a daemon answered but refused us (or another process sits on the port) — starting
 *  another one will not help (codado-client returns these without spawning).
 */
export type DiscoveryErrorKind = 'not_running' | 'refused';

export class DiscoveryError extends Error {
  constructor(
    readonly kind: DiscoveryErrorKind,
    message: string,
  ) {
    super(message);
    this.name = 'DiscoveryError';
  }
}

// ---------------------------------------------------------------------------------------------
// daemon.json

/** Parse daemon.json content. Throws DiscoveryError (never echoes the token). */
export function parseDaemonInfo(text: string, file = INFO_FILE): DaemonInfo {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    throw new DiscoveryError('not_running', `invalid ${file} (daemon still starting?)`);
  }
  const d = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  const port = d.port;
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new DiscoveryError('not_running', `invalid ${file}: no valid port`);
  }
  if (typeof d.token !== 'string' || d.token.length === 0) throw new DiscoveryError('not_running', `invalid ${file}: no token`);
  return {
    pid: typeof d.pid === 'number' && Number.isInteger(d.pid) ? d.pid : 0,
    port,
    token: d.token,
    version: typeof d.version === 'string' ? d.version : '',
    protocol_version: typeof d.protocol_version === 'number' ? d.protocol_version : 1,
    started_at: typeof d.started_at === 'number' ? d.started_at : 0,
  };
}

export async function readDaemonInfo(dir: string = dataDir()): Promise<DaemonInfo> {
  const file = path.join(dir, INFO_FILE);
  let text: string;
  try {
    text = await fsp.readFile(file, 'utf8');
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    if (code === 'ENOENT') throw new DiscoveryError('not_running', 'daemon not running');
    throw new DiscoveryError('not_running', `cannot read ${file}: ${code ?? (e as Error).message}`);
  }
  return parseDaemonInfo(text, file);
}

// ---------------------------------------------------------------------------------------------
// Identity proof (crates/codado-client/src/identity.rs)

const PROOF_CONTEXT = 'codado-daemon-v1';

/** What the daemon owning `token` answers to the challenge `nonce` (hex, as sent). */
export function daemonProof(token: string, nonce: string): string {
  return createHmac('sha256', token).update(PROOF_CONTEXT).update(nonce).digest('hex');
}

/** 32 random bytes as lowercase hex (the daemon accepts 8–64 bytes). */
export function newNonce(): string {
  return randomBytes(32).toString('hex');
}

export function isValidNonce(nonce: string): boolean {
  return nonce.length >= 16 && nonce.length <= 128 && /^[0-9a-fA-F]+$/.test(nonce);
}

function constantTimeEqual(a: string, b: string): boolean {
  const x = Buffer.from(a);
  const y = Buffer.from(b);
  return x.length === y.length && timingSafeEqual(x, y);
}

/**
 * Plain loopback GET (node:http: never proxied, no Origin header, no keep-alive). Resolves with
 * status and body; rejects on transport errors and timeouts.
 */
export function httpGetLocal(port: number, pathAndQuery: string, timeoutMs: number, headers: Record<string, string> = {}): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, path: pathAndQuery, method: 'GET', headers, agent: false, timeout: timeoutMs }, (res) => {
      const chunks: Buffer[] = [];
      let size = 0;
      res.on('data', (c: Buffer) => {
        size += c.length;
        if (size > 1024 * 1024) req.destroy(new Error('response too large'));
        else chunks.push(c);
      });
      res.on('end', () => resolve({ status: res.statusCode ?? 0, body: Buffer.concat(chunks).toString('utf8') }));
      res.on('error', reject);
    });
    req.on('timeout', () => req.destroy(new Error('timed out')));
    req.on('error', reject);
    req.end();
  });
}

/** Challenges the listener on `info.port`; throws DiscoveryError unless it proves it owns the token. */
export async function verifyIdentity(info: Pick<DaemonInfo, 'port' | 'token'>, timeoutMs = 2_000): Promise<void> {
  const nonce = newNonce();
  let res: { status: number; body: string };
  try {
    res = await httpGetLocal(info.port, `/v1/health?nonce=${nonce}`, timeoutMs);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    throw new DiscoveryError('not_running', `daemon at 127.0.0.1:${info.port} did not answer the identity check: ${code ?? (e as Error).message}`);
  }
  if (res.status < 200 || res.status >= 300) {
    throw new DiscoveryError('refused', `daemon at 127.0.0.1:${info.port} refused the identity check (HTTP ${res.status})`);
  }
  let proof: unknown;
  try {
    proof = (JSON.parse(res.body) as { proof?: unknown }).proof;
  } catch {
    proof = undefined;
  }
  if (typeof proof !== 'string') {
    throw new DiscoveryError(
      'refused',
      `the process on 127.0.0.1:${info.port} did not prove it is the codado daemon that wrote daemon.json (an older daemon without identity proofs, or something else); \`codado stop --now\` ends a stale daemon`,
    );
  }
  if (!constantTimeEqual(proof, daemonProof(info.token, nonce))) {
    // Stale daemon.json with something else on the port: starting a daemon fixes that.
    throw new DiscoveryError('not_running', `the process on 127.0.0.1:${info.port} is not the daemon that wrote daemon.json (stale daemon.json?); no credentials were sent`);
  }
}

// ---------------------------------------------------------------------------------------------
// daemon.lock

export type LockState = 'held' | 'free' | 'unknown';

/**
 * Whether a daemon holds `<dir>/daemon.lock` (Rust `File::try_lock`: LockFileEx on Windows, flock on
 * Linux). Node has no locking API, so:
 * - Windows: reading a byte of a file another process has locked fails with EBUSY (lock violation);
 * - Linux: /proc/locks lists every flock with the file's device and inode. The inode is the key;
 *   the device is only a tie-breaker, because the device `stat()` reports is not always the one
 *   /proc/locks prints (btrfs subvolumes, overlayfs and FUSE report an anonymous device, major 0).
 *   Only "no exclusive flock on this inode on any device" is `free`; when the device is anonymous
 *   and nothing matched, the answer is untrustworthy and reported as `unknown`;
 * - otherwise `unknown`.
 *
 * Callers fail open: `discover` treats only `free` as stale, and `unknown` (like `held`) goes on to
 * the WebSocket handshake, because the HMAC identity proof has already passed by then. A wrong
 * `held` can therefore never be worse than the proof; a wrong `free` would shut a healthy daemon out.
 */
export async function daemonLockState(dir: string, platform: NodeJS.Platform = process.platform, procLocks = '/proc/locks'): Promise<LockState> {
  const file = path.join(dir, LOCK_FILE);
  if (platform === 'win32') {
    let fh: fsp.FileHandle;
    try {
      fh = await fsp.open(file, fsConstants.O_RDONLY);
    } catch (e) {
      return (e as NodeJS.ErrnoException).code === 'ENOENT' ? 'free' : 'unknown';
    }
    try {
      await fh.read(Buffer.alloc(1), 0, 1, 0);
      return 'free';
    } catch (e) {
      return (e as NodeJS.ErrnoException).code === 'EBUSY' ? 'held' : 'unknown';
    } finally {
      await fh.close().catch(() => {});
    }
  }
  if (platform === 'linux') {
    let st: import('node:fs').BigIntStats;
    try {
      st = await fsp.stat(file, { bigint: true });
    } catch (e) {
      return (e as NodeJS.ErrnoException).code === 'ENOENT' ? 'free' : 'unknown';
    }
    let table: string;
    try {
      table = await fsp.readFile(procLocks, 'utf8');
    } catch {
      return 'unknown';
    }
    return linuxLockState(table, st.dev, st.ino);
  }
  return 'unknown';
}

/**
 * The Linux verdict for a file with this device and inode, given /proc/locks: `held` for an
 * exclusive flock on the inode (any device), `free` when there is none, and `unknown` when there
 * is none but the file's device is anonymous (major 0: btrfs subvolume, overlayfs, FUSE), where the
 * table may name the file under another device or inode and "nothing matched" proves nothing.
 */
export function linuxLockState(table: string, dev: bigint, ino: bigint): LockState {
  if (procLocksMatch(table, dev, ino) !== 'none') return 'held';
  return devMajorMinor(dev).major === 0n ? 'unknown' : 'free';
}

/** Linux `dev_t` → (major, minor), glibc encoding. */
export function devMajorMinor(dev: bigint): { major: bigint; minor: bigint } {
  const major = ((dev >> 8n) & 0xfffn) | ((dev >> 32n) & ~0xfffn);
  const minor = (dev & 0xffn) | ((dev >> 12n) & ~0xffn);
  return { major, minor };
}

/** How /proc/locks matched a file: same inode and device, same inode only, or not at all. */
export type LockMatch = 'exact' | 'inode' | 'none';

/**
 * Matches an exclusive (WRITE) FLOCK on inode `ino` in /proc/locks. Line format:
 * `1: FLOCK  ADVISORY  WRITE 1234 08:01:5678 0 EOF` (major:minor in hex, inode decimal); blocked
 * waiters (`1: -> FLOCK …`) and POSIX / READ / OFD locks are skipped. `exact` also agrees on the
 * device; `inode` found the inode under another device (see `daemonLockState`). Matching on the inode
 * alone is deliberate: a collision with an unrelated file can only turn `free` into `held`, which
 * defers to the identity proof.
 */
export function procLocksMatch(table: string, dev: bigint, ino: bigint): LockMatch {
  const { major, minor } = devMajorMinor(dev);
  let match: LockMatch = 'none';
  for (const line of table.split('\n')) {
    const m = /^\s*\d+:\s+(?!->)(\S+)\s+\S+\s+(\S+)\s+\S+\s+([0-9a-f]+):([0-9a-f]+):(\d+)\s/i.exec(line);
    if (!m) continue;
    if (m[1] !== 'FLOCK' || m[2] !== 'WRITE') continue;
    if (BigInt(m[5]!) !== ino) continue;
    if (BigInt(`0x${m[3]}`) === major && BigInt(`0x${m[4]}`) === minor) return 'exact';
    match = 'inode';
  }
  return match;
}

/** True when /proc/locks shows an exclusive flock on the file (same inode, any device). */
export function procLocksHolds(table: string, dev: bigint, ino: bigint): boolean {
  return procLocksMatch(table, dev, ino) !== 'none';
}

// ---------------------------------------------------------------------------------------------
// Discovery

/**
 * One discovery attempt: daemon.json → identity proof → lock. Throws DiscoveryError. Only a lock
 * that is positively `free` marks daemon.json stale; `held` and `unknown` go on (the HMAC proof
 * above already showed the listener owns the token).
 */
export async function discover(dir: string = dataDir()): Promise<DaemonInfo> {
  const info = await readDaemonInfo(dir);
  await verifyIdentity(info);
  if ((await daemonLockState(dir)) === 'free') {
    throw new DiscoveryError('not_running', `daemon not running (stale daemon.json: no daemon holds ${path.join(dir, LOCK_FILE)})`);
  }
  return info;
}

// ---------------------------------------------------------------------------------------------
// The codado CLI

export interface BinaryContext {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  /** `process.resourcesPath` of the packaged app (its `bin/` holds the bundled CLI). */
  resourcesPath?: string | null;
  /** `app.isPackaged`. */
  isPackaged?: boolean;
  /** `app.getAppPath()` (apps/desktop in development). */
  appPath?: string | null;
  /** Directory a relative CODADO_BIN is resolved against (default: the process's). Test hook. */
  cwd?: string;
  /** Test hook. */
  isFile?: (p: string) => Promise<boolean>;
}

export interface ResolvedBinary {
  path: string;
  source: 'CODADO_BIN' | 'resources' | 'PATH' | 'repository';
}

async function isExecutableFile(p: string): Promise<boolean> {
  try {
    const st = await fsp.stat(p);
    if (!st.isFile()) return false;
    // Unix: a file without the execute bit cannot be started, and must not shadow a later PATH entry.
    if (process.platform !== 'win32') await fsp.access(p, fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * The codado CLI to start the daemon with: $CODADO_BIN, then `<resources>/bin/codado[.exe]`,
 * then PATH, then (development only) `<repo>/target/release/codado[.exe]`. Null when none exists.
 *
 * The result is always an absolute path, so the file that was checked is the file that gets run
 * (the CLI runs with the data dir as its working directory): a relative CODADO_BIN is resolved
 * against the current directory once, and relative PATH entries are ignored.
 */
export async function resolveCodadoBinary(ctx: BinaryContext = {}): Promise<ResolvedBinary | null> {
  const env = ctx.env ?? process.env;
  const platform = ctx.platform ?? process.platform;
  const p = platform === 'win32' ? path.win32 : path.posix;
  const isFile = ctx.isFile ?? isExecutableFile;
  const exe = platform === 'win32' ? 'codado.exe' : 'codado';

  const configured = env.CODADO_BIN;
  if (configured) {
    const abs = p.isAbsolute(configured) ? configured : p.resolve(ctx.cwd ?? process.cwd(), configured);
    if (await isFile(abs)) return { path: abs, source: 'CODADO_BIN' };
  }
  if (ctx.resourcesPath) {
    const bundled = p.join(ctx.resourcesPath, 'bin', exe);
    if (await isFile(bundled)) return { path: bundled, source: 'resources' };
  }
  const pathVar = env.PATH ?? env.Path ?? '';
  const exts = platform === 'win32' ? ['.exe', '.com'] : [''];
  for (const raw of pathVar.split(platform === 'win32' ? ';' : ':')) {
    const dir = raw.replace(/^"(.*)"$/, '$1');
    // A relative entry would be looked up in this process's cwd but run from another one.
    if (!dir || !p.isAbsolute(dir)) continue;
    for (const ext of exts) {
      const candidate = p.join(dir, `codado${ext}`);
      if (await isFile(candidate)) return { path: candidate, source: 'PATH' };
    }
  }
  if (!ctx.isPackaged && ctx.appPath) {
    // apps/desktop → <repo>/target/release
    const dev = p.join(ctx.appPath, '..', '..', 'target', 'release', exe);
    if (await isFile(dev)) return { path: dev, source: 'repository' };
  }
  return null;
}

export interface SpawnResult {
  /** Exit code of `codado daemon --detach` (null: killed or still running at the timeout). */
  code: number | null;
  /** Its stdout + stderr, trimmed and capped (pid/port/version lines, or the error). */
  output: string;
}

/**
 * Runs `<bin> daemon --detach`, which starts the daemon detached (outside our job object on
 * Windows, its own process group on Unix, inheriting only null stdio) and exits once it is ready.
 */
export function spawnDetachedDaemon(bin: string, opts: { env?: NodeJS.ProcessEnv; cwd?: string; timeoutMs?: number } = {}): Promise<SpawnResult> {
  return runCodado(bin, ['daemon', '--detach'], opts);
}

/**
 * Runs the codado CLI with fixed arguments (never through a shell), capturing its capped output.
 * Resolves on exit, on a spawn error, or after `timeoutMs` (the child is killed; code is null).
 */
export function runCodado(bin: string, args: string[], opts: { env?: NodeJS.ProcessEnv; cwd?: string; timeoutMs?: number } = {}): Promise<SpawnResult> {
  return new Promise((resolve) => {
    let output = '';
    const keep = (b: Buffer) => {
      if (output.length < 4096) output += b.toString('utf8');
    };
    let settled = false;
    const done = (code: number | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({ code, output: output.trim().slice(0, 2000) });
    };
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn(bin, args, {
        cwd: opts.cwd,
        env: opts.env ?? process.env,
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
        shell: false,
      });
    } catch (e) {
      output = (e as Error).message;
      done(null);
      return;
    }
    const timer = setTimeout(() => {
      child.kill();
      done(null);
    }, opts.timeoutMs ?? 20_000);
    child.stdout?.on('data', keep);
    child.stderr?.on('data', keep);
    child.on('error', (e) => {
      output += (e as Error).message;
      done(null);
    });
    child.on('close', (code) => done(code));
  });
}

export interface RestartOptions extends BinaryContext {
  /** Daemon data directory (default: dataDir(env)); the CLI runs there. */
  dir?: string;
  /** `codado stop --now` never takes longer (the CLI itself waits up to 10 s for the lock). */
  timeoutMs?: number;
}

export interface StopResult {
  /** The CLI exited 0: the daemon is gone (or none was running). */
  ok: boolean;
  /** One line fit for a toast: what the CLI said, or why it could not run. */
  message: string;
}

/** The last lines of a CLI's output as one short line. */
function lastLines(output: string, count = 3): string {
  return output
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean)
    .slice(-count)
    .join(' ')
    .slice(0, 500);
}

/**
 * Stops a wedged or unwanted daemon through the CLI: `codado stop --now`. The CLI does the safety
 * checks (the lock is held, daemon.json names a pid, and that pid's image name starts with
 * "codado") before it terminates anything, so this process never kills a pid itself. A refusal or
 * a missing CLI is returned as `message`; the caller reconnects either way.
 */
export async function stopDaemonNow(opts: RestartOptions = {}): Promise<StopResult> {
  const bin = await resolveCodadoBinary(opts);
  if (!bin) return { ok: false, message: 'the codado CLI was not found (set CODADO_BIN, install codado on PATH, or reinstall the app)' };
  const dir = opts.dir ?? dataDir(opts.env, opts.platform);
  await fsp.mkdir(dir, { recursive: true }).catch(() => {});
  const r = await runCodado(bin.path, ['stop', '--now'], { env: opts.env, cwd: dir, timeoutMs: opts.timeoutMs ?? 15_000 });
  const said = lastLines(r.output);
  if (r.code === 0) return { ok: true, message: said || 'the daemon was stopped' };
  if (r.code === null) return { ok: false, message: said || 'stopping the daemon timed out' };
  return { ok: false, message: said || `codado stop --now failed (exit ${r.code})` };
}

/**
 * The codado CLI the app would start a daemon with (`resolveCodadoBinary`) and what
 * `<bin> version --json` says about it; null when there is none or it will not say. Asked anew
 * each time: installing a newer app replaces `resources/bin/codado.exe` under a running app.
 */
export async function inspectInstalledCli(opts: BinaryContext = {}): Promise<InstalledCli | null> {
  const bin = await resolveCodadoBinary(opts);
  if (!bin) return null;
  const r = await runCodado(bin.path, ['version', '--json'], { env: opts.env, timeoutMs: 15_000 });
  const v = r.code === 0 ? parseCliVersion(r.output) : null;
  return v ? { ...v, path: bin.path, source: bin.source } : null;
}

/**
 * Settings' "Restart daemon": `<plan binary> upgrade`, the live hand-off of `codado upgrade` (a new
 * daemon asks the running one to hand off; running turns pause and continue on it), from the plan's
 * binary: a newer installed codado, or the daemon's own file. The CLI waits until the new daemon
 * answers (up to 90 s while running turns reach a step boundary); the link reconnects by itself.
 */
export async function restartWithHandoff(plan: DaemonRestartPlan, opts: RestartOptions = {}): Promise<DaemonRestartResult> {
  if (plan.kind === 'unavailable') return { ok: false, message: plan.reason, plan };
  const dir = opts.dir ?? dataDir(opts.env, opts.platform);
  await fsp.mkdir(dir, { recursive: true }).catch(() => {});
  const r = await runCodado(plan.target.path, ['upgrade'], { env: opts.env, cwd: dir, timeoutMs: opts.timeoutMs ?? 120_000 });
  const said = lastLines(r.output);
  if (r.code === 0) return { ok: true, message: said || 'the daemon was restarted', plan };
  if (r.code === null) return { ok: false, message: said || 'restarting the daemon timed out', plan };
  return { ok: false, message: said || `codado upgrade failed (exit ${r.code})`, plan };
}

export interface EnsureOptions extends BinaryContext {
  dir?: string;
  /** How long to wait for a started daemon to answer. */
  spawnTimeoutMs?: number;
  /** Progress for the connection banner ("Starting the daemon…"). */
  onSpawn?: (bin: ResolvedBinary) => void;
}

/**
 * A live, verified daemon: discovery, else start one and poll until it passes discovery.
 * Throws DiscoveryError with a message fit for the connection banner.
 */
export async function ensureDaemon(opts: EnsureOptions = {}): Promise<DaemonInfo> {
  const dir = opts.dir ?? dataDir(opts.env, opts.platform);
  let firstError: DiscoveryError;
  try {
    return await discover(dir);
  } catch (e) {
    if (!(e instanceof DiscoveryError)) throw e;
    if (e.kind === 'refused') throw e;
    firstError = e;
  }
  const bin = await resolveCodadoBinary(opts);
  if (!bin) {
    throw new DiscoveryError(
      'not_running',
      `${firstError.message}; the codado CLI was not found (set CODADO_BIN, install codado on PATH, or reinstall the app)`,
    );
  }
  opts.onSpawn?.(bin);
  await fsp.mkdir(dir, { recursive: true }).catch(() => {});
  const timeoutMs = opts.spawnTimeoutMs ?? 15_000;
  const started = Date.now();
  let deadline = started + timeoutMs;
  let exit: SpawnResult | null = null;
  const running = spawnDetachedDaemon(bin.path, { env: opts.env, cwd: dir, timeoutMs }).then((r) => {
    exit = r;
    // A failed CLI may have lost a race to a daemon that is still starting: a short grace only.
    if (r.code !== 0) deadline = Math.min(deadline, Date.now() + 3_000);
  });
  let last: Error = firstError;
  while (Date.now() < deadline) {
    await sleep(exit ? 50 : 100);
    try {
      const info = await discover(dir);
      void running;
      return info;
    } catch (e) {
      if (!(e instanceof DiscoveryError)) throw e;
      last = e;
      if (e.kind === 'refused') throw e;
    }
  }
  const r = exit as SpawnResult | null;
  const why = r && r.code !== 0 && r.output ? `: ${r.output.split('\n').slice(-3).join(' ')}` : '';
  throw new DiscoveryError(
    'not_running',
    `no daemon answered ${((Date.now() - started) / 1000).toFixed(1)}s after running \`${bin.path} daemon --detach\`${why}; last error: ${last.message}; logs: ${path.join(dir, 'logs')}`,
  );
}
