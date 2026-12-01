// Writes the installer/app icons from the procedural mark in electron/icons.ts:
//   build/icon.ico (Windows: 16–256), build/icon.png (512) and build/icons/<n>x<n>.png (Linux).
// Usage: node scripts/make-icons.mjs [--preview <dir>]   (Node ≥ 24 strips the TypeScript types.)
// Lane "shell".
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { AMBER, ACCENT, INK, WHITE, encodeIco, markPng } from '../electron/icons.ts';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const build = path.join(root, 'build');
mkdirSync(path.join(build, 'icons'), { recursive: true });

const ico = [16, 20, 24, 32, 40, 48, 64, 128, 256].map((size) => ({ size, png: markPng(size, { variant: 'color' }) }));
writeFileSync(path.join(build, 'icon.ico'), encodeIco(ico));
writeFileSync(path.join(build, 'icon.png'), markPng(512, { variant: 'color' }));
for (const size of [16, 24, 32, 48, 64, 128, 256, 512]) {
  writeFileSync(path.join(build, 'icons', `${size}x${size}.png`), markPng(size, { variant: 'color' }));
}
console.log(`icons written to ${path.relative(process.cwd(), build) || build}`);

const i = process.argv.indexOf('--preview');
if (i > 0 && process.argv[i + 1]) {
  const dir = path.resolve(process.argv[i + 1]);
  mkdirSync(dir, { recursive: true });
  const samples = {
    'color-256': markPng(256, { variant: 'color' }),
    'color-32': markPng(32, { variant: 'color' }),
    'tray-light-32-badge3': markPng(32, { variant: 'light', badge: { text: '3', fill: AMBER, ink: INK } }),
    'tray-dark-32-badge12': markPng(32, { variant: 'dark', badge: { text: '9+', fill: ACCENT, ink: WHITE } }),
    'tray-light-16': markPng(16, { variant: 'light' }),
    'tray-light-16-badge2': markPng(16, { variant: 'light', badge: { text: '2', fill: AMBER, ink: INK } }),
    'overlay-32-badge5': markPng(32, { variant: 'color', badge: { text: '5', fill: AMBER, ink: INK } }),
  };
  for (const [name, png] of Object.entries(samples)) writeFileSync(path.join(dir, `${name}.png`), png);
  console.log(`previews written to ${dir}`);
}
