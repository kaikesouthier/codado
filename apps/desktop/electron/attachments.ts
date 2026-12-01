/**
 * Attachment transfer over the daemon's HTTP endpoints, from the main process (the token stays
 * here): `POST /v1/attachments?name=…&session_id=…` and `GET /v1/attachments/<id>`, the token in
 * `Authorization: Bearer` (never in the URL), over plain node:http to 127.0.0.1 (never proxied,
 * no Origin header). Error mapping follows crates/codado-client/src/http.rs. Pure Node.
 * Lane "shell".
 */
import { createReadStream } from 'node:fs';
import http from 'node:http';
import type { AttachmentMeta, DaemonInfo } from '../src/lib/protocol/types';
import { httpGetLocal } from './daemon';

async function daemonAlive(port: number): Promise<boolean> {
  try {
    const r = await httpGetLocal(port, '/v1/health', 2_000);
    return r.status >= 200 && r.status < 300;
  } catch {
    return false;
  }
}

/** An HTTP failure with the daemon's error code (`too_large`, `unauthorized`, `http_500`…). */
export class AttachmentError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
    this.name = 'AttachmentError';
  }
}

/** Percent-encode everything but RFC 3986 unreserved characters (codado-client `encode_component`). */
export function encodeComponent(s: string): string {
  return Array.from(new TextEncoder().encode(s), (b) => {
    const c = String.fromCharCode(b);
    return /[A-Za-z0-9\-._~]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
  }).join('');
}

export function uploadPath(name: string, sessionId: string | null): string {
  let p = `/v1/attachments?name=${encodeComponent(name)}`;
  if (sessionId) p += `&session_id=${encodeComponent(sessionId)}`;
  return p;
}

export function downloadPath(id: string): string {
  return `/v1/attachments/${encodeComponent(id)}`;
}

export function humanSize(bytes: number): string {
  const KIB = 1024;
  if (bytes >= KIB ** 3) return `${(bytes / KIB ** 3).toFixed(1)} GiB`;
  if (bytes >= KIB ** 2) return `${(bytes / KIB ** 2).toFixed(1)} MiB`;
  if (bytes >= KIB) return `${Math.round(bytes / KIB)} KiB`;
  return `${bytes} bytes`;
}

function tooLarge(size: number, evidence: string): AttachmentError {
  return new AttachmentError(
    'too_large',
    `the attachment (${humanSize(size)}) is larger than the daemon accepts (${evidence}); the limit is limits.max_attachment_bytes in its config.toml, 20 MiB by default`,
  );
}

/** `{code, message}` or `{error: {code, message}}`, else the status line (codado-client `http_error`). */
export function httpError(status: number, body: Buffer): AttachmentError {
  try {
    const v = JSON.parse(body.toString('utf8')) as { code?: unknown; message?: unknown; error?: { code?: unknown; message?: unknown } };
    const e = typeof v.code === 'string' ? v : v.error && typeof v.error.code === 'string' ? v.error : null;
    if (e) return new AttachmentError(String(e.code), String(e.message ?? ''));
  } catch {
    /* not JSON */
  }
  const text = body.toString('utf8').trim();
  const shown = text.length > 500 ? `${text.slice(0, 500)}…` : text;
  return new AttachmentError(`http_${status}`, shown ? `HTTP ${status}: ${shown}` : `HTTP ${status}`);
}

interface LocalResponse {
  status: number;
  body: Buffer;
}

/** An upload body: bytes in memory, or a file streamed from disk (never read whole). */
export type UploadBody = Uint8Array | { path: string; size: number };

function request(
  port: number,
  method: 'GET' | 'POST',
  path: string,
  headers: Record<string, string | number>,
  body: UploadBody | null,
  timeoutMs: number,
  maxBytes: number,
  signal?: AbortSignal,
): Promise<LocalResponse> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(cancelled());
      return;
    }
    const req = http.request({ host: '127.0.0.1', port, method, path, headers, agent: false, timeout: timeoutMs }, (res) => {
      const chunks: Buffer[] = [];
      let size = 0;
      res.on('data', (c: Buffer) => {
        size += c.length;
        if (size > maxBytes) req.destroy(new AttachmentError('too_large', `the attachment is larger than ${humanSize(maxBytes)}`));
        else chunks.push(c);
      });
      res.on('end', () => {
        resolve({ status: res.statusCode ?? 0, body: Buffer.concat(chunks, size) });
        // The daemon may answer (413) before it read the whole body; nothing more will be accepted,
        // so stop sending and let the request's close release the source file.
        if (!req.writableFinished) req.destroy();
      });
      res.on('error', reject);
    });
    req.on('timeout', () => req.destroy(new AttachmentError('timeout', 'the daemon did not answer in time')));
    req.on('error', reject);
    if (signal) {
      // Destroying the request also closes a streamed source file (its `close` handler below).
      const onAbort = () => req.destroy(cancelled());
      signal.addEventListener('abort', onAbort, { once: true });
      req.once('close', () => signal.removeEventListener('abort', onAbort));
    }
    if (!body) req.end();
    else if (body instanceof Uint8Array) req.end(body);
    else {
      const file = createReadStream(body.path);
      file.on('error', (e) => req.destroy(new AttachmentError('unreadable', `cannot read ${body.path}: ${(e as NodeJS.ErrnoException).code ?? e.message}`)));
      // The file's lifetime follows the request's: `close` fires after a normal end, a timeout, a
      // destroy and a response that arrived before the body was sent. pipe() alone leaves the
      // descriptor open (and the file locked on Windows) when the request dies first.
      req.once('close', () => file.destroy());
      file.pipe(req);
    }
  });
}

/** The upload was cancelled by the user (`signal`): code `aborted`. */
export function cancelled(): AttachmentError {
  return new AttachmentError('aborted', 'the upload was cancelled');
}

/** Upload bytes (or a file, streamed) → AttachmentMeta. `signal` destroys the request (`aborted`). */
export async function uploadAttachment(
  daemon: Pick<DaemonInfo, 'port' | 'token'>,
  file: { name: string; mime: string; bytes: UploadBody },
  sessionId: string | null,
  timeoutMs = 120_000,
  signal?: AbortSignal,
): Promise<AttachmentMeta> {
  const mime = file.mime.trim() || 'application/octet-stream';
  const size = file.bytes instanceof Uint8Array ? file.bytes.byteLength : file.bytes.size;
  let res: LocalResponse;
  try {
    res = await request(
      daemon.port,
      'POST',
      uploadPath(file.name, sessionId),
      { Authorization: `Bearer ${daemon.token}`, 'Content-Type': mime, 'Content-Length': size },
      file.bytes,
      timeoutMs,
      4 * 1024 * 1024,
      signal,
    );
  } catch (e) {
    if (e instanceof AttachmentError) throw e;
    const code = (e as NodeJS.ErrnoException).code;
    // The daemon cuts an oversized upload short (413 + close) while we are still sending; a daemon
    // that is still alive afterwards refused its size (codado-client `upload_send_error`).
    if ((code === 'ECONNRESET' || code === 'EPIPE') && (await daemonAlive(daemon.port))) {
      throw tooLarge(size, 'it closed the connection before the upload finished');
    }
    throw new AttachmentError('disconnected', `attachment upload: ${code ?? (e as Error).message}`);
  }
  if (res.status === 413) {
    const e = httpError(413, res.body);
    throw e.code === 'http_413' ? tooLarge(size, 'it answered HTTP 413') : e;
  }
  if (res.status < 200 || res.status >= 300) throw httpError(res.status, res.body);
  try {
    return JSON.parse(res.body.toString('utf8')) as AttachmentMeta;
  } catch {
    throw new AttachmentError('bad_result', 'invalid attachment metadata from the daemon');
  }
}

/** Download an attachment's bytes (images are shown through blob URLs the renderer creates). */
export async function downloadAttachment(daemon: Pick<DaemonInfo, 'port' | 'token'>, id: string, timeoutMs = 120_000, maxBytes = 1024 * 1024 * 1024): Promise<Uint8Array> {
  let res: LocalResponse;
  try {
    res = await request(daemon.port, 'GET', downloadPath(id), { Authorization: `Bearer ${daemon.token}` }, null, timeoutMs, maxBytes);
  } catch (e) {
    if (e instanceof AttachmentError) throw e;
    throw new AttachmentError('disconnected', `attachment download: ${(e as NodeJS.ErrnoException).code ?? (e as Error).message}`);
  }
  if (res.status < 200 || res.status >= 300) throw httpError(res.status, res.body);
  return new Uint8Array(res.body.buffer, res.body.byteOffset, res.body.byteLength);
}

const MIME: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
  svg: 'image/svg+xml',
  pdf: 'application/pdf',
  json: 'application/json',
  csv: 'text/csv',
  md: 'text/markdown',
  html: 'text/html',
  xml: 'application/xml',
  zip: 'application/zip',
};
const TEXT_EXT = new Set(
  'txt log ts tsx js jsx mjs cjs rs py go java kt c h cc cpp hpp cs rb php swift scala sh bash zsh ps1 bat toml yaml yml ini cfg conf env sql css scss less vue svelte lock gitignore dockerfile makefile'.split(' '),
);

export function mimeFor(file: string): string {
  const base = file.split(/[\\/]/).pop() ?? '';
  const ext = base.includes('.') ? base.slice(base.lastIndexOf('.') + 1).toLowerCase() : base.toLowerCase();
  return MIME[ext] ?? (TEXT_EXT.has(ext) ? 'text/plain' : 'application/octet-stream');
}

/** Width/height from a PNG's IHDR (0×0 when it is not a PNG). */
export function pngSize(bytes: Uint8Array): { width: number; height: number } {
  const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
  if (bytes.byteLength < 24 || sig.some((b, i) => bytes[i] !== b)) return { width: 0, height: 0 };
  const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return { width: v.getUint32(16), height: v.getUint32(20) };
}
