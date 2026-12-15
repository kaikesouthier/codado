/**
 * Path validation for the native handlers, pure (no Electron imports; vitest covers it). The page
 * may ask the shell to open or reveal a file, start a dialog in a folder or upload a path; none of
 * that may touch the network or a device, so only plain local absolute paths pass, and only inert
 * file types are ever launched. Lane "shell".
 */
import path from 'node:path';

/** `\\server\share`, `\\?\C:\x`, `\\.\pipe\x`, `//host/x`: anything starting with two separators. */
export function isNetworkPath(s: string): boolean {
  return /^[\\/]{2}/.test(s);
}

/** Legacy Windows device names, which name a device whatever the extension (`NUL.txt`). */
const DEVICE_NAME = /^(con|prn|aux|nul|com[0-9\u00b9\u00b2\u00b3]|lpt[0-9\u00b9\u00b2\u00b3])$/i;

/**
 * `localFsPath` for a path that may be relative to `cwd` (itself checked with `localFsPath`), or
 * null. Lexical only: callers that read the file still resolve symlinks (electron/local-image.ts).
 */
export function resolveLocalFsPath(v: unknown, cwd?: unknown, platform: NodeJS.Platform = process.platform): string | null {
  if (typeof v !== 'string' || v.length === 0 || v.length > 32_767 || v.includes('\0')) return null;
  const p = platform === 'win32' ? path.win32 : path.posix;
  if (p.isAbsolute(v)) return localFsPath(v, platform);
  if (typeof cwd === 'string' && cwd.length > 0) {
    const base = localFsPath(cwd, platform);
    if (!base) return null;
    return localFsPath(p.resolve(base, v), platform);
  }
  return null;
}

/**
 * A normalized absolute path on the local file system, or null. Refused: non-strings, NUL bytes,
 * relative paths, UNC / verbatim / device paths (checked on the raw string and on the resolved one,
 * before anything touches the disk, so a refused path starts no network I/O); on Windows also
 * alternate data streams (`file.txt:stream`), components ending in a dot or space (which Win32
 * silently trims, so `a.bat ` is `a.bat`) and reserved device names.
 */
export function localFsPath(v: unknown, platform: NodeJS.Platform = process.platform): string | null {
  if (typeof v !== 'string' || v.length === 0 || v.length > 32_767 || v.includes('\0')) return null;
  const p = platform === 'win32' ? path.win32 : path.posix;
  if (!p.isAbsolute(v) || isNetworkPath(v)) return null;
  const abs = p.resolve(v);
  if (isNetworkPath(abs)) return null;
  if (platform === 'win32') {
    if (!/^[A-Za-z]:/.test(abs)) return null;
    if (abs.slice(2).includes(':')) return null;
    for (const part of abs.slice(2).split('\\')) {
      if (!part) continue;
      if (/[. ]$/.test(part)) return null;
      if (DEVICE_NAME.test(part.split('.')[0]!.trimEnd())) return null;
    }
  }
  return abs;
}

/**
 * Extensions `shell.openPath` may launch: documents and images whose default handlers display
 * them. An allowlist, not a denylist: Windows alone has dozens of executable-ish types (chm, theme,
 * diagcab, psc1, settingcontent-ms, ...) and browsers and script hosts run svg, html, xml, js and
 * friends. Anything else is refused and the UI offers Reveal instead. No csv or tsv: their default
 * handler is usually a spreadsheet, which runs the formulas in a cell (`=cmd|...`, DDE).
 */
export const OPENABLE_EXTENSIONS: ReadonlySet<string> = new Set(
  [
    // images and documents
    'png jpg jpeg gif webp bmp ico avif tif tiff pdf',
    // text and data
    'txt log md markdown json jsonl toml yaml yml ini cfg conf lock diff patch sql',
    // source files with no script host behind their default handler
    'rs go c h cc cpp hpp cs java kt swift scala ts tsx jsx css scss less vue svelte',
  ]
    .join(' ')
    .split(' '),
);

/** Whether the extension of `file` (lexically; callers also check the symlink target) is openable. */
export function isOpenableExtension(file: string): boolean {
  const ext = path.extname(file).slice(1).toLowerCase();
  return OPENABLE_EXTENSIONS.has(ext);
}
