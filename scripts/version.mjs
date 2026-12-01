#!/usr/bin/env node
// The one version of codado (docs/VERSIONING.md): `[workspace.package].version` in Cargo.toml,
// mirrored in the desktop app's package.json and package-lock.json (the installer's name comes
// from package.json).
//
//   node scripts/version.mjs            print the version (fails if the copies disagree)
//   node scripts/version.mjs --check    only check that they agree
//   node scripts/version.mjs 0.3.0      set it everywhere, refresh Cargo.lock, and turn the
//                                       CHANGELOG's "Unreleased" section into "0.3.0 - <today>"
import { spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const FILES = {
  cargo: join(root, 'Cargo.toml'),
  pkg: join(root, 'apps', 'desktop', 'package.json'),
  lock: join(root, 'apps', 'desktop', 'package-lock.json'),
  changelog: join(root, 'CHANGELOG.md'),
};
const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;
const WORKSPACE_VERSION = /(\[workspace\.package\][^[]*?\nversion\s*=\s*")([^"]+)(")/;

const read = (f) => readFileSync(f, 'utf8');
/** Writes `text` with the line endings the file already had. */
function write(f, text, before) {
  const crlf = before.includes('\r\n');
  writeFileSync(f, crlf ? text.replace(/\r?\n/g, '\r\n') : text.replace(/\r\n/g, '\n'));
}

function versions() {
  const cargo = read(FILES.cargo).match(WORKSPACE_VERSION)?.[2];
  if (!cargo) throw new Error('Cargo.toml has no version under [workspace.package]');
  const pkg = JSON.parse(read(FILES.pkg)).version;
  const lock = JSON.parse(read(FILES.lock));
  return { 'Cargo.toml': cargo, 'package.json': pkg, 'package-lock.json': lock.version, 'package-lock.json (root package)': lock.packages?.['']?.version };
}

function check() {
  const v = versions();
  const wanted = v['Cargo.toml'];
  const off = Object.entries(v).filter(([, x]) => x !== wanted);
  if (off.length) {
    console.error(`version mismatch: Cargo.toml says ${wanted}, but ${off.map(([f, x]) => `${f} says ${x}`).join(', ')}`);
    console.error('fix with: node scripts/version.mjs ' + wanted);
    process.exit(1);
  }
  return wanted;
}

function set(next) {
  if (!SEMVER.test(next)) throw new Error(`not a version: ${next} (expected MAJOR.MINOR.PATCH)`);
  const cargo = read(FILES.cargo);
  write(FILES.cargo, cargo.replace(WORKSPACE_VERSION, `$1${next}$3`), cargo);

  const pkgText = read(FILES.pkg);
  const pkg = JSON.parse(pkgText);
  pkg.version = next;
  write(FILES.pkg, JSON.stringify(pkg, null, 2) + '\n', pkgText);

  const lockText = read(FILES.lock);
  const lock = JSON.parse(lockText);
  lock.version = next;
  if (lock.packages?.['']) lock.packages[''].version = next;
  write(FILES.lock, JSON.stringify(lock, null, 2) + '\n', lockText);

  // Cargo.lock names the workspace crates with their version: refresh just those entries.
  const cargoUpdate = spawnSync('cargo', ['update', '--workspace', '--offline'], { cwd: root, stdio: 'inherit' });
  if (cargoUpdate.status !== 0) console.warn('could not refresh Cargo.lock; run `cargo update --workspace` before a --locked build');

  const log = read(FILES.changelog);
  if (!log.includes(`## [${next}]`)) {
    const today = new Date().toISOString().slice(0, 10);
    // `[ \t]*`, not `\s*`: the blank line under the heading stays where it is.
    const opened = log.replace(/^## \[Unreleased\][ \t]*$/m, `## [Unreleased]\n\n## [${next}] - ${today}`);
    if (opened === log) console.warn('CHANGELOG.md has no "## [Unreleased]" section; add the release notes by hand');
    else write(FILES.changelog, opened, log);
  }
  console.log(`codado ${check()}`);
}

const arg = process.argv[2];
try {
  if (!arg) console.log(`codado ${check()}`);
  else if (arg === '--check') check();
  else set(arg);
} catch (e) {
  console.error(e.message);
  process.exit(1);
}
