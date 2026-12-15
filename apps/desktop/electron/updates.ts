/**
 * Releases and their files for the in-app updater (docs/UPDATES_PLAN.md): versions, the release
 * JSON GitHub serves, which file this install needs, and `SHA256SUMS.txt`. Pure (no Electron, no
 * network; electron/updater.ts does the I/O), so vitest covers it. The file names are a contract
 * with the release workflow (docs/VERSIONING.md "Release files and updates"). Lane "shell".
 */
import path from 'node:path';

/** The newest published release (drafts and pre-releases never show here). */
export const DEFAULT_FEED_URL = 'https://api.github.com/repos/kaikesouthier/codado/releases/latest';
/** Release pages are built from the version, never taken from the feed's `html_url`. */
export const RELEASES_PAGE = 'https://github.com/kaikesouthier/codado/releases';
/** Replaces DEFAULT_FEED_URL (tests' fake server, a mirror). A local-launch hook, like CODADO_BIN. */
export const FEED_URL_ENV = 'CODADO_UPDATE_URL';
export const SUMS_FILE = 'SHA256SUMS.txt';

export class UpdateError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'UpdateError';
  }
}

// ---------------------------------------------------------------------------------------------
// Versions (semver precedence; crates/codado/src/update.rs has the same rules)

export interface SemVer {
  major: number;
  minor: number;
  patch: number;
  pre: string[];
}

const NUM = /^(0|[1-9]\d*)$/;
const PRE_ID = /^[0-9A-Za-z-]+$/;

/** `1.2.3`, `v1.2.3-rc.1+build`; null for anything else. */
export function parseVersion(s: string): SemVer | null {
  const t = s.trim().replace(/^v/, '');
  const [corePre = ''] = t.split('+');
  const dash = corePre.indexOf('-');
  const core = dash >= 0 ? corePre.slice(0, dash) : corePre;
  const pre = dash >= 0 ? corePre.slice(dash + 1).split('.') : [];
  const parts = core.split('.');
  if (parts.length !== 3 || !parts.every((p) => NUM.test(p))) return null;
  if (dash >= 0 && !pre.every((p) => PRE_ID.test(p))) return null;
  const [major, minor, patch] = parts.map(Number) as [number, number, number];
  if (![major, minor, patch].every(Number.isSafeInteger)) return null;
  return { major, minor, patch, pre };
}

/** < 0, 0, > 0 like a comparator; unparsable versions compare equal (never "newer"). */
export function compareVersions(a: string, b: string): number {
  const x = parseVersion(a);
  const y = parseVersion(b);
  if (!x || !y) return 0;
  for (const k of ['major', 'minor', 'patch'] as const) if (x[k] !== y[k]) return x[k] < y[k] ? -1 : 1;
  if (!x.pre.length || !y.pre.length) return x.pre.length === y.pre.length ? 0 : x.pre.length ? -1 : 1;
  for (let i = 0; i < Math.min(x.pre.length, y.pre.length); i++) {
    const p = x.pre[i]!;
    const q = y.pre[i]!;
    if (p === q) continue;
    const pn = NUM.test(p);
    const qn = NUM.test(q);
    if (pn && qn) return Number(p) < Number(q) ? -1 : 1;
    if (pn !== qn) return pn ? -1 : 1;
    return p < q ? -1 : 1;
  }
  return x.pre.length === y.pre.length ? 0 : x.pre.length < y.pre.length ? -1 : 1;
}

export function isNewer(candidate: string, current: string): boolean {
  return parseVersion(candidate) !== null && parseVersion(current) !== null && compareVersions(candidate, current) > 0;
}

/** "0.6.0" from a parsed version. */
export function formatVersion(v: SemVer): string {
  return `${v.major}.${v.minor}.${v.patch}${v.pre.length ? `-${v.pre.join('.')}` : ''}`;
}

// ---------------------------------------------------------------------------------------------
// Addresses

function isLoopbackHost(host: string): boolean {
  const h = host.replace(/^\[|\]$/g, '').toLowerCase();
  return h === 'localhost' || h === '::1' || /^127(\.\d{1,3}){3}$/.test(h);
}

/** `https:`, or `http:` to this computer (a test server). Never credentials in the URL. */
export function isAllowedUrl(raw: string): boolean {
  let u: URL;
  try {
    u = new URL(raw);
  } catch {
    return false;
  }
  if (u.username || u.password) return false;
  return u.protocol === 'https:' || (u.protocol === 'http:' && isLoopbackHost(u.hostname));
}

/** The address to ask: `CODADO_UPDATE_URL` or the default. Throws for a refused override. */
export function feedUrl(env: NodeJS.ProcessEnv = process.env): string {
  const raw = env[FEED_URL_ENV]?.trim();
  if (!raw) return DEFAULT_FEED_URL;
  if (!isAllowedUrl(raw)) throw new UpdateError(`${FEED_URL_ENV} must be an https:// address (http:// only to this computer)`);
  return raw;
}

/** `https://api.github.com` for messages: never a path or a query. */
export function originOf(raw: string): string {
  try {
    return new URL(raw).origin;
  } catch {
    return 'the update server';
  }
}

// ---------------------------------------------------------------------------------------------
// The release

export interface ReleaseAsset {
  name: string;
  size: number | null;
  /** Download address; null when missing or not an allowed address. */
  url: string | null;
}

export interface Release {
  version: string;
  tag: string;
  name: string;
  /** Release notes (Markdown), capped. */
  notes: string;
  /** The release page on GitHub, built from the tag (never the feed's `html_url`). */
  page: string | null;
  /** Epoch ms, or null. */
  publishedAt: number | null;
  assets: ReleaseAsset[];
}

const MAX_NOTES = 20_000;
const MAX_ASSETS = 50;
const ASSET_NAME = /^[A-Za-z0-9][A-Za-z0-9._+-]{0,199}$/;

const str = (v: unknown, max: number): string => (typeof v === 'string' ? v.slice(0, max) : '');

/** A GitHub release object (`releases/latest`), checked field by field. Throws UpdateError. */
export function parseRelease(raw: unknown): Release {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new UpdateError('the update server answered something that is not a release');
  const r = raw as Record<string, unknown>;
  const tag = str(r.tag_name, 100);
  if (r.draft === true || r.prerelease === true) throw new UpdateError(`the update server named a draft or pre-release (${tag})`);
  const v = parseVersion(tag);
  if (!v) throw new UpdateError(`the latest release's tag is not a version: ${JSON.stringify(tag)}`);
  const published = typeof r.published_at === 'string' ? Date.parse(r.published_at) : NaN;
  const assets: ReleaseAsset[] = [];
  for (const a of Array.isArray(r.assets) ? r.assets.slice(0, MAX_ASSETS) : []) {
    if (!a || typeof a !== 'object') continue;
    const o = a as Record<string, unknown>;
    const name = str(o.name, 200);
    if (!ASSET_NAME.test(name)) continue;
    const url = str(o.browser_download_url, 2000);
    const size = typeof o.size === 'number' && Number.isSafeInteger(o.size) && o.size >= 0 ? o.size : null;
    assets.push({ name, size, url: url && isAllowedUrl(url) ? url : null });
  }
  return {
    version: formatVersion(v),
    tag,
    name: str(r.name, 200) || `codado ${formatVersion(v)}`,
    notes: str(r.body, MAX_NOTES),
    page: `${RELEASES_PAGE}/tag/${encodeURIComponent(tag)}`,
    publishedAt: Number.isFinite(published) ? published : null,
    assets,
  };
}

// ---------------------------------------------------------------------------------------------
// This install, and the file it needs

/**
 * How this copy of the app updates:
 * - `nsis`: Windows, the per-user NSIS installer, run silently. An all-users install (Program
 *   Files) is `manual` until installers are code-signed: updating it means elevating an installer
 *   that waited in a folder any program of this user can write to;
 * - `appimage`: Linux AppImage (`$APPIMAGE`, trusted only from inside the AppImage), replaced in place;
 * - `deb`: Linux `.deb` install (`/opt/codado`), downloaded and verified; the user runs apt;
 * - `manual`: anything else (a development build, macOS, an unpacked copy): the release page.
 */
export type InstallKind = 'nsis' | 'appimage' | 'deb' | 'manual';

export interface InstallContext {
  platform: NodeJS.Platform;
  arch: string;
  isPackaged: boolean;
  /** `process.execPath`. */
  execPath: string;
  env: NodeJS.ProcessEnv;
}

export interface InstallTarget {
  kind: InstallKind;
  /** `appimage`: the AppImage file to replace. */
  appImage?: string;
  /** The app runs from Program Files (an all-users install): `manual`, see `InstallKind`. */
  perMachine?: boolean;
}

function under(file: string, dir: string | undefined, win: boolean): boolean {
  if (!dir) return false;
  const p = win ? path.win32 : path.posix;
  const rel = p.relative(win ? dir.toLowerCase() : dir, win ? file.toLowerCase() : file);
  return !!rel && !rel.startsWith('..') && !p.isAbsolute(rel);
}

export function installTarget(ctx: InstallContext): InstallTarget {
  if (!ctx.isPackaged) return { kind: 'manual' };
  if (ctx.platform === 'win32') {
    const perMachine = under(ctx.execPath, ctx.env.ProgramFiles, true) || under(ctx.execPath, ctx.env['ProgramFiles(x86)'], true) || under(ctx.execPath, ctx.env.ProgramW6432, true);
    return perMachine ? { kind: 'manual', perMachine: true } : { kind: 'nsis', perMachine: false };
  }
  if (ctx.platform === 'linux') {
    // `$APPIMAGE` counts only inside codado's own AppImage: a copy started from another AppImage
    // app's terminal inherits that app's `$APPIMAGE`, and must never replace it.
    const appImage = ctx.env.APPIMAGE;
    const appDir = ctx.env.APPDIR;
    const inside = !!appDir && path.posix.isAbsolute(appDir) && ctx.execPath.startsWith(`${appDir.replace(/\/+$/, '')}/`);
    if (appImage && inside && path.posix.isAbsolute(appImage) && /codado[^/]*\.appimage$/i.test(path.posix.basename(appImage))) return { kind: 'appimage', appImage };
    // electron-builder's deb installs into /opt/<productName>.
    if (ctx.execPath.startsWith('/opt/codado/')) return { kind: 'deb' };
  }
  return { kind: 'manual' };
}

/** electron-builder's arch names: x64 is `x64` in the installer, `x86_64` in the AppImage, `amd64` in the deb. */
function archNames(kind: InstallKind, arch: string): string[] {
  if (arch === 'x64') return kind === 'nsis' ? ['x64'] : kind === 'appimage' ? ['x86_64'] : ['amd64'];
  if (arch === 'arm64') return ['arm64'];
  return [];
}

/** The file name this install needs from release `version`, or null (manual, or an unknown arch). */
export function assetNames(kind: InstallKind, version: string, arch: string): string[] {
  const names = archNames(kind, arch);
  if (kind === 'nsis') return names.map((a) => `codado-${version}-win-${a}.exe`);
  if (kind === 'appimage') return names.map((a) => `codado-${version}-linux-${a}.AppImage`);
  if (kind === 'deb') return names.map((a) => `codado-${version}-linux-${a}.deb`);
  return [];
}

export function pickAsset(release: Release, kind: InstallKind, arch: string): ReleaseAsset | null {
  const wanted = assetNames(kind, release.version, arch);
  return release.assets.find((a) => wanted.includes(a.name) && a.url) ?? null;
}

export function sumsAsset(release: Release): ReleaseAsset | null {
  return release.assets.find((a) => a.name === SUMS_FILE && a.url) ?? null;
}

/** SHA256SUMS.txt.sig, the maintainer's signature of the sums (update-signature.ts). */
export function sigAsset(release: Release): ReleaseAsset | null {
  return release.assets.find((a) => a.name === `${SUMS_FILE}.sig` && a.url) ?? null;
}

// ---------------------------------------------------------------------------------------------
// SHA256SUMS.txt

/**
 * `name → sha256` (lowercase hex) from `SHA256SUMS.txt`: GNU (`<hex>  <name>`, `<hex> *<name>`)
 * and BSD (`SHA256 (<name>) = <hex>`) lines, CRLF or LF, a BOM. Other lines are ignored; a name
 * listed twice with different sums is refused (which one would be right?).
 */
export function parseSums(text: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const raw of text.replace(/^﻿/, '').split(/\r?\n/)) {
    const line = raw.trim();
    const gnu = /^([0-9a-fA-F]{64}) [ *]?(.+)$/.exec(line);
    const bsd = /^SHA256 \((.+)\) = ([0-9a-fA-F]{64})$/.exec(line);
    const [name, hex] = gnu ? [gnu[2]!, gnu[1]!] : bsd ? [bsd[1]!, bsd[2]!] : [null, null];
    if (!name || !hex) continue;
    const sum = hex.toLowerCase();
    const seen = out.get(name);
    if (seen && seen !== sum) throw new UpdateError(`${SUMS_FILE} lists ${name} twice with different sums`);
    out.set(name, sum);
  }
  return out;
}
