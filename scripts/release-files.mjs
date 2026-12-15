#!/usr/bin/env node
// The files around a release's downloads (docs/VERSIONING.md "Making a release"). The release
// workflow (.github/workflows/release.yml in the public tree) runs both; they work locally too.
//
//   node scripts/release-files.mjs sums <dir> [--out <file>]
//       SHA256SUMS.txt for every file in <dir> (not SUMS files, not hidden files), sorted by name,
//       in GNU coreutils format: `<sha256 hex>  <name>` per line, LF. `sha256sum -c SHA256SUMS.txt`
//       checks a download, and the desktop app's updater (apps/desktop/electron/updates.ts) reads it.
//       The maintainer then signs it on their own computer (scripts/release-key.mjs sign), which adds
//       SHA256SUMS.txt.sig; signature files are never listed.
//   node scripts/release-files.mjs notes <version> [--out <file>]
//       The release notes: the body of `## [<version>]` in CHANGELOG.md, up to the next `## [`.
//
// Without --out the result goes to stdout.
import { createHash } from 'node:crypto';
import { createReadStream, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
export const SUMS_FILE = 'SHA256SUMS.txt';

/** SHA-256 of a file as lowercase hex, streamed (release files are 100+ MB). */
export function sha256File(file) {
  return new Promise((resolve, reject) => {
    const hash = createHash('sha256');
    createReadStream(file)
      .on('data', (chunk) => hash.update(chunk))
      .on('error', reject)
      .on('end', () => resolve(hash.digest('hex')));
  });
}

/** `SHA256SUMS.txt` text for `[{ name, sha256 }]`: sorted by name (byte order), one LF-ended line each. */
export function sumsText(entries) {
  for (const { name } of entries) {
    // One line per file, and a name `sha256sum -c` reads back as the same file.
    if (!name || /[\r\n\\]/.test(name) || name.startsWith('.')) throw new Error(`cannot list a file named ${JSON.stringify(name)}`);
  }
  const sorted = [...entries].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  return sorted.map(({ name, sha256 }) => `${sha256.toLowerCase()}  ${name}\n`).join('');
}

/** The files `sums` lists in `dir`: regular, not hidden, not a sums or signature file. */
export function releaseFiles(dir) {
  return readdirSync(dir)
    .filter((name) => !name.startsWith('.') && !/^SHA\d+SUMS/i.test(name) && !/\.(sig|asc|minisig)$/i.test(name))
    .filter((name) => statSync(join(dir, name)).isFile());
}

export async function sums(dir) {
  const names = releaseFiles(dir);
  if (names.length === 0) throw new Error(`no release files in ${dir}`);
  const entries = [];
  for (const name of names) entries.push({ name, sha256: await sha256File(join(dir, name)) });
  return sumsText(entries);
}

/** The body of `## [version]` in a CHANGELOG (without the heading), trimmed; throws when missing or empty. */
export function changelogNotes(changelog, version) {
  const lines = changelog.replace(/\r\n/g, '\n').split('\n');
  const escaped = version.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const start = lines.findIndex((l) => new RegExp(`^## \\[${escaped}\\]`).test(l));
  if (start < 0) throw new Error(`CHANGELOG.md has no "## [${version}]" section`);
  let end = lines.findIndex((l, i) => i > start && /^## \[/.test(l));
  if (end < 0) end = lines.length;
  const body = lines.slice(start + 1, end).join('\n').trim();
  if (!body) throw new Error(`the "## [${version}]" section of CHANGELOG.md is empty`);
  return `${body}\n`;
}

async function main(argv) {
  const [cmd, arg, ...rest] = argv;
  const i = rest.indexOf('--out');
  const out = i >= 0 ? rest[i + 1] : null;
  let text;
  if (cmd === 'sums' && arg) text = await sums(arg);
  else if (cmd === 'notes' && arg) text = changelogNotes(readFileSync(join(root, 'CHANGELOG.md'), 'utf8'), arg.replace(/^v/, ''));
  else {
    console.error('usage: node scripts/release-files.mjs sums <dir> [--out <file>] | notes <version> [--out <file>]');
    process.exit(2);
  }
  if (out) writeFileSync(out, text);
  else process.stdout.write(text);
}

const same = (a, b) => (process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b);
if (process.argv[1] && same(resolve(process.argv[1]), fileURLToPath(import.meta.url))) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e.message);
    process.exit(1);
  });
}
