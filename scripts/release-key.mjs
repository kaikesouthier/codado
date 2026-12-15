#!/usr/bin/env node
// Release signing (docs/UPDATES_PLAN.md "Signed releases", docs/VERSIONING.md "Making a release").
// The desktop app installs an update only when the release's SHA256SUMS.txt carries a signature,
// SHA256SUMS.txt.sig, from a key listed in apps/desktop/electron/release-keys.json. The private key
// stays on the maintainer's computer, encrypted with a passphrase; GitHub never sees it, so a
// stolen GitHub login, token or workflow step cannot ship an update installed apps accept.
//
//   node scripts/release-key.mjs keygen [--out <file>]
//       Once. Makes a key pair: the private key goes to <file> (default
//       ~/.codado-release/release-key.json), encrypted with a passphrase you type twice; the
//       public key is added to apps/desktop/electron/release-keys.json (commit that). Never
//       overwrites a key file. Keep a copy of the key file somewhere offline (a USB stick): without
//       it, installed apps can only be updated by hand.
//   node scripts/release-key.mjs sign <tag> [--key <file>]
//       Per release, after the workflow made the draft. Checks that the draft's tag is the commit
//       your local tag names, downloads every file of the draft and checks it against the draft's
//       SHA256SUMS.txt (which must list exactly those files), shows what you are about to sign, and
//       on your "y" and passphrase signs it and uploads SHA256SUMS.txt.sig to the draft. Then
//       publish: gh release edit <tag> --draft=false --latest
//   node scripts/release-key.mjs sign-file <SHA256SUMS.txt> --version <X.Y.Z> [--key <file>]
//       Signs a local SHA256SUMS.txt (writes <file>.sig), for a release made by hand.
//   node scripts/release-key.mjs verify <SHA256SUMS.txt> --version <X.Y.Z> [--sig <file>]
//       Checks a signature against release-keys.json (exit 1 when it does not hold).
//   node scripts/release-key.mjs check
//       Fails unless release-keys.json lists a key. The release workflow runs it: an app built
//       without one could never update itself.
//
// Ed25519 from node:crypto; the key file is scrypt (N=2^17, r=8, p=1) + AES-256-GCM. No
// dependencies. Uses `gh` and `git` for `sign` (no shell: arguments are passed as they are).
import { createCipheriv, createDecipheriv, createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, scryptSync, sign, verify } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { SUMS_FILE, sums as computeSums } from './release-files.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
export const KEYS_FILE = join(root, 'apps', 'desktop', 'electron', 'release-keys.json');
export const KEYS_PATH_IN_REPO = 'apps/desktop/electron/release-keys.json';
export const SIG_FILE = `${SUMS_FILE}.sig`;
export const SIG_HEADER = 'codado release signature 1';
const KEY_FORMAT = 'codado release key 1';
const DEFAULT_KEY = join(os.homedir(), '.codado-release', 'release-key.json');
const MIN_PASSPHRASE = 12;
const SCRYPT = { N: 1 << 17, r: 8, p: 1 };

// ---------------------------------------------------------------------------------------------
// Keys

const rawPublic = (publicKey) => Buffer.from(publicKey.export({ format: 'jwk' }).x, 'base64url').toString('base64');

function kdf(passphrase, salt, params) {
  return scryptSync(Buffer.from(passphrase, 'utf8'), salt, 32, { N: params.N, r: params.r, p: params.p, maxmem: 256 * 1024 * 1024 });
}

/** A new key pair: `{ file, pub }`, `file` being the encrypted key file's JSON. */
export function generateKey(passphrase, params = SCRYPT) {
  if (typeof passphrase !== 'string' || passphrase.length < MIN_PASSPHRASE) throw new Error(`the passphrase must be at least ${MIN_PASSPHRASE} characters`);
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const salt = randomBytes(16);
  const iv = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', kdf(passphrase, salt, params), iv);
  const data = Buffer.concat([cipher.update(privateKey.export({ type: 'pkcs8', format: 'der' })), cipher.final()]);
  const pub = rawPublic(publicKey);
  const file = {
    format: KEY_FORMAT,
    public: pub,
    kdf: { name: 'scrypt', N: params.N, r: params.r, p: params.p, salt: salt.toString('base64') },
    cipher: { name: 'aes-256-gcm', iv: iv.toString('base64'), tag: cipher.getAuthTag().toString('base64') },
    data: data.toString('base64'),
  };
  return { file, pub };
}

/** The private key in a key file. Throws for a wrong passphrase or a damaged file. */
export function openKey(file, passphrase) {
  if (file?.format !== KEY_FORMAT || file.kdf?.name !== 'scrypt' || file.cipher?.name !== 'aes-256-gcm') throw new Error('not a codado release key file');
  const decipher = createDecipheriv('aes-256-gcm', kdf(passphrase, Buffer.from(file.kdf.salt, 'base64'), file.kdf), Buffer.from(file.cipher.iv, 'base64'));
  decipher.setAuthTag(Buffer.from(file.cipher.tag, 'base64'));
  let der;
  try {
    der = Buffer.concat([decipher.update(Buffer.from(file.data, 'base64')), decipher.final()]);
  } catch {
    throw new Error('wrong passphrase (or a damaged key file)');
  }
  const privateKey = createPrivateKey({ key: der, format: 'der', type: 'pkcs8' });
  if (rawPublic(createPublicKey(privateKey)) !== file.public) throw new Error('the key file does not match its own public key');
  return { privateKey, pub: file.public };
}

/** The keys a release-keys.json text lists (each a base64 32-byte Ed25519 public key). */
export function parseKeys(text) {
  const json = JSON.parse(text);
  if (!Array.isArray(json?.keys)) throw new Error('release-keys.json has no "keys" list');
  for (const k of json.keys) {
    if (typeof k !== 'string' || Buffer.from(k, 'base64').length !== 32 || Buffer.from(k, 'base64').toString('base64') !== k) throw new Error(`release-keys.json lists something that is not a public key: ${JSON.stringify(k)}`);
  }
  return json.keys;
}

/** release-keys.json text with `pub` added (kept as it is when already there). */
export function addKey(text, pub) {
  const json = JSON.parse(text);
  parseKeys(text);
  if (!json.keys.includes(pub)) json.keys.push(pub);
  return `${JSON.stringify(json, null, 2)}\n`;
}

// ---------------------------------------------------------------------------------------------
// Signatures (the format apps/desktop/electron/update-signature.ts reads)

const signedMessage = (version, sums) => Buffer.concat([Buffer.from(`${SIG_HEADER}\nversion ${version}\n`, 'utf8'), Buffer.from(sums)]);

/** SHA256SUMS.txt.sig text for `sums` (the exact bytes) of release `version`. */
export function signSums(sums, version, key) {
  if (!/^\d+\.\d+\.\d+([-+][0-9A-Za-z.+-]+)?$/.test(version)) throw new Error(`not a version: ${version}`);
  const sig = sign(null, signedMessage(version, sums), key.privateKey).toString('base64');
  return `${SIG_HEADER}\nversion ${version}\nkey ${key.pub}\nsig ${sig}\n`;
}

/** Whether `sigText` signs `sums` for `version` with one of `keys`: `{ ok, detail }`. */
export function checkSignature(sums, sigText, version, keys) {
  const lines = sigText.replace(/\r\n/g, '\n').replace(/\n+$/, '').split('\n');
  const field = (i, name) => (lines[i]?.startsWith(`${name} `) ? lines[i].slice(name.length + 1).trim() : null);
  if (lines.length !== 4 || lines[0] !== SIG_HEADER) return { ok: false, detail: 'not a codado release signature' };
  const [v, key, sig] = [field(1, 'version'), field(2, 'key'), field(3, 'sig')];
  if (v !== version) return { ok: false, detail: `signed for version ${v}, not ${version}` };
  if (!keys.includes(key)) return { ok: false, detail: 'signed with a key release-keys.json does not list' };
  const publicKey = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(key, 'base64').toString('base64url') }, format: 'jwk' });
  let good = false;
  try {
    good = verify(null, signedMessage(version, sums), publicKey, Buffer.from(sig ?? '', 'base64'));
  } catch {
    good = false;
  }
  return good ? { ok: true, detail: `signed by ${key}` } : { ok: false, detail: 'the signature does not match these sums' };
}

// ---------------------------------------------------------------------------------------------
// The command line

function arg(rest, name) {
  const i = rest.indexOf(name);
  return i >= 0 ? rest[i + 1] : undefined;
}

/** A line typed at the terminal, not echoed. */
function askHidden(question) {
  if (!process.stdin.isTTY) return Promise.reject(new Error('run this in a terminal: the passphrase is typed, never passed in'));
  return new Promise((resolveAnswer, reject) => {
    const stdin = process.stdin;
    process.stdout.write(question);
    stdin.setRawMode(true);
    stdin.resume();
    stdin.setEncoding('utf8');
    let text = '';
    const done = (err) => {
      stdin.off('data', onData);
      stdin.setRawMode(false);
      stdin.pause();
      process.stdout.write('\n');
      if (err) reject(err);
      else resolveAnswer(text);
    };
    const onData = (chunk) => {
      for (const ch of chunk) {
        if (ch === '\r' || ch === '\n') return done();
        if (ch === '\u0003') return done(new Error('cancelled'));
        if (ch === '\u007f' || ch === '\b') text = text.slice(0, -1);
        else text += ch;
      }
    };
    stdin.on('data', onData);
  });
}

function askLine(question) {
  if (!process.stdin.isTTY) return Promise.reject(new Error('run this in a terminal'));
  return new Promise((resolveAnswer) => {
    process.stdout.write(question);
    process.stdin.resume();
    process.stdin.setEncoding('utf8');
    process.stdin.once('data', (d) => {
      process.stdin.pause();
      resolveAnswer(String(d).trim());
    });
  });
}

const run = (cmd, args, opts = {}) => execFileSync(cmd, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], ...opts }).trim();

async function loadKey(rest) {
  const file = resolve(arg(rest, '--key') ?? DEFAULT_KEY);
  if (!existsSync(file)) throw new Error(`no key file at ${file} (make one with: node scripts/release-key.mjs keygen)`);
  const passphrase = await askHidden(`Passphrase for ${file}: `);
  return openKey(JSON.parse(readFileSync(file, 'utf8')), passphrase);
}

async function keygen(rest) {
  const out = resolve(arg(rest, '--out') ?? DEFAULT_KEY);
  if (existsSync(out)) throw new Error(`${out} already exists; a key file is never overwritten`);
  const a = await askHidden(`New passphrase (at least ${MIN_PASSPHRASE} characters): `);
  const b = await askHidden('Same passphrase again: ');
  if (a !== b) throw new Error('the two passphrases differ');
  console.log('Making the key (a few seconds)…');
  const { file, pub } = generateKey(a);
  mkdirSync(dirname(out), { recursive: true, mode: 0o700 });
  writeFileSync(out, `${JSON.stringify(file, null, 2)}\n`, { flag: 'wx', mode: 0o600 });
  writeFileSync(KEYS_FILE, addKey(readFileSync(KEYS_FILE, 'utf8'), pub));
  console.log(`Private key (encrypted): ${out}`);
  console.log(`Public key: ${pub}`);
  console.log(`Added to ${KEYS_PATH_IN_REPO}: commit it, so the next release trusts this key.`);
  console.log('Keep a copy of the key file offline (a USB stick). Without it, installed apps can only be updated by hand.');
}

async function signRelease(rest) {
  const tag = rest[0];
  if (!tag || !/^v\d+\.\d+\.\d+([-+][0-9A-Za-z.+-]+)?$/.test(tag)) throw new Error('usage: node scripts/release-key.mjs sign vX.Y.Z [--key <file>]');
  const version = tag.slice(1);
  const view = JSON.parse(run('gh', ['release', 'view', tag, '--json', 'isDraft,assets,url']));
  if (!view.isDraft) throw new Error(`${tag} is already published: sign a release while it is a draft`);
  const names = view.assets.map((a) => a.name);
  if (!names.includes(SUMS_FILE)) throw new Error(`the ${tag} draft has no ${SUMS_FILE}`);
  // The draft must be built from the commit your own tag names.
  const local = run('git', ['rev-parse', '--verify', `refs/tags/${tag}^{commit}`], { cwd: root });
  const remote = run('git', ['ls-remote', 'origin', `refs/tags/${tag}`, `refs/tags/${tag}^{}`], { cwd: root })
    .split('\n')
    .map((l) => l.split('\t'))
    .reduce((acc, [sha, ref]) => (ref?.endsWith('^{}') || !acc ? sha : acc), '');
  if (remote !== local) throw new Error(`origin's ${tag} is ${remote || 'missing'}, your ${tag} is ${local}: not signing`);
  // This key must be trusted by the app the release ships (or its next update fails), and any key
  // added since the last release is shown.
  const keysAtTag = parseKeys(run('git', ['show', `${local}:${KEYS_PATH_IN_REPO}`], { cwd: root }));
  let previous = [];
  try {
    const prevTag = run('git', ['describe', '--tags', '--abbrev=0', `${local}^`], { cwd: root });
    previous = parseKeys(run('git', ['show', `${prevTag}:${KEYS_PATH_IN_REPO}`], { cwd: root }));
  } catch {
    previous = [];
  }
  const added = keysAtTag.filter((k) => !previous.includes(k));
  const dir = mkdtempSync(join(os.tmpdir(), 'codado-sign-'));
  try {
    console.log(`Downloading the ${tag} draft (${names.length} files)…`);
    run('gh', ['release', 'download', tag, '--dir', dir, '--pattern', '*'], { stdio: ['ignore', 'pipe', 'inherit'] });
    const served = readFileSync(join(dir, SUMS_FILE));
    const mine = await computeSums(dir);
    if (Buffer.compare(Buffer.from(mine, 'utf8'), served) !== 0) {
      throw new Error(`the draft's ${SUMS_FILE} does not match its files (or lists other files):\n--- draft\n${served}--- files\n${mine}`);
    }
    console.log(`\n${tag} at ${local}\n${view.url}\n\n${served}`);
    if (added.length) console.log(`Keys added to ${KEYS_PATH_IN_REPO} since the last release:\n  ${added.join('\n  ')}\nMake sure each is yours.\n`);
    if ((await askLine(`Sign these files as codado ${version}? [y/N] `)).toLowerCase() !== 'y') throw new Error('not signed');
    const key = await loadKey(rest.slice(1));
    if (!keysAtTag.includes(key.pub)) throw new Error(`this key is not in ${KEYS_PATH_IN_REPO} at ${tag}: apps built from it would not trust their own next update`);
    const sig = signSums(served, version, key);
    const check = checkSignature(served, sig, version, keysAtTag);
    if (!check.ok) throw new Error(`the new signature does not check out: ${check.detail}`);
    writeFileSync(join(dir, SIG_FILE), sig);
    run('gh', ['release', 'upload', tag, join(dir, SIG_FILE), '--clobber']);
    console.log(`Signed. Publish it with: gh release edit ${tag} --draft=false --latest`);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

async function main(argv) {
  const [cmd, ...rest] = argv;
  if (cmd === 'keygen') return keygen(rest);
  if (cmd === 'sign') return signRelease(rest);
  if (cmd === 'sign-file') {
    const file = rest[0];
    const version = arg(rest, '--version');
    if (!file || !version) throw new Error('usage: sign-file <SHA256SUMS.txt> --version <X.Y.Z> [--key <file>]');
    const key = await loadKey(rest);
    writeFileSync(`${file}.sig`, signSums(readFileSync(file), version, key));
    console.log(`wrote ${file}.sig`);
    return;
  }
  if (cmd === 'verify') {
    const file = rest[0];
    const version = arg(rest, '--version');
    if (!file || !version) throw new Error('usage: verify <SHA256SUMS.txt> --version <X.Y.Z> [--sig <file>]');
    const r = checkSignature(readFileSync(file), readFileSync(arg(rest, '--sig') ?? `${file}.sig`, 'utf8'), version, parseKeys(readFileSync(KEYS_FILE, 'utf8')));
    console.log(r.detail);
    if (!r.ok) process.exitCode = 1;
    return;
  }
  if (cmd === 'check') {
    const keys = parseKeys(readFileSync(KEYS_FILE, 'utf8'));
    if (keys.length === 0) throw new Error(`${KEYS_PATH_IN_REPO} lists no release key: an app built now could never update itself (node scripts/release-key.mjs keygen)`);
    console.log(`${keys.length} release key(s) built in`);
    return;
  }
  console.error('usage: node scripts/release-key.mjs keygen [--out <file>] | sign <tag> [--key <file>] | sign-file <sums> --version <v> | verify <sums> --version <v> | check');
  process.exitCode = 2;
}

const same = (a, b) => (process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b);
if (process.argv[1] && same(resolve(process.argv[1]), fileURLToPath(import.meta.url))) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e.message);
    process.exit(1);
  });
}
