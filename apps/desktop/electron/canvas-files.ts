/**
 * The canvas pane's live page (docs/CANVAS_PLAN.md): a design's own files, served to a sandboxed
 * frame at `codado-canvas://<id>/<path>`. Lane "shell". No Electron imports (vitest covers it).
 *
 * The design is written by a model, so it gets nothing of the app: its frame has an opaque origin,
 * no preload, no IPC, no storage, no pop-ups, no downloads. Main decides what it can load:
 * - the page asks for a file and a session cwd; the cwd must be one the daemon has a session in and
 *   the file, symlinks resolved (`realLocalPath`), must lie inside it;
 * - only kinds of files pages are made of, never hidden or credential files;
 * - from the network only the font, library and photo hosts of `CANVAS_HOSTS` (kept equal to the
 *   daemon's list, crates/codado-tools/src/canvas/engine.rs), by GET over https.
 */
import { randomUUID } from 'node:crypto';
import { promises as fsp } from 'node:fs';
import path from 'node:path';
import { isInside, knowsCwd, realLocalPath } from './local-image';
import { isNetworkPath, resolveLocalFsPath } from './paths';
import { CANVAS_SCRIPT } from './canvas-script';

export const CANVAS_SCHEME = 'codado-canvas';
const MAX_FILE = 64 * 1024 * 1024;
/** Designs open at once; the oldest goes when there are more. */
const MAX_OPEN = 24;
/** Files of one design whose changes reload it. */
const MAX_WATCHED = 400;

export const CANVAS_HOSTS: readonly string[] = [
  'fonts.googleapis.com',
  'fonts.gstatic.com',
  'api.fontshare.com',
  'cdn.fontshare.com',
  'use.typekit.net',
  'p.typekit.net',
  'rsms.me',
  'cdn.jsdelivr.net',
  'unpkg.com',
  'esm.sh',
  'cdnjs.cloudflare.com',
  'cdn.tailwindcss.com',
  'images.unsplash.com',
  'picsum.photos',
  'fastly.picsum.photos',
  'placehold.co',
];

const MIME: Readonly<Record<string, string>> = {
  html: 'text/html; charset=utf-8',
  htm: 'text/html; charset=utf-8',
  css: 'text/css; charset=utf-8',
  js: 'text/javascript; charset=utf-8',
  mjs: 'text/javascript; charset=utf-8',
  json: 'application/json; charset=utf-8',
  map: 'application/json; charset=utf-8',
  webmanifest: 'application/manifest+json',
  svg: 'image/svg+xml',
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  avif: 'image/avif',
  ico: 'image/x-icon',
  bmp: 'image/bmp',
  woff: 'font/woff',
  woff2: 'font/woff2',
  ttf: 'font/ttf',
  otf: 'font/otf',
  mp4: 'video/mp4',
  webm: 'video/webm',
  mp3: 'audio/mpeg',
  ogg: 'audio/ogg',
  wav: 'audio/wav',
  txt: 'text/plain; charset=utf-8',
  md: 'text/plain; charset=utf-8',
  csv: 'text/csv; charset=utf-8',
  xml: 'text/xml; charset=utf-8',
  wasm: 'application/wasm',
  glb: 'model/gltf-binary',
  gltf: 'model/gltf+json',
  hdr: 'application/octet-stream',
};
/** Kinds the pane opens by themselves. */
const SHOWN = new Set(['html', 'htm', 'svg', 'png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'bmp', 'ico']);
const SECRET = /^(?:credentials|secrets?|application_default_credentials|daemon|service[-_]account.*|client_secret.*)\.(?:json|txt|xml|csv)$/i;

const HIDDEN = /^\..|^\.$/;

const extOf = (p: string) => path.extname(p).slice(1).toLowerCase();

const REMOTE = CANVAS_HOSTS.map((h) => `https://${h}`).join(' ');
/** The fence of the design `id`: its own files (never another design's) and the listed hosts. */
export function canvasCsp(id: string): string {
  const files = `${CANVAS_SCHEME}://${id}`;
  const own = `${files} data: blob: ${REMOTE}`;
  return [
    `default-src ${own}`,
    `script-src ${own} 'unsafe-inline' 'unsafe-eval'`,
    `style-src ${own} 'unsafe-inline'`,
    "object-src 'none'",
    `frame-src ${files} data: blob:`,
    `base-uri ${files}`,
    "form-action 'none'",
    // A form's own script may run; nothing is ever sent (form-action).
    'sandbox allow-scripts allow-forms',
  ].join('; ');
}

/** Whether a canvas frame may ask the network for `url`. */
export function canvasMayLoad(url: string, method: string): boolean {
  try {
    const u = new URL(url);
    return u.protocol === 'https:' && !u.port && /^(?:GET|HEAD|OPTIONS)$/.test(method) && CANVAS_HOSTS.includes(u.hostname);
  } catch {
    return false;
  }
}

interface Design {
  root: string;
  file: string;
  /** Files the page asked for, as they were when handed out. */
  seen: Map<string, string>;
  /** Counts changes of those files. */
  rev: number;
}

export interface CanvasOpened {
  url: string;
  /** `version` before the page loads. */
  version: number;
}

const stamp = async (file: string) => {
  const st = await fsp.stat(file).catch(() => null);
  return st ? `${st.mtimeMs}:${st.size}` : '-';
};

export class CanvasFiles {
  private readonly open = new Map<string, Design>();

  /** The address of the live page of `file`, or null when it may not be shown. */
  async show(file: unknown, cwd: unknown, known: readonly string[] | null): Promise<CanvasOpened | null> {
    if (typeof file !== 'string' || typeof cwd !== 'string' || file.length > 32_767 || isNetworkPath(file) || isNetworkPath(cwd)) return null;
    if (!known || !knowsCwd(known, cwd)) return null;
    const abs = resolveLocalFsPath(file, cwd);
    if (!abs || !SHOWN.has(extOf(abs))) return null;
    const root = await realLocalPath(cwd);
    const real = root ? await realLocalPath(abs) : null;
    if (!root || !real || !isInside(real, root) || !(await fsp.stat(real).catch(() => null))?.isFile()) return null;
    let id = [...this.open].find(([, d]) => d.root === root && d.file === real)?.[0];
    if (!id) {
      // Not to be guessed: a page that knew another's could ask for its files.
      id = `c${randomUUID()}`;
      this.open.set(id, { root, file: real, seen: new Map(), rev: 0 });
      if (this.open.size > MAX_OPEN) this.open.delete(this.open.keys().next().value!);
    }
    const rel = path.relative(root, real).split(path.sep).map(encodeURIComponent).join('/');
    // A drawing is shown inside a page, so that it can be pointed at too.
    return { url: `${CANVAS_SCHEME}://${id}/${rel}${extOf(real) === 'svg' ? '?page' : ''}`, version: this.open.get(id)?.rev ?? 0 };
  }

  /** Grows when a file the design uses is another than the one handed out; null when it is not open. */
  async version(url: unknown): Promise<number | null> {
    const d = typeof url === 'string' ? this.designOf(url) : null;
    if (!d) return null;
    const now = await Promise.all([...d.seen.keys()].map(async (f) => [f, await stamp(f)] as const));
    const changed = now.filter(([f, s]) => d.seen.get(f) !== s);
    for (const [f, s] of changed) d.seen.set(f, s);
    if (changed.length) d.rev += 1;
    return d.rev;
  }

  private designOf(url: string): Design | null {
    try {
      const u = new URL(url);
      return u.protocol === `${CANVAS_SCHEME}:` ? (this.open.get(u.hostname) ?? null) : null;
    } catch {
      return null;
    }
  }

  async serve(req: { url: string; method: string; headers?: { get(n: string): string | null } }): Promise<Response> {
    const no = (status: number) => new Response('', { status, headers: { 'Access-Control-Allow-Origin': '*' } });
    const d = this.designOf(req.url);
    if (!d || req.method !== 'GET') return no(404);
    let rel: string;
    try {
      rel = decodeURIComponent(new URL(req.url).pathname).replace(/^\/+/, '');
    } catch {
      return no(400);
    }
    const parts = rel.split(/[\\/]/);
    if (!rel || rel.includes('\0') || parts.some((p) => p === '..' || p.includes(':') || HIDDEN.test(p))) return no(404);
    const mime = MIME[extOf(rel)];
    if (!mime || SECRET.test(parts[parts.length - 1]!)) return no(404);
    const asked = path.join(d.root, ...parts);
    // A file that is not there yet is watched too: the page reloads once it is written.
    if (d.seen.size < MAX_WATCHED && !d.seen.has(asked)) d.seen.set(asked, await stamp(asked));
    const real = await realLocalPath(asked);
    if (!real || !isInside(real, d.root) || extOf(real) !== extOf(rel)) return no(404);
    // Hidden by what it really is: behind a link, or under the short name Windows gives it (`PRIVAT~1`).
    const [long, longRoot] = await Promise.all([fsp.realpath(real), fsp.realpath(d.root)]).catch(() => ['', '']);
    if (!long || !longRoot || path.relative(longRoot, long).split(path.sep).some((p) => HIDDEN.test(p)) || SECRET.test(path.basename(long))) return no(404);
    let body: Uint8Array<ArrayBuffer>;
    try {
      const st = await fsp.stat(real);
      if (!st.isFile() || st.size > MAX_FILE) return no(404);
      body = new Uint8Array(await fsp.readFile(real));
    } catch {
      return no(404);
    }
    const headers: Record<string, string> = {
      'Content-Type': mime,
      'Content-Security-Policy': canvasCsp(new URL(req.url).hostname),
      'X-DNS-Prefetch-Control': 'off',
      'X-Content-Type-Options': 'nosniff',
      'Referrer-Policy': 'no-referrer',
      'Access-Control-Allow-Origin': '*',
      'Cache-Control': 'no-store',
    };
    if (extOf(rel) === 'svg' && new URL(req.url).searchParams.has('page')) {
      headers['Content-Type'] = MIME.html!;
      const text = new TextDecoder().decode(body).replace(/^\uFEFF?\s*(?:<\?xml[^>]*\?>\s*|<!DOCTYPE[^>[]*>\s*|<!--[\s\S]*?-->\s*)*/i, '');
      const css = 'body{margin:0}body>svg{display:block}body>svg:not([width]){width:100vw}body>svg:not([height]){height:100vh}';
      return new Response(`<!doctype html><meta charset="utf-8"><style>${css}</style><body>${text}\n<script>${CANVAS_SCRIPT}</script>`, { status: 200, headers });
    }
    if (mime.startsWith('text/html')) {
      const script = new TextEncoder().encode(`\n<script>${CANVAS_SCRIPT}</script>`);
      const all = new Uint8Array(body.length + script.length);
      all.set(body);
      all.set(script, body.length);
      return new Response(all, { status: 200, headers });
    }
    return new Response(body, { status: 200, headers });
  }
}
