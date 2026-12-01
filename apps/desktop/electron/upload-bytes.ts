/**
 * Validation of the bytes the page hands to `uploadAttachment`, pure (the preload imports it and
 * vitest covers it). `new Uint8Array(anything)` coerces numbers into zero-filled buffers and
 * strings into nothing, so a bug in the page would upload an empty or zero-filled attachment
 * without a word; this refuses everything that is not exactly bytes. Lane "shell".
 */

const tag = (v: unknown): string => Object.prototype.toString.call(v);

/** `instanceof` fails for values from another realm (the page's world); the tag does not. */
const isArrayBuffer = (v: unknown): v is ArrayBuffer => tag(v) === '[object ArrayBuffer]';

/**
 * The exact bytes of an ArrayBuffer or of a typed array's window onto one (no copy). Throws a clear
 * error for anything else: numbers, strings, Blobs, DataViews, SharedArrayBuffer-backed views.
 */
export function toUploadBytes(v: unknown): Uint8Array {
  if (isArrayBuffer(v)) return new Uint8Array(v);
  if (ArrayBuffer.isView(v) && tag(v) !== '[object DataView]' && isArrayBuffer(v.buffer)) {
    return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
  }
  throw new Error('bad upload: bytes must be an ArrayBuffer');
}

/** The `{ name, mime, bytes }` payload main expects, or a thrown error naming what is wrong. */
export function toUploadPayload(file: unknown): { name: string; mime: string; bytes: Uint8Array } {
  const f = file as { name?: unknown; mime?: unknown; bytes?: unknown } | null | undefined;
  if (typeof f !== 'object' || f === null) throw new Error('bad upload: expected { name, mime, bytes }');
  if (typeof f.name !== 'string') throw new Error('bad upload: name must be a string');
  return { name: f.name, mime: typeof f.mime === 'string' ? f.mime : '', bytes: toUploadBytes(f.bytes) };
}
