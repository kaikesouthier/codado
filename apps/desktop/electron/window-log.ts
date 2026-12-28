/**
 * The window's own log: `<profile>/logs/window.log`, next to nothing in size (one older file is
 * kept). The daemon has a log; without this one a window that crashed, froze or was ended by Windows
 * left no trace. Lines are written at once, since the next moment may be the last. A run that did
 * not get to say "closed" is named at the next start. Nothing from the page gets in here, so no
 * chats and no keys. Pure Node (no Electron imports). Lane "shell".
 */
import { appendFileSync, closeSync, fstatSync, mkdirSync, openSync, readSync, renameSync, statSync } from 'node:fs';
import path from 'node:path';

const CLOSED = 'closed';
const MOST_BYTES = 512 * 1024;
const MOST_LINE_CHARS = 2_000;

export interface WindowLog {
  file: string;
  write(line: string): void;
  /** The app quits as it should. */
  closed(): void;
}

function lastLine(file: string): string | null {
  let fd: number | undefined;
  try {
    fd = openSync(file, 'r');
    const { size } = fstatSync(fd);
    const buf = Buffer.alloc(Math.min(size, 4_096));
    readSync(fd, buf, 0, buf.length, size - buf.length);
    return buf.toString('utf8').trimEnd().split('\n').at(-1) || null;
  } catch {
    return null;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

export function openWindowLog(dir: string, start: string, opts: { now?: () => Date; mostBytes?: number } = {}): WindowLog {
  const now = opts.now ?? (() => new Date());
  const file = path.join(dir, 'window.log');
  const write = (line: string) => {
    try {
      appendFileSync(file, `${now().toISOString()} ${line.slice(0, MOST_LINE_CHARS).replace(/\r?\n/g, ' | ')}\n`);
    } catch {
      // A full or read-only disk: the app works without its log.
    }
  };
  try {
    mkdirSync(dir, { recursive: true });
    if (statSync(file).size > (opts.mostBytes ?? MOST_BYTES)) renameSync(file, path.join(dir, 'window.old.log'));
  } catch {
    // No log yet.
  }
  const last = lastLine(file);
  if (last && !last.endsWith(` ${CLOSED}`)) write('the last run ended without closing: a crash, a freeze, or the computer went down');
  write(start);
  return { file, write, closed: () => write(CLOSED) };
}
