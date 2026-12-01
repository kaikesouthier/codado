/**
 * `readImage` (markdown images such as `![](shots/a.png)` in a model's answer): which local files
 * main may read for the page, and reading them. No Electron imports (vitest covers it). Lane "shell".
 *
 * The page names a path and a session cwd as soon as a message renders, without a click, so the
 * rules are conservative:
 * - the cwd must be the cwd of a session the daemon knows (asked by main, not taken from the page);
 * - the path, lexically and after resolving symlinks, must lie inside that cwd (or the daemon's
 *   attachment store); a symlinked folder that leads out of the workspace is refused;
 * - nothing touches the network or a device: the raw path, the resolved path and every symlink
 *   target are checked with `localFsPath` BEFORE they are followed (`fs.realpath` would open the
 *   target, and opening `\\host\share\x.png` authenticates to that host);
 * - only a regular file, at most 15 MB, whose first bytes are a PNG, JPEG, GIF, WebP, BMP, ICO or
 *   AVIF signature (the extension alone proves nothing); inside a workspace it must also have an
 *   image extension;
 * - at most `MAX_CONCURRENT_READS` reads at once (`readLimiter`).
 */
import { promises as fsp } from 'node:fs';
import path from 'node:path';
import { isNetworkPath, localFsPath, resolveLocalFsPath } from './paths';

export const MAX_LOCAL_IMAGE_BYTES = 15 * 1024 * 1024;
export const MAX_CONCURRENT_READS = 4;
const MAX_LINK_HOPS = 32;

export const IMAGE_EXTENSIONS: ReadonlySet<string> = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico', 'avif']);

/** The file-system calls this module makes (tests pass fakes). */
export interface LocalImageFs {
  lstat(p: string): Promise<{ isSymbolicLink(): boolean; isFile(): boolean; isDirectory(): boolean; size: number }>;
  readlink(p: string): Promise<string>;
  /** Up to `max` bytes from the start of the file. */
  readHead(p: string, max: number): Promise<Uint8Array>;
}

export const nodeImageFs: LocalImageFs = {
  lstat: (p) => fsp.lstat(p),
  readlink: (p) => fsp.readlink(p),
  async readHead(p, max) {
    const fh = await fsp.open(p, 'r');
    try {
      // Callers size `max` from the file (`readLocalImage`: its size + 1), so the buffer is about
      // the file's size. Only the bytes read are returned, as an exact-size copy: IPC sends a
      // view's whole backing buffer.
      const buf = Buffer.allocUnsafe(max);
      let off = 0;
      while (off < max) {
        const { bytesRead } = await fh.read(buf, off, max - off, off);
        if (!bytesRead) break;
        off += bytesRead;
      }
      return new Uint8Array(buf.subarray(0, off));
    } finally {
      await fh.close();
    }
  },
};

/** The image type a file's first bytes announce, or null. */
export function sniffImageMime(b: Uint8Array): string | null {
  const at = (i: number, ...bytes: number[]) => bytes.every((x, j) => b[i + j] === x);
  const ascii = (i: number, s: string) => [...s].every((c, j) => b[i + j] === c.charCodeAt(0));
  if (at(0, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return 'image/png';
  if (at(0, 0xff, 0xd8, 0xff)) return 'image/jpeg';
  if (ascii(0, 'GIF87a') || ascii(0, 'GIF89a')) return 'image/gif';
  if (ascii(0, 'RIFF') && ascii(8, 'WEBP')) return 'image/webp';
  if (ascii(0, 'BM') && b.length >= 26) return 'image/bmp';
  if (at(0, 0x00, 0x00, 0x01, 0x00) && b.length >= 22) return 'image/x-icon';
  if (ascii(4, 'ftyp') && (ascii(8, 'avif') || ascii(8, 'avis'))) return 'image/avif';
  return null;
}

/** `\\?\C:\x` / `\??\C:\x` (how Windows hands out some link targets) → `C:\x`; other verbatim forms → null. */
function stripVerbatim(target: string, platform: NodeJS.Platform): string | null {
  if (platform !== 'win32') return target;
  if (/^[\\/][\\/?]\?[\\/]/.test(target) || target.startsWith('\\??\\')) {
    const rest = target.slice(4);
    return /^[A-Za-z]:[\\/]/.test(rest) ? rest : null;
  }
  return target;
}

/**
 * The real path of a local absolute path: every component is `lstat`ed and every symlink (and
 * Windows junction) target is validated with `localFsPath` before it is followed, so no step ever
 * opens a network or device path. Null when a component is missing, a link leads somewhere
 * refused, or there are too many links.
 */
export async function realLocalPath(abs: string, fs: LocalImageFs = nodeImageFs, platform: NodeJS.Platform = process.platform): Promise<string | null> {
  const start = localFsPath(abs, platform);
  if (!start) return null;
  const p = platform === 'win32' ? path.win32 : path.posix;
  let root = p.parse(start).root;
  let rest = start.slice(root.length).split(p.sep).filter(Boolean);
  let cur = root;
  let hops = 0;
  while (rest.length) {
    const comp = rest.shift()!;
    if (comp === '.') continue;
    if (comp === '..') {
      cur = p.dirname(cur);
      continue;
    }
    const next = p.join(cur, comp);
    let st: Awaited<ReturnType<LocalImageFs['lstat']>>;
    try {
      st = await fs.lstat(next);
    } catch {
      return null;
    }
    if (st.isSymbolicLink()) {
      if (++hops > MAX_LINK_HOPS) return null;
      let raw: string;
      try {
        raw = await fs.readlink(next);
      } catch {
        return null;
      }
      const target = stripVerbatim(raw, platform);
      if (target === null || isNetworkPath(target)) return null;
      // A relative target is relative to the link's folder (`cur`); `resolve` keeps an absolute one.
      const local = localFsPath(p.resolve(cur, target), platform);
      if (!local) return null;
      root = p.parse(local).root;
      cur = root;
      rest = [...local.slice(root.length).split(p.sep).filter(Boolean), ...rest];
      continue;
    }
    if (rest.length && !st.isDirectory()) return null;
    cur = next;
  }
  return cur;
}

/** Whether `child` is `root` or lies under it (case-insensitive on Windows). Both normalized absolute. */
export function isInside(child: string, root: string, platform: NodeJS.Platform = process.platform): boolean {
  const p = platform === 'win32' ? path.win32 : path.posix;
  const norm = (s: string) => {
    const t = s.length > p.parse(s).root.length ? s.replace(/[\\/]+$/, '') : s;
    return platform === 'win32' ? t.toLowerCase() : t;
  };
  const c = norm(child);
  const r = norm(root);
  if (c === r) return true;
  return c.startsWith(r.endsWith(p.sep) ? r : r + p.sep);
}

/** The same directory, compared like the file system does (case-insensitive on Windows). */
function samePath(a: string, b: string, platform: NodeJS.Platform): boolean {
  return isInside(a, b, platform) && isInside(b, a, platform);
}

/** Whether `cwd` is one of the daemon's session cwds `known` (compared like the file system does). */
export function knowsCwd(known: readonly string[], cwd: string, platform: NodeJS.Platform = process.platform): boolean {
  const cwdAbs = localFsPath(cwd, platform);
  if (!cwdAbs) return false;
  return known.some((k) => {
    const kAbs = localFsPath(k, platform);
    return !!kAbs && samePath(kAbs, cwdAbs, platform);
  });
}

/**
 * A markdown image source as a file path: a `file:` URL becomes its local path (one naming a
 * host is refused: that is a network share) and a percent-encoded path is decoded
 * (`shots/my%20shot.png`); text that is not valid percent-encoding is kept as written (`100%.png`).
 * Null when refused. Lexical only: the caller still checks the result like any other path.
 */
export function imageSrcPath(src: string, platform: NodeJS.Platform = process.platform): string | null {
  if (/^file:/i.test(src)) {
    let u: URL;
    try {
      u = new URL(src);
    } catch {
      return null;
    }
    if (u.protocol !== 'file:' || (u.hostname && u.hostname.toLowerCase() !== 'localhost')) return null;
    let p: string;
    try {
      p = decodeURIComponent(u.pathname);
    } catch {
      return null;
    }
    if (platform === 'win32') {
      // `/C:/ws/x.png` → `C:\ws\x.png`; anything else (no drive) is refused.
      if (!/^\/[A-Za-z]:\//.test(p)) return null;
      p = p.slice(1).replace(/\//g, '\\');
    }
    return p.includes('\0') ? null : p;
  }
  // Any other scheme (`http:`, `data:`, `C:` is a drive, not a scheme) is not a file path.
  if (/^[a-z][a-z0-9+.-]+:/i.test(src) && !/^[A-Za-z]:[\\/]/.test(src)) return null;
  if (!src.includes('%')) return src;
  try {
    const decoded = decodeURIComponent(src);
    return decoded.includes('\0') ? null : decoded;
  } catch {
    return src;
  }
}

export interface ReadLocalImageOptions {
  /** The session cwds the daemon reports (`DaemonLink.sessionCwds()`); null when unknown. */
  knownCwds: readonly string[] | null;
  /** The daemon's attachment store (`<data>/blobs`), or null. */
  attachmentStore?: string | null;
  fs?: LocalImageFs;
  platform?: NodeJS.Platform;
  maxBytes?: number;
}

export interface LocalImageResult {
  mime: string;
  bytes: Uint8Array;
  /** The real path that was read. */
  path: string;
}

/**
 * Read a local image for the page, or null (refused, missing, too big, not an image). See the
 * module comment for the rules. Never throws.
 */
export async function readLocalImage(rawPath: unknown, rawCwd: unknown, o: ReadLocalImageOptions): Promise<LocalImageResult | null> {
  const fs = o.fs ?? nodeImageFs;
  const platform = o.platform ?? process.platform;
  const max = o.maxBytes ?? MAX_LOCAL_IMAGE_BYTES;
  try {
    if (typeof rawPath !== 'string' || isNetworkPath(rawPath)) return null;
    if (typeof rawCwd === 'string' && isNetworkPath(rawCwd)) return null;
    // As written in markdown: `shots/my%20shot.png`, `file:///C:/ws/x.png`. Every check below
    // runs on the converted path.
    const srcPath = imageSrcPath(rawPath, platform);
    if (srcPath === null || isNetworkPath(srcPath)) return null;
    // The page's cwd counts only when the daemon has a session there.
    const cwdAbs = localFsPath(rawCwd, platform);
    const cwd = cwdAbs && o.knownCwds && knowsCwd(o.knownCwds, cwdAbs, platform) ? cwdAbs : null;
    const store = o.attachmentStore ? localFsPath(o.attachmentStore, platform) : null;
    const abs = resolveLocalFsPath(srcPath, cwd ?? undefined, platform);
    if (!abs) return null;
    // Lexical containment first: nothing outside the allowed roots is ever touched on disk.
    const inCwd = !!cwd && isInside(abs, cwd, platform);
    const inStore = !inCwd && !!store && isInside(abs, store, platform);
    if (!inCwd && !inStore) return null;
    const ext = (platform === 'win32' ? path.win32 : path.posix).extname(abs).slice(1).toLowerCase();
    if (inCwd && !IMAGE_EXTENSIONS.has(ext)) return null;
    const rootReal = await realLocalPath(inCwd ? cwd! : store!, fs, platform);
    const real = rootReal ? await realLocalPath(abs, fs, platform) : null;
    if (!rootReal || !real || !isInside(real, rootReal, platform)) return null;
    const st = await fs.lstat(real);
    if (!st.isFile() || st.size > max || st.size === 0) return null;
    // One byte past the size: more than that means the file grew since `lstat` (past `max`, or
    // still being written); refuse rather than show a cut-off image.
    const limit = Math.min(st.size, max);
    const bytes = await fs.readHead(real, limit + 1);
    if (bytes.byteLength > limit) return null;
    const mime = sniffImageMime(bytes);
    if (!mime) return null;
    return { mime, bytes, path: real };
  } catch {
    return null;
  }
}

/** A small FIFO limiter: at most `limit` tasks run at once; past `maxQueued` waiting, new ones are refused (null). */
export function createLimiter(limit: number, maxQueued = 64) {
  let active = 0;
  const queue: Array<() => void> = [];
  return async function run<T>(fn: () => Promise<T>): Promise<T | null> {
    if (active >= limit) {
      if (queue.length >= maxQueued) return null;
      await new Promise<void>((r) => queue.push(r));
    }
    active++;
    try {
      return await fn();
    } finally {
      active--;
      queue.shift()?.();
    }
  };
}
