/**
 * The in-app updater (docs/UPDATES_PLAN.md). Checks the newest published release at start-up and
 * every few hours (while Settings allows) and on "Check now"; on the user's click (`install`, and
 * nothing else) checks that the release's SHA256SUMS.txt is signed by codado's release key
 * (update-signature.ts: SHA256SUMS.txt.sig, a key built into this app), downloads the file this
 * install needs, checks it against those sums (size and SHA-256, as it arrives and again on disk
 * right before it is used), then installs:
 * - Windows: the NSIS installer, detached and silent (`/S /currentuser --updated --force-run`), and
 *   the app quits; the installer closes what is left of it and starts the new version;
 * - AppImage: the file replaces `$APPIMAGE` by rename (downloaded next to it), and the app relaunches;
 * - .deb: the package stays verified in Downloads with the `apt` command that installs it.
 * The new app hands the running daemon over (`codado upgrade`, main.ts) and reads
 * `update-pending.json` to tell the user what happened.
 *
 * No Electron imports: main passes `net.fetch`, the installer launch and the relaunch in, and vitest
 * drives the class against a local fake release server. Lane "shell".
 */
import { createHash } from 'node:crypto';
import { constants as fsConstants, createReadStream, promises as fsp } from 'node:fs';
import path from 'node:path';
import type { UpdateInstallResult, UpdateMethod, UpdateRelease, UpdateState } from '../src/lib/ipc-contract';
import { writeFileAtomic } from './settings';
import { BUILT_IN_KEYS, MAX_SIG, SIG_FILE, verifySums } from './update-signature';
import { isAllowedUrl, isNewer, originOf, parseRelease, parseSums, pickAsset, sigAsset, sumsAsset, UpdateError, type InstallKind, type InstallTarget, type Release, type ReleaseAsset } from './updates';

export type FetchLike = (url: string, init?: RequestInit) => Promise<Response>;

export interface UpdaterOptions {
  currentVersion: string;
  /** `feedUrl()` of updates.ts. */
  feedUrl: string;
  /** `net.fetch` in the app (Chromium's stack: the system proxy applies); global fetch in tests. */
  fetch: FetchLike;
  target: InstallTarget;
  /** `process.arch`. */
  arch: string;
  /** Where the Windows installer is downloaded (a folder of its own under the temp dir). */
  workDir: string;
  /** Where a .deb is left for the user (Downloads). */
  downloadsDir: string;
  /** `<userData>/update-pending.json`. */
  pendingFile: string;
  /** Whether checks run by themselves now (packaged app, Settings' switch). Asked at every tick. */
  automatic(): boolean;
  onState(state: UpdateState): void;
  log(message: string): void;
  /** Windows: start the installer detached (it outlives this app). */
  launchInstaller(file: string, args: string[]): Promise<void>;
  /** Quit the app (the installer then replaces it). */
  quit(): void;
  /** AppImage: start `execPath` once this app has quit, and quit. */
  relaunch(execPath: string): void;
  /**
   * Tests only: the release keys a signature must come from. main.ts never sets it: the app trusts
   * only the keys built into it (release-keys.json), and nothing at run time changes that.
   */
  releaseKeys?: readonly string[];
  now?(): number;
  /** First automatic check after start-up (default 15 s). */
  startupDelayMs?: number;
  /** Between automatic checks (default 6 h). */
  intervalMs?: number;
  /** A request (or a download that stops sending) is given up after this long (default 30 s). */
  timeoutMs?: number;
  /** Delay between answering the click and quitting, so the answer reaches the window (default 400 ms). */
  quitDelayMs?: number;
}

/** `update-pending.json`: written right before an install, read (and deleted) by the next start. */
export interface PendingUpdate {
  from: string;
  to: string;
  kind: InstallKind;
  at: number;
}

const MAX_JSON = 2 * 1024 * 1024;
const MAX_SUMS = 256 * 1024;
const MAX_FILE = 2 * 1024 * 1024 * 1024;
const MAX_REDIRECTS = 5;
const HOUR = 3_600_000;

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** Errors a virus scanner causes on Windows while it reads a file that was just written. */
const BUSY = new Set(['EPERM', 'EBUSY', 'EACCES']);

/**
 * `rename`, tried again for about 3 s while the file is busy: on Windows a scanner opens a freshly
 * downloaded installer, and the move fails (EPERM / EBUSY) until it lets go.
 */
export async function renameWhenFree(from: string, to: string, tries = 30, delayMs = 100): Promise<void> {
  for (let i = 1; ; i++) {
    try {
      await fsp.rename(from, to);
      return;
    } catch (e) {
      if (i >= tries || !BUSY.has((e as NodeJS.ErrnoException).code ?? '')) throw e;
      await new Promise((r) => setTimeout(r, delayMs));
    }
  }
}

/** Removes a file, with the same patience as renameWhenFree (fs.rm retries EBUSY and EPERM itself). */
const removeFile = (file: string) => fsp.rm(file, { force: true, maxRetries: 30, retryDelay: 100 });

/** `'…'` for a POSIX shell. */
export function shellQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

/**
 * The command that installs a downloaded .deb. It checks the file again as root, on a copy only
 * root can change, right before apt reads it: the file waited in Downloads, which any program of
 * this user can rewrite.
 */
export function debInstallCommand(file: string, sha256: string): string {
  if (!/^[0-9a-f]{64}$/.test(sha256)) throw new UpdateError('not a SHA-256');
  const script = `d=$(mktemp -d) && cp -- "$1" "$d/codado.deb" && echo "${sha256}  $d/codado.deb" | sha256sum -c --quiet - && apt install "$d/codado.deb"; s=$?; rm -rf "$d"; exit $s`;
  return `sudo sh -c '${script}' sh ${shellQuote(file)}`;
}

/** Throws unless the file on disk has `sha256`. */
async function checkOnDisk(file: string, name: string, sha256: string): Promise<void> {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(file)) hash.update(chunk as Buffer);
  if (hash.digest('hex') !== sha256) throw new UpdateError(`${name} changed on disk after it was downloaded`);
}

/** The installer's switches: silent, this user (all-users installs are `manual`), an update, start the app after. */
export function installerArgs(): string[] {
  return ['/S', '/currentuser', '--updated', '--force-run'];
}

export class Updater {
  private state: UpdateState;
  private release: Release | null = null;
  private checking: Promise<UpdateState> | null = null;
  private installing: Promise<UpdateInstallResult> | null = null;
  private timers: Array<ReturnType<typeof setTimeout>> = [];
  private lastEmit = 0;
  /** What the new app's daemon hand-off did (noteDaemon), once it is known. */
  private daemonOutcome: string | null = null;
  private readonly now: () => number;

  constructor(private readonly o: UpdaterOptions) {
    this.now = o.now ?? Date.now;
    this.state = {
      current: o.currentVersion,
      method: o.target.kind as UpdateMethod,
      phase: 'idle',
      progress: null,
      available: null,
      checkedAt: null,
      error: null,
      downloaded: null,
      updated: null,
      automatic: o.automatic(),
    };
  }

  getState(): UpdateState {
    return { ...this.state, automatic: this.o.automatic() };
  }

  // -- lifecycle -------------------------------------------------------------------------------

  /** Read what a previous run left (`update-pending.json`), then schedule the automatic checks. */
  async start(): Promise<void> {
    await this.readPending();
    const tick = () => {
      if (this.o.automatic()) void this.check();
    };
    const first = setTimeout(tick, this.o.startupDelayMs ?? 15_000);
    const every = setInterval(tick, this.o.intervalMs ?? 6 * HOUR);
    first.unref?.();
    every.unref?.();
    this.timers.push(first, every);
  }

  stop(): void {
    for (const t of this.timers) clearTimeout(t);
    this.timers = [];
  }

  /** Settings changed: turning the checks on after a long pause checks now. */
  settingsChanged(): void {
    const automatic = this.o.automatic();
    const stale = this.state.checkedAt === null || this.now() - this.state.checkedAt > (this.o.intervalMs ?? 6 * HOUR);
    if (automatic !== this.state.automatic) this.set({ automatic });
    if (automatic && stale && this.state.phase === 'idle') void this.check();
  }

  /** The new app's hand-off of the daemon finished (main.ts `upgradeOlderDaemon`): say what happened. */
  noteDaemon(outcome: string): void {
    // It may come before `update-pending.json` has been read: kept for that.
    this.daemonOutcome ??= outcome;
    if (this.state.updated && this.state.updated.daemon === null) this.set({ updated: { ...this.state.updated, daemon: this.daemonOutcome } });
  }

  dismissNotice(): void {
    if (this.state.updated) this.set({ updated: null });
  }

  private async readPending(): Promise<void> {
    let pending: PendingUpdate;
    try {
      pending = JSON.parse(await fsp.readFile(this.o.pendingFile, 'utf8')) as PendingUpdate;
    } catch {
      return;
    }
    await fsp.rm(this.o.pendingFile, { force: true }).catch(() => {});
    if (typeof pending?.from !== 'string' || typeof pending.to !== 'string') return;
    const current = this.o.currentVersion;
    if (pending.to === current) {
      this.o.log(`updated from ${pending.from} to ${current}`);
      this.set({ updated: { from: pending.from, to: current, ok: true, daemon: this.daemonOutcome } });
    } else if (pending.from === current && pending.kind !== 'deb') {
      // The installer ran (or was meant to) and this is still the old version.
      this.o.log(`the update to ${pending.to} did not install`);
      this.set({ updated: { from: current, to: pending.to, ok: false, daemon: null }, error: `The update to ${pending.to} didn't install; this is still ${current}.` });
    }
  }

  // -- checking -------------------------------------------------------------------------------

  /** Ask for the newest release. Concurrent calls share one request; never rejects. */
  check(): Promise<UpdateState> {
    if (this.installing) return Promise.resolve(this.getState());
    this.checking ??= this.runCheck().finally(() => {
      this.checking = null;
    });
    return this.checking;
  }

  private async runCheck(): Promise<UpdateState> {
    this.set({ phase: 'checking' });
    try {
      const res = await this.get(this.o.feedUrl, { Accept: 'application/vnd.github+json', 'X-GitHub-Api-Version': '2022-11-28' });
      if (res.status === 404) throw new UpdateError(`no codado release is published at ${originOf(this.o.feedUrl)} yet`);
      if (res.status === 403 || res.status === 429) throw new UpdateError(`${originOf(this.o.feedUrl)} refused the check for now (HTTP ${res.status}); try again later`);
      if (!res.ok) throw new UpdateError(`${originOf(this.o.feedUrl)} answered HTTP ${res.status}`);
      const text = await this.readText(res, MAX_JSON, 'the release list');
      let json: unknown;
      try {
        json = JSON.parse(text);
      } catch {
        throw new UpdateError('the update server answered something that is not a release');
      }
      const release = parseRelease(json);
      this.release = release;
      const available = isNewer(release.version, this.o.currentVersion) ? this.view(release) : null;
      // A .deb downloaded for another version is no longer the one to install.
      const downloaded = this.state.downloaded && available && this.state.downloaded.path.includes(`codado-${available.version}-`) ? this.state.downloaded : null;
      this.o.log(available ? `codado ${available.version} is available (this is ${this.o.currentVersion})` : `no newer release (latest: ${release.version})`);
      this.set({ phase: 'idle', available, checkedAt: this.now(), error: null, downloaded });
    } catch (e) {
      this.o.log(`update check failed: ${message(e)}`);
      this.set({ phase: 'idle', error: `Couldn't check for updates: ${message(e)}` });
    }
    return this.getState();
  }

  private view(r: Release): UpdateRelease {
    const file = pickAsset(r, this.o.target.kind, this.o.arch);
    return { version: r.version, name: r.name, notes: r.notes, page: r.page, publishedAt: r.publishedAt, file: file ? { name: file.name, size: file.size } : null };
  }

  // -- installing -----------------------------------------------------------------------------

  /** The user's click. Never rejects; concurrent clicks share one install. */
  install(): Promise<UpdateInstallResult> {
    this.installing ??= this.runInstall().finally(() => {
      this.installing = null;
    });
    return this.installing;
  }

  private fail(why: string): UpdateInstallResult {
    this.o.log(`update not installed: ${why}`);
    this.set({ phase: 'idle', progress: null, error: why });
    return { ok: false, message: why };
  }

  private async runInstall(): Promise<UpdateInstallResult> {
    if (this.checking) await this.checking;
    const kind = this.o.target.kind;
    const release = this.release;
    if (!release || !isNewer(release.version, this.o.currentVersion)) return this.fail('No newer version is known. Check for updates first.');
    if (kind === 'manual') {
      return this.fail(
        this.o.target.perMachine
          ? 'codado is installed for all users, and updates that need administrator rights are installed by hand until installers are code-signed: download the new version from the release page.'
          : "This copy of codado can't update itself: download the new version from the release page.",
      );
    }
    const asset = pickAsset(release, kind, this.o.arch);
    if (!asset?.url) return this.fail(`The ${release.version} release has no file for this computer yet.`);
    const sums = sumsAsset(release);
    if (!sums?.url) return this.fail(`The ${release.version} release has no SHA256SUMS.txt, so its download can't be checked. Download it from the release page.`);
    const sig = sigAsset(release);
    if (!sig?.url) return this.fail(`The ${release.version} release is not signed (it has no ${SIG_FILE}), so codado won't install it.`);
    const keys = this.o.releaseKeys ?? BUILT_IN_KEYS;
    if (keys.length === 0) return this.fail("This copy of codado has no release key built in, so it can't check an update: download the new version from the release page.");

    let dest: string;
    let part: string;
    let expected: string;
    try {
      if (kind === 'appimage') {
        const appImage = this.o.target.appImage!;
        const dir = path.dirname(appImage);
        // Only a regular file of this user's is replaced (never a link, never someone else's).
        const st = await fsp.lstat(appImage).catch(() => null);
        if (!st?.isFile() || (process.getuid && st.uid !== process.getuid())) {
          return this.fail(`${appImage} is not an AppImage file of yours, so codado won't replace it. Download the new AppImage from the release page.`);
        }
        try {
          await fsp.access(dir, fsConstants.W_OK);
        } catch {
          return this.fail(`codado can't write to ${dir}, where its AppImage is. Download the new AppImage from the release page.`);
        }
        dest = appImage;
        part = path.join(dir, `.${asset.name}.part`);
      } else {
        const dir = kind === 'deb' ? this.o.downloadsDir : this.o.workDir;
        await fsp.mkdir(dir, { recursive: true });
        dest = path.join(dir, asset.name);
        part = `${dest}.part`;
      }
    } catch (e) {
      return this.fail(`Couldn't prepare the download: ${message(e)}`);
    }

    this.set({ phase: 'downloading', progress: { received: 0, total: asset.size }, error: null });
    try {
      expected = await this.expectedSum(sums.url, sig.url, release.version, asset.name, keys);
      await this.download(asset, part, expected);
      this.set({ phase: 'verifying', progress: null });
      await checkOnDisk(part, asset.name, expected);
    } catch (e) {
      await removeFile(part).catch(() => {});
      return this.fail(`The update wasn't installed: ${message(e)}`);
    }

    this.set({ phase: 'installing' });
    try {
      if (kind === 'deb') {
        await renameWhenFree(part, dest);
        const command = debInstallCommand(dest, expected);
        await this.writePending(release.version, kind);
        this.set({ phase: 'idle', downloaded: { path: dest, command } });
        return { ok: true, message: `Downloaded and checked. Install it with: ${command}` };
      }
      if (kind === 'appimage') {
        await fsp.chmod(part, 0o755);
        await renameWhenFree(part, dest);
        await this.writePending(release.version, kind);
        this.o.log(`AppImage replaced with ${release.version}; relaunching`);
        setTimeout(() => this.o.relaunch(dest), this.o.quitDelayMs ?? 400);
        return { ok: true, message: `Restarting on ${release.version}…` };
      }
      await removeFile(dest);
      await renameWhenFree(part, dest);
      // Once more right before it starts: the file sat in a folder this user can write to.
      await checkOnDisk(dest, asset.name, expected);
      await this.writePending(release.version, kind);
      const args = installerArgs();
      this.o.log(`starting the installer: ${dest} ${args.join(' ')}`);
      await this.o.launchInstaller(dest, args);
      setTimeout(() => this.o.quit(), this.o.quitDelayMs ?? 400);
      return { ok: true, message: `Installing ${release.version}; codado restarts in a moment.` };
    } catch (e) {
      await removeFile(part).catch(() => {});
      await removeFile(this.o.pendingFile).catch(() => {});
      return this.fail(`The update wasn't installed: ${message(e)}`);
    }
  }

  private async writePending(to: string, kind: InstallKind): Promise<void> {
    const pending: PendingUpdate = { from: this.o.currentVersion, to, kind, at: this.now() };
    writeFileAtomic(this.o.pendingFile, `${JSON.stringify(pending)}\n`);
  }

  /**
   * The SHA-256 SHA256SUMS.txt lists for `name`, once its signature checks out: the sums are
   * downloaded once, and the bytes checked are the bytes read.
   */
  private async expectedSum(sumsUrl: string, sigUrl: string, version: string, name: string, keys: readonly string[]): Promise<string> {
    const res = await this.get(sumsUrl);
    if (!res.ok) throw new UpdateError(`SHA256SUMS.txt could not be downloaded (HTTP ${res.status})`);
    const sums = await this.readBytes(res, MAX_SUMS, 'SHA256SUMS.txt');
    const sigRes = await this.get(sigUrl);
    if (!sigRes.ok) throw new UpdateError(`${SIG_FILE} could not be downloaded (HTTP ${sigRes.status})`);
    const sig = (await this.readBytes(sigRes, MAX_SIG, SIG_FILE)).toString('utf8');
    const auth = verifySums(sums, sig, version, keys);
    this.o.log(`signature: ${auth.detail}`);
    if (!auth.ok) throw new UpdateError(auth.detail);
    const sum = parseSums(sums.toString('utf8')).get(name);
    if (!sum) throw new UpdateError(`SHA256SUMS.txt has no line for ${name}`);
    return sum;
  }

  /** Streams `asset` into `file`, hashing as it arrives; throws unless size and SHA-256 match. */
  private async download(asset: ReleaseAsset, file: string, sha256: string): Promise<void> {
    const ctl = new AbortController();
    const timeoutMs = this.o.timeoutMs ?? 30_000;
    let idle = setTimeout(() => ctl.abort(), timeoutMs);
    const poke = () => {
      clearTimeout(idle);
      idle = setTimeout(() => ctl.abort(), timeoutMs);
    };
    // A new file of our own: never one someone left (or linked) at that name.
    await removeFile(file);
    const out = await fsp.open(file, 'wx', 0o600);
    try {
      const res = await this.get(asset.url!, {}, ctl.signal);
      if (!res.ok || !res.body) throw new UpdateError(`the download failed (HTTP ${res.status})`);
      const announced = Number(res.headers.get('content-length'));
      const total = asset.size ?? (Number.isSafeInteger(announced) && announced > 0 ? announced : null);
      if (asset.size !== null && Number.isSafeInteger(announced) && announced > 0 && announced !== asset.size) {
        throw new UpdateError(`the server announced ${announced} bytes for ${asset.name}, the release says ${asset.size}`);
      }
      const limit = Math.min(total ?? MAX_FILE, MAX_FILE);
      const hash = createHash('sha256');
      let received = 0;
      const reader = res.body.getReader();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        poke();
        received += value.byteLength;
        if (received > limit) {
          await reader.cancel().catch(() => {});
          throw new UpdateError(`${asset.name} is larger than the release says`);
        }
        hash.update(value);
        await out.write(value);
        this.progress(received, total);
      }
      if (asset.size !== null && received !== asset.size) throw new UpdateError(`${asset.name} arrived incomplete (${received} of ${asset.size} bytes)`);
      const got = hash.digest('hex');
      if (got !== sha256) throw new UpdateError(`${asset.name} does not match SHA256SUMS.txt (got ${got.slice(0, 12)}…, expected ${sha256.slice(0, 12)}…)`);
      this.o.log(`downloaded ${asset.name}: ${received} bytes, SHA-256 matches SHA256SUMS.txt`);
    } catch (e) {
      if (ctl.signal.aborted) throw new UpdateError(`the download of ${asset.name} stalled`);
      throw e;
    } finally {
      clearTimeout(idle);
      await out.close().catch(() => {});
    }
  }

  private progress(received: number, total: number | null): void {
    const t = this.now();
    if (t - this.lastEmit < 200 && received !== total) {
      this.state = { ...this.state, progress: { received, total } };
      return;
    }
    this.lastEmit = t;
    this.set({ progress: { received, total } });
  }

  // -- HTTP -----------------------------------------------------------------------------------

  /**
   * GET following at most 5 redirects, each to an allowed address (https, or http to this
   * computer). A fetch that hides redirects (an opaque one) is asked again following them, and its
   * final address is checked when it says.
   */
  private async get(url: string, headers: Record<string, string> = {}, signal?: AbortSignal): Promise<Response> {
    const ctl = signal ? null : new AbortController();
    const timer = ctl ? setTimeout(() => ctl.abort(), this.o.timeoutMs ?? 30_000) : undefined;
    const init = (redirect: RequestRedirect): RequestInit => ({
      method: 'GET',
      redirect,
      headers: { 'User-Agent': `codado-desktop/${this.o.currentVersion}`, ...headers },
      signal: signal ?? ctl!.signal,
    });
    try {
      let at = url;
      for (let hop = 0; ; hop++) {
        if (!isAllowedUrl(at)) throw new UpdateError(`refusing ${originOf(at)}: updates are only downloaded over https`);
        let res: Response;
        try {
          res = await this.o.fetch(at, init('manual'));
        } catch (e) {
          if ((signal ?? ctl!.signal).aborted) throw new UpdateError(`${originOf(at)} did not answer in time`);
          throw new UpdateError(`cannot reach ${originOf(at)}: ${message(e)}`);
        }
        if (res.type === 'opaqueredirect' || res.status === 0) {
          res = await this.o.fetch(at, init('follow'));
          if (res.url && !isAllowedUrl(res.url)) throw new UpdateError(`refusing ${originOf(res.url)}: updates are only downloaded over https`);
          return res;
        }
        const location = res.status >= 300 && res.status < 400 ? res.headers.get('location') : null;
        if (!location) return res;
        await res.body?.cancel().catch(() => {});
        if (hop >= MAX_REDIRECTS) throw new UpdateError(`too many redirects from ${originOf(url)}`);
        at = new URL(location, at).toString();
      }
    } finally {
      clearTimeout(timer);
    }
  }

  /** The body as UTF-8, refusing more than `max` bytes. */
  private async readText(res: Response, max: number, what: string): Promise<string> {
    return (await this.readBytes(res, max, what)).toString('utf8');
  }

  /** The body, refusing more than `max` bytes. */
  private async readBytes(res: Response, max: number, what: string): Promise<Buffer> {
    if (!res.body) return Buffer.alloc(0);
    const reader = res.body.getReader();
    const chunks: Uint8Array[] = [];
    let size = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > max) {
        await reader.cancel().catch(() => {});
        throw new UpdateError(`${what} is too large`);
      }
      chunks.push(value);
    }
    return Buffer.concat(chunks);
  }

  // -- state ----------------------------------------------------------------------------------

  private set(patch: Partial<UpdateState>): void {
    this.state = { ...this.state, ...patch, automatic: this.o.automatic() };
    this.o.onState(this.getState());
  }
}
