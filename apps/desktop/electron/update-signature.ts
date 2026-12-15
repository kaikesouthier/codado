/**
 * Signed releases (docs/UPDATES_PLAN.md, "Signed releases"). The updater installs a release only
 * when its SHA256SUMS.txt carries a valid signature (SHA256SUMS.txt.sig) from a key built into this
 * app (release-keys.json). The maintainer signs on their own computer before publishing the draft
 * (`node scripts/release-key.mjs sign vX.Y.Z`); the private key never reaches GitHub, so a stolen
 * GitHub login, token or workflow step cannot ship an update that installed apps accept.
 *
 * SHA256SUMS.txt.sig is text:
 *
 *     codado release signature 1
 *     version 0.6.0
 *     key <base64 of the 32-byte Ed25519 public key>
 *     sig <base64 of the 64-byte Ed25519 signature>
 *
 * The signed message is the first two lines (each ending in LF) followed by the exact bytes of
 * SHA256SUMS.txt, so a signature names the version it is for. scripts/release-key.mjs writes and
 * checks the same format (a test signs with it and verifies here).
 *
 * Fails closed: no key built in, no signature, another version, an unknown key or a bad signature
 * all refuse the update. Nothing (no setting, environment variable or option main.ts sets) changes
 * the keys or skips the check; only tests pass their own keys. Pure Node (vitest covers it).
 */
import { createPublicKey, verify } from 'node:crypto';
import releaseKeys from './release-keys.json';

export const SIG_FILE = 'SHA256SUMS.txt.sig';
export const SIG_HEADER = 'codado release signature 1';
/** The signature file is a few hundred bytes; anything much larger is not one. */
export const MAX_SIG = 4 * 1024;

/** The public keys this build trusts (base64, raw 32-byte Ed25519). */
export const BUILT_IN_KEYS: readonly string[] = Object.freeze([...(releaseKeys.keys as string[])]);

export interface Authenticity {
  /** The update may be installed. */
  ok: boolean;
  /** One line for the log, and the reason when `ok` is false. */
  detail: string;
}

export interface ParsedSignature {
  version: string;
  key: string;
  sig: Buffer;
}

const B64 = /^[A-Za-z0-9+/]+={0,2}$/;

function b64(value: string, bytes: number): Buffer | null {
  if (!B64.test(value)) return null;
  const buf = Buffer.from(value, 'base64');
  return buf.length === bytes && buf.toString('base64') === value ? buf : null;
}

/** The signature file's fields, or null when it is not one (wrong header, a missing or extra line). */
export function parseSignature(text: string): ParsedSignature | null {
  const lines = text.replace(/\r\n/g, '\n').replace(/\n+$/, '').split('\n');
  if (lines.length !== 4 || lines[0] !== SIG_HEADER) return null;
  const field = (line: string, name: string) => (line.startsWith(`${name} `) ? line.slice(name.length + 1).trim() : null);
  const version = field(lines[1], 'version');
  const key = field(lines[2], 'key');
  const sigText = field(lines[3], 'sig');
  if (!version || !/^\d+\.\d+\.\d+([-+][0-9A-Za-z.+-]+)?$/.test(version) || !key || !sigText) return null;
  if (!b64(key, 32)) return null;
  const sig = b64(sigText, 64);
  return sig ? { version, key, sig } : null;
}

/** The bytes a signature covers: the header and version lines, then SHA256SUMS.txt as served. */
export function signedMessage(version: string, sums: Uint8Array): Buffer {
  return Buffer.concat([Buffer.from(`${SIG_HEADER}\nversion ${version}\n`, 'utf8'), Buffer.from(sums)]);
}

function publicKey(raw: string) {
  return createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(raw, 'base64').toString('base64url') }, format: 'jwk' });
}

/**
 * Whether `sigText` is a valid signature of `sums` for release `version` by one of `keys`.
 * `sums` must be the exact bytes that are then parsed (never fetched twice).
 */
export function verifySums(sums: Uint8Array, sigText: string, version: string, keys: readonly string[] = BUILT_IN_KEYS): Authenticity {
  if (keys.length === 0) {
    return { ok: false, detail: 'this copy of codado has no release key built in, so it cannot check that an update comes from codado' };
  }
  const parsed = parseSignature(sigText);
  if (!parsed) return { ok: false, detail: `${SIG_FILE} is not a codado release signature` };
  if (parsed.version !== version) {
    return { ok: false, detail: `${SIG_FILE} is for version ${parsed.version}, not ${version}` };
  }
  if (!keys.includes(parsed.key)) {
    return { ok: false, detail: `${SIG_FILE} is signed with a key this copy of codado does not trust` };
  }
  let good = false;
  try {
    good = verify(null, signedMessage(version, sums), publicKey(parsed.key), parsed.sig);
  } catch {
    good = false;
  }
  if (!good) return { ok: false, detail: `${SIG_FILE} does not match SHA256SUMS.txt: the release files were changed after they were signed` };
  return { ok: true, detail: `SHA256SUMS.txt is signed by codado's release key ${parsed.key.slice(0, 12)}…` };
}
