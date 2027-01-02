/**
 * Composer attachments pipeline (DESIGN.md §6.14): paste / drop / pick → a draft chip right away
 * (thumbnail from a blob URL the app creates, client-side size + token estimate) → upload through
 * the bridge (`uploadPath` for files with a real path in Electron, bytes otherwise) → `ready` with
 * the daemon's AttachmentMeta, or `error` with Retry. Drafts are keyed per composer (a session id,
 * or e.g. `home`) and live outside React so they survive session switches and remounts.
 * UI code uses the hooks/actions re-exported from ./api.ts. Owner: data lane.
 */
import { useCallback, useSyncExternalStore } from 'react';
import type { Bridge, BridgePickedFile, ClipboardImage } from './bridge';
import { estimateImageTokens, estimateTextTokens } from './format';
import type { AttachmentId, AttachmentMeta, SessionId } from './protocol/types';

export type AttachmentDraftStatus = 'uploading' | 'ready' | 'error';
export type AttachmentDraftKind = 'image' | 'text' | 'binary';

export interface AttachmentDraft {
  /** Stable React key. */
  localId: string;
  name: string;
  mime: string;
  size: number;
  kind: AttachmentDraftKind;
  /** Pixel size for images (known before upload when the image decodes, else from the daemon). */
  width: number | null;
  height: number | null;
  /** `blob:` URL of the local file for image thumbnails (revoked when the draft goes away). */
  previewUrl: string | null;
  status: AttachmentDraftStatus;
  /** The daemon's attachment once uploaded. */
  meta: AttachmentMeta | null;
  /** A resource of an MCP server: read when the message is sent, so `meta` stays null. */
  resource?: { server: string; uri: string };
  /** Plain-words failure ("Too large: 31 MB (max 20 MB)"). */
  error: string | null;
  /** ≈ tokens this attachment adds to the request (DESIGN.md: "1280×720 · ≈970 tok", "3.1 KB · ≈800 tok"). */
  tokens: number;
}

/** Anything the composer can attach. */
export type AttachmentInput = File | BridgePickedFile | ClipboardImage;

export interface AttachmentOptions {
  /** Session the upload is for (the daemon may scope storage by it). */
  sessionId?: SessionId | null;
  /** Reject larger files before uploading (config `limits.max_attachment_bytes`). */
  maxBytes?: number;
  /** Real paths for dropped Files (from `bridge.pathsForDroppedFiles`), index-aligned; '' = none. */
  paths?: readonly string[];
}

interface Source {
  file?: File;
  path?: string;
  bytes?: ArrayBuffer;
  sessionId: SessionId | null;
}

const TEXT_EXT = new Set(
  'txt md markdown rst log csv tsv json jsonc json5 yaml yml toml ini cfg conf env xml html htm css scss less svg ts tsx js jsx mjs cjs rs py rb go java kt kts swift c h cc cpp hpp cs php lua zig sh bash zsh ps1 bat cmd sql graphql proto dockerfile makefile gradle lock gitignore editorconfig vue svelte astro tex diff patch'.split(' '),
);

/** Classify a file for the chip and the estimate. */
export function attachmentKind(name: string, mime: string): AttachmentDraftKind {
  if (mime.startsWith('image/') && mime !== 'image/svg+xml') return 'image';
  const ext = name.includes('.') ? name.slice(name.lastIndexOf('.') + 1).toLowerCase() : name.toLowerCase();
  if (TEXT_EXT.has(ext)) return 'text';
  if (mime.startsWith('text/') || /json|xml|javascript|typescript|yaml|toml|x-sh/.test(mime)) return 'text';
  return 'binary';
}

/** Token estimate for one attachment: images ≈ w·h/950 (≈ 1 000 when the size is unknown), text ≈ bytes/4, binary 0. */
export function estimateAttachmentTokens(kind: AttachmentDraftKind, size: number, width: number | null, height: number | null): number {
  if (kind === 'image') return width && height ? estimateImageTokens(width, height) : 1_000;
  if (kind === 'text') return Math.ceil(size / 4);
  return 0;
}

/** Composer token estimate ("≈1.2k"): text chars/4 plus every attachment that is not failed. */
export function estimateComposerTokens(text: string, drafts: readonly AttachmentDraft[] = []): number {
  let n = estimateTextTokens(text);
  for (const d of drafts) if (d.status !== 'error') n += d.tokens;
  return n;
}

function formatMb(bytes: number): string {
  const mb = bytes / 1024 / 1024;
  return `${mb >= 10 ? Math.round(mb) : Math.round(mb * 10) / 10} MB`;
}

async function imageSize(blob: Blob): Promise<{ width: number; height: number } | null> {
  if (typeof createImageBitmap !== 'function') return null;
  try {
    const bmp = await createImageBitmap(blob);
    const size = { width: bmp.width, height: bmp.height };
    bmp.close?.();
    return size.width > 0 && size.height > 0 ? size : null;
  } catch {
    return null;
  }
}

function isClipboardImage(x: AttachmentInput): x is ClipboardImage {
  return typeof x === 'object' && x !== null && 'bytes' in x && x.bytes instanceof ArrayBuffer && 'width' in x;
}

const EMPTY: readonly AttachmentDraft[] = Object.freeze([]);
const MAX_PARALLEL = 3;
/** Uploaded metas remembered per window (to put returned queued messages back as chips). */
const META_CACHE = 1_000;

function draftKind(meta: AttachmentMeta): AttachmentDraftKind {
  return meta.kind.type === 'image' ? 'image' : meta.kind.type === 'text' ? 'text' : 'binary';
}

/** Stand-in meta for an attachment id this window never uploaded (queued from another window or the TUI). */
export function placeholderMeta(id: AttachmentId): AttachmentMeta {
  return { id, name: 'attachment', mime: 'application/octet-stream', size: 0, sha256: '', kind: { type: 'binary' }, source_path: null };
}

export class AttachmentDrafts {
  private readonly lists = new Map<string, readonly AttachmentDraft[]>();
  private readonly sources = new Map<string, Source>();
  /** Composer key of every live draft (drafts can move between keys while uploading). */
  private readonly keyOf = new Map<string, string>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private seq = 0;
  private active = 0;
  private readonly waiting: Array<() => void> = [];
  /** Drafts currently holding one of the MAX_PARALLEL upload slots. */
  private readonly holding = new Set<string>();
  /** The transfer of each uploading draft: removing the draft aborts it (the bridge cancels the request). */
  private readonly transfers = new Map<string, AbortController>();
  /** Notified on every change of any key (batch waits that follow drafts across `move`). */
  private readonly anyListeners = new Set<() => void>();
  private readonly metas = new Map<AttachmentId, AttachmentMeta>();

  constructor(private readonly getBridge: () => Bridge) {}

  get(key: string): readonly AttachmentDraft[] {
    return this.lists.get(key) ?? EMPTY;
  }

  subscribe(key: string, cb: () => void): () => void {
    let set = this.listeners.get(key);
    if (!set) this.listeners.set(key, (set = new Set()));
    set.add(cb);
    return () => {
      set.delete(cb);
      if (!set.size && this.listeners.get(key) === set) this.listeners.delete(key);
    };
  }

  /** Add files (picked, dropped, pasted) to a composer and start uploading them. */
  add(key: string, inputs: readonly AttachmentInput[], opts: AttachmentOptions = {}): AttachmentDraft[] {
    const added: AttachmentDraft[] = [];
    inputs.forEach((input, i) => {
      const localId = `att_local_${++this.seq}`;
      let name: string;
      let mime: string;
      let size: number;
      let width: number | null = null;
      let height: number | null = null;
      let previewUrl: string | null = null;
      const source: Source = { sessionId: opts.sessionId ?? null };
      if (isClipboardImage(input)) {
        ({ name, mime, width, height } = input);
        size = input.bytes.byteLength;
        source.bytes = input.bytes;
        previewUrl = makeUrl(new Blob([input.bytes], { type: mime }));
      } else if (typeof File !== 'undefined' && input instanceof File) {
        name = input.name || 'pasted';
        mime = input.type || 'application/octet-stream';
        size = input.size;
        source.file = input;
        const p = opts.paths?.[i];
        if (p) source.path = p;
      } else {
        const picked = input as BridgePickedFile;
        name = picked.name;
        mime = picked.mime || 'application/octet-stream';
        size = picked.size;
        if (picked.path) source.path = picked.path;
        if (picked.file) source.file = picked.file;
      }
      const kind = attachmentKind(name, mime);
      if (kind === 'image' && !previewUrl && source.file) previewUrl = makeUrl(source.file);
      const tooLarge = opts.maxBytes !== undefined && size > opts.maxBytes;
      const draft: AttachmentDraft = {
        localId,
        name,
        mime,
        size,
        kind,
        width,
        height,
        previewUrl,
        status: tooLarge ? 'error' : 'uploading',
        meta: null,
        error: tooLarge ? `Too large: ${formatMb(size)} (max ${formatMb(opts.maxBytes!)})` : null,
        tokens: estimateAttachmentTokens(kind, size, width, height),
      };
      this.sources.set(localId, source);
      this.keyOf.set(localId, key);
      added.push(draft);
    });
    if (!added.length) return added;
    this.lists.set(key, [...this.get(key), ...added]);
    this.emit(key);
    for (const d of added) {
      if (d.kind === 'image' && d.width === null) {
        const src = this.sources.get(d.localId);
        const blob = src?.file ?? (src?.bytes ? new Blob([src.bytes], { type: d.mime }) : null);
        if (blob) void imageSize(blob).then((s) => s && this.patch(d.localId, { width: s.width, height: s.height }));
      }
      if (d.status === 'uploading') void this.upload(d.localId);
    }
    return added;
  }

  /** Attach a server's resource. Nothing is read before the message is sent. Already there: nothing new. */
  addResource(key: string, r: { server: string; uri: string; name: string; mime: string | null; size: number | null }): void {
    if (this.get(key).some((d) => d.resource?.server === r.server && d.resource.uri === r.uri)) return;
    const mime = r.mime ?? '';
    const kind = attachmentKind(r.name, mime);
    const d: AttachmentDraft = {
      localId: `att_local_${++this.seq}`,
      name: r.name,
      mime,
      size: r.size ?? 0,
      kind,
      width: null,
      height: null,
      previewUrl: null,
      status: 'ready',
      meta: null,
      resource: { server: r.server, uri: r.uri },
      error: null,
      // The daemon attaches at most 100,000 characters of a text.
      tokens: r.size === null ? 0 : estimateAttachmentTokens(kind, Math.min(r.size, 100_000), null, null),
    };
    this.keyOf.set(d.localId, key);
    this.lists.set(key, [...this.get(key), d]);
    this.emit(key);
  }

  /** The resources among these drafts that are still to be read. */
  unreadOf(localIds: readonly string[]): Array<{ localId: string; server: string; uri: string }> {
    return localIds.flatMap((localId) => {
      const r = this.find(localId)?.resource;
      return r ? [{ localId, ...r }] : [];
    });
  }

  remove(key: string, localId: string): void {
    const list = this.get(key);
    const d = list.find((x) => x.localId === localId);
    if (!d) return;
    revoke(d.previewUrl);
    this.sources.delete(localId);
    this.keyOf.delete(localId);
    this.dropSlot(localId);
    const next = list.filter((x) => x.localId !== localId);
    if (next.length) this.lists.set(key, next);
    else this.lists.delete(key);
    this.emit(key);
  }

  retry(key: string, localId: string): void {
    const d = this.get(key).find((x) => x.localId === localId);
    if (!d || d.status !== 'error' || !this.sources.has(localId) || d.error?.startsWith('Too large')) return;
    this.patch(localId, { status: 'uploading', error: null });
    void this.upload(localId);
  }

  /**
   * Remove every draft of a composer. `deferRevoke` (after a send) keeps the thumbnails' blob URLs
   * alive a few seconds, so nothing flickers while the transcript loads its own copy.
   */
  clear(key: string, opts: { deferRevoke?: boolean } = {}): void {
    const list = this.get(key);
    for (const d of list) {
      this.sources.delete(d.localId);
      this.keyOf.delete(d.localId);
      this.dropSlot(d.localId);
    }
    const urls = list.map((d) => d.previewUrl);
    if (opts.deferRevoke) setTimeout(() => urls.forEach(revoke), 10_000);
    else urls.forEach(revoke);
    if (this.lists.delete(key)) this.emit(key);
  }

  /** Ids of the uploaded drafts, in order (failed and uploading ones excluded). */
  readyIds(key: string): AttachmentId[] {
    return this.get(key)
      .filter((d) => d.status === 'ready' && d.meta)
      .map((d) => d.meta!.id);
  }

  /** Upload counts of a composer (disable Send while `uploading > 0`, or await `settled`). */
  counts(key: string): { uploading: number; ready: number; failed: number } {
    let uploading = 0;
    let ready = 0;
    let failed = 0;
    for (const d of this.get(key)) {
      if (d.status === 'uploading') uploading++;
      else if (d.status === 'ready') ready++;
      else failed++;
    }
    return { uploading, ready, failed };
  }

  /**
   * Hand the composer's uploaded attachments to a send: waits for uploads, returns their ids (in
   * order) and removes them. Only the drafts present now are taken (failed ones are dropped);
   * drafts added while waiting stay for the next message.
   */
  async take(key: string): Promise<AttachmentId[]> {
    const batch = this.localIds(key);
    await this.settledIds(batch);
    const ids = this.readyIdsOf(batch);
    this.removeMany(batch, { deferRevoke: true });
    return ids;
  }

  /** Local ids of a composer's drafts now, in order (pin a send's batch). */
  localIds(key: string): string[] {
    return this.get(key).map((d) => d.localId);
  }

  /** Resolves once none of these drafts is uploading (a removed draft counts as settled), wherever they moved. */
  settledIds(localIds: readonly string[]): Promise<void> {
    const busy = () => localIds.some((id) => this.find(id)?.status === 'uploading');
    if (!busy()) return Promise.resolve();
    return new Promise((resolve) => {
      const cb = () => {
        if (busy()) return;
        this.anyListeners.delete(cb);
        resolve();
      };
      this.anyListeners.add(cb);
    });
  }

  /**
   * Ids of the uploaded drafts among `localIds`, in that order (failed, uploading and removed ones
   * excluded). `read`: what the resources among them became.
   */
  readyIdsOf(localIds: readonly string[], read?: ReadonlyMap<string, readonly AttachmentId[]>): AttachmentId[] {
    const out: AttachmentId[] = [];
    for (const id of localIds) {
      const d = this.find(id);
      if (d && d.status === 'ready' && d.meta) out.push(d.meta.id);
      else if (d?.resource) out.push(...(read?.get(id) ?? []));
    }
    return out;
  }

  /** Remove exactly these drafts (wherever they are); drafts added later are untouched. */
  removeMany(localIds: readonly string[], opts: { deferRevoke?: boolean } = {}): void {
    const byKey = new Map<string, Set<string>>();
    for (const id of localIds) {
      const key = this.keyOf.get(id);
      if (key === undefined) continue;
      let set = byKey.get(key);
      if (!set) byKey.set(key, (set = new Set()));
      set.add(id);
    }
    const urls: Array<string | null> = [];
    for (const [key, ids] of byKey) {
      const list = this.get(key);
      for (const d of list) {
        if (!ids.has(d.localId)) continue;
        urls.push(d.previewUrl);
        this.sources.delete(d.localId);
        this.keyOf.delete(d.localId);
        this.dropSlot(d.localId);
      }
      const next = list.filter((d) => !ids.has(d.localId));
      if (next.length) this.lists.set(key, next);
      else this.lists.delete(key);
      this.emit(key);
    }
    if (opts.deferRevoke) setTimeout(() => urls.forEach(revoke), 10_000);
    else urls.forEach(revoke);
  }

  /**
   * Put already-uploaded attachments back into a composer as ready chips (queued messages handed
   * back by Stop). Ids already in that composer are skipped. Image thumbnails are fetched from the
   * daemon (the original blob URLs were revoked). Retry does nothing on these (no local source).
   */
  restore(key: string, metas: readonly AttachmentMeta[]): AttachmentDraft[] {
    const have = new Set(this.get(key).map((d) => d.meta?.id).filter(Boolean));
    const added: AttachmentDraft[] = [];
    for (const meta of metas) {
      if (have.has(meta.id)) continue;
      have.add(meta.id);
      const kind = draftKind(meta);
      const width = meta.kind.type === 'image' ? meta.kind.width || null : null;
      const height = meta.kind.type === 'image' ? meta.kind.height || null : null;
      const d: AttachmentDraft = {
        localId: `att_local_${++this.seq}`,
        name: meta.name,
        mime: meta.mime,
        size: meta.size,
        kind,
        width,
        height,
        previewUrl: null,
        status: 'ready',
        meta,
        error: null,
        tokens: estimateAttachmentTokens(kind, meta.size, width, height),
      };
      this.keyOf.set(d.localId, key);
      added.push(d);
    }
    if (!added.length) return added;
    this.lists.set(key, [...this.get(key), ...added]);
    this.emit(key);
    for (const d of added) {
      if (d.kind !== 'image') continue;
      void Promise.resolve()
        .then(() => this.getBridge().downloadAttachment(d.meta!.id))
        .then((bytes) => {
          if (!this.keyOf.has(d.localId) || !bytes.byteLength) return;
          const url = makeUrl(new Blob([bytes], { type: d.mime }));
          if (url) this.patch(d.localId, { previewUrl: url });
        })
        .catch(() => {});
    }
    return added;
  }

  /** The meta of an attachment uploaded in this window, if remembered. */
  metaFor(id: AttachmentId): AttachmentMeta | undefined {
    return this.metas.get(id);
  }

  /** Resolves when no draft of this composer is uploading. */
  settled(key: string): Promise<void> {
    if (!this.get(key).some((d) => d.status === 'uploading')) return Promise.resolve();
    return new Promise((resolve) => {
      const off = this.subscribe(key, () => {
        if (this.get(key).some((d) => d.status === 'uploading')) return;
        off();
        resolve();
      });
    });
  }

  /** Move drafts to another key (Home composer → the session it just created). */
  move(from: string, to: string): void {
    const list = this.get(from);
    if (!list.length || from === to) return;
    this.lists.delete(from);
    this.lists.set(to, [...this.get(to), ...list]);
    for (const d of list) this.keyOf.set(d.localId, to);
    this.emit(from);
    this.emit(to);
  }

  private find(localId: string): AttachmentDraft | undefined {
    const key = this.keyOf.get(localId);
    return key === undefined ? undefined : this.get(key).find((x) => x.localId === localId);
  }

  private patch(localId: string, patch: Partial<AttachmentDraft>): void {
    const key = this.keyOf.get(localId);
    if (key === undefined) return;
    const list = this.get(key);
    const i = list.findIndex((x) => x.localId === localId);
    if (i < 0) return;
    const prev = list[i]!;
    const next = { ...prev, ...patch };
    next.tokens = estimateAttachmentTokens(next.kind, next.size, next.width, next.height);
    const copy = list.slice();
    copy[i] = next;
    this.lists.set(key, copy);
    this.emit(key);
  }

  private async upload(localId: string): Promise<void> {
    await this.slot();
    this.holding.add(localId);
    const transfer = new AbortController();
    this.transfers.set(localId, transfer);
    try {
      const src = this.sources.get(localId);
      const key = this.keyOf.get(localId);
      const d = key === undefined ? undefined : this.get(key).find((x) => x.localId === localId);
      if (!src || !d) return;
      const bridge = this.getBridge();
      const signal = transfer.signal;
      let meta: AttachmentMeta;
      // A real path (Electron pick/drop) uploads in main without copying bytes through the
      // renderer and records `source_path`; everything else sends bytes.
      const byPath = !!src.path && (bridge.kind === 'electron' || (!src.file && !src.bytes));
      if (byPath) meta = await bridge.uploadPath(src.path!, src.sessionId, { signal });
      else {
        const bytes = src.bytes ?? (src.file ? await src.file.arrayBuffer() : null);
        if (!bytes) throw new Error('The file could not be read.');
        if (signal.aborted) return;
        meta = await bridge.uploadAttachment({ name: d.name, mime: d.mime, bytes }, src.sessionId, { signal });
      }
      this.metas.set(meta.id, meta);
      if (this.metas.size > META_CACHE) this.metas.delete(this.metas.keys().next().value as AttachmentId);
      if (!this.sources.has(localId)) return; // removed while uploading
      const dims = meta.kind.type === 'image' && meta.kind.width > 0 ? { width: meta.kind.width, height: meta.kind.height } : {};
      this.patch(localId, { status: 'ready', meta, error: null, size: meta.size || d.size, ...dims });
    } catch (e) {
      if (!this.sources.has(localId)) return;
      this.patch(localId, { status: 'error', error: uploadError(e) });
    } finally {
      if (this.transfers.get(localId) === transfer) this.transfers.delete(localId);
      // A draft removed while uploading gave its slot back already (dropSlot).
      if (this.holding.delete(localId)) this.release();
    }
  }

  /**
   * A draft went away: cancel its transfer (the daemon never gets the rest of the file) and free
   * its upload slot now, so abandoned uploads never block new ones.
   */
  private dropSlot(localId: string): void {
    const transfer = this.transfers.get(localId);
    if (transfer) {
      this.transfers.delete(localId);
      transfer.abort();
    }
    if (this.holding.delete(localId)) this.release();
  }

  private slot(): Promise<void> {
    if (this.active < MAX_PARALLEL) {
      this.active++;
      return Promise.resolve();
    }
    return new Promise((resolve) => this.waiting.push(() => (this.active++, resolve())));
  }

  private release(): void {
    this.active--;
    this.waiting.shift()?.();
  }

  private emit(key: string): void {
    this.listeners.get(key)?.forEach((cb) => cb());
    if (this.anyListeners.size) for (const cb of [...this.anyListeners]) cb();
  }
}

function uploadError(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  if (/413|too large/i.test(msg)) return 'Too large for the daemon.';
  if (/disconnected|ECONNREFUSED|fetch/i.test(msg)) return 'Upload failed: the daemon is not reachable.';
  return `Upload failed: ${msg.replace(/^Error:\s*/, '')}`;
}

function makeUrl(blob: Blob): string | null {
  try {
    return typeof URL.createObjectURL === 'function' ? URL.createObjectURL(blob) : null;
  } catch {
    return null;
  }
}

function revoke(url: string | null): void {
  if (!url) return;
  try {
    URL.revokeObjectURL(url);
  } catch {
    /* ignore */
  }
}

/** React binding: the drafts of one composer. */
export function useDrafts(drafts: AttachmentDrafts, key: string): readonly AttachmentDraft[] {
  const subscribe = useCallback((cb: () => void) => drafts.subscribe(key, cb), [drafts, key]);
  const get = () => drafts.get(key);
  return useSyncExternalStore(subscribe, get, get);
}
