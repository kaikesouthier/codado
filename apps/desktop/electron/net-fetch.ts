/**
 * `fetch` on Electron's `net.request`, for the updater: a redirect comes back as the 3xx response
 * with its `Location`, so the caller decides whether to follow it. `net.fetch` cannot do that: with
 * `redirect: 'manual'` it fails with "Redirect was cancelled", which is how every download from a
 * GitHub release starts.
 *
 * No Electron imports: main passes `net.request` in. Tested in real Electron
 * (electron/test/updater-download.e2e.ts). Lane "shell".
 */
import type { ClientRequest, ClientRequestConstructorOptions, IncomingMessage } from 'electron';

/** Statuses whose response has no body (the `Response` constructor refuses one). */
const NO_BODY = new Set([204, 205, 304]);

function responseHeaders(raw: Record<string, string | string[]>): Headers {
  const out = new Headers();
  for (const [name, value] of Object.entries(raw)) for (const v of Array.isArray(value) ? value : [value]) out.append(name, v);
  return out;
}

/** The body as it arrives, read only as fast as the caller takes it. */
function bodyOf(msg: IncomingMessage, stop: () => void, done: () => void, fail: (report: (e: Error) => void) => void): ReadableStream<Uint8Array> {
  const node = msg as unknown as NodeJS.ReadableStream & NodeJS.EventEmitter;
  return new ReadableStream<Uint8Array>({
    start(ctl) {
      let over = false;
      const end = (e?: Error) => {
        if (over) return;
        over = true;
        done();
        if (e) ctl.error(e);
        else ctl.close();
      };
      fail(end);
      node.on('data', (chunk: Buffer) => {
        if (over) return;
        ctl.enqueue(new Uint8Array(chunk));
        if ((ctl.desiredSize ?? 0) <= 0) node.pause();
      });
      node.on('end', () => end());
      node.on('aborted', () => end(new Error('the connection was closed')));
      node.on('error', (e: Error) => end(e));
      node.pause();
    },
    pull() {
      node.resume();
    },
    cancel() {
      done();
      stop();
    },
  });
}

/** GET only (all the updater needs); `init.redirect` is always treated as `manual`. */
export function fetchWithoutRedirects(request: (options: ClientRequestConstructorOptions) => ClientRequest): (url: string, init?: RequestInit) => Promise<Response> {
  return (url, init = {}) =>
    new Promise<Response>((resolve, reject) => {
      const signal = init.signal ?? null;
      const aborted = () => (signal?.reason instanceof Error ? signal.reason : new Error('aborted'));
      if (signal?.aborted) {
        reject(aborted());
        return;
      }
      const req = request({ url, method: 'GET', redirect: 'manual', credentials: 'omit' });
      // Before the response arrives an error rejects; after it, it ends the body.
      let fail: (e: Error) => void = reject;
      const onAbort = () => {
        fail(aborted());
        req.abort();
      };
      signal?.addEventListener('abort', onAbort, { once: true });
      // Not on the request's `close`: that comes as soon as the request is sent, before the body.
      const done = () => signal?.removeEventListener('abort', onAbort);
      req.on('error', (e) => {
        done();
        fail(e);
      });
      req.on('redirect', (status, _method, location, headers) => {
        const h = responseHeaders(headers);
        h.set('location', location);
        done();
        // Not followed here: Electron then drops the request (its "cancelled" error comes after this).
        resolve(new Response(null, { status, headers: h }));
      });
      req.on('response', (msg) => {
        const headers = responseHeaders(msg.headers);
        const empty = NO_BODY.has(msg.statusCode);
        if (empty) done();
        const body = empty ? null : bodyOf(msg, () => req.abort(), done, (end) => (fail = end));
        resolve(new Response(body, { status: msg.statusCode, headers }));
      });
      new Headers(init.headers).forEach((value, name) => req.setHeader(name, value));
      req.end();
    });
}
