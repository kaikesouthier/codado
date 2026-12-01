// Bundles electron/main.ts and electron/preload.ts with esbuild → out/main.cjs, out/preload.cjs.
// Usage: node scripts/build-electron.mjs [--watch] [--dev]
// Lane "shell".
import { build, context } from 'esbuild';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const watch = process.argv.includes('--watch');
const dev = process.argv.includes('--dev') || watch;

/** @type {import('esbuild').BuildOptions} */
const common = {
  absWorkingDir: root,
  bundle: true,
  platform: 'node',
  format: 'cjs',
  target: 'node24',
  sourcemap: dev ? 'inline' : true,
  minify: !dev,
  logLevel: 'info',
  // `electron` is provided at runtime; ws's optional native addons are not used.
  external: ['electron', 'bufferutil', 'utf-8-validate'],
  define: { 'process.env.NODE_ENV': JSON.stringify(dev ? 'development' : 'production') },
};

const entries = [
  { entryPoints: ['electron/main.ts'], outfile: 'out/main.cjs' },
  { entryPoints: ['electron/preload.ts'], outfile: 'out/preload.cjs' },
];

/** Plugin hook so scripts/dev.mjs can restart Electron after a rebuild. */
export function onRebuild(cb) {
  return { name: 'codado-rebuild', setup: (b) => b.onEnd((r) => r.errors.length === 0 && cb()) };
}

export async function buildElectron({ watchMode = false, onEnd } = {}) {
  const plugins = onEnd ? [onRebuild(onEnd)] : [];
  if (!watchMode) {
    await Promise.all(entries.map((e) => build({ ...common, ...e, plugins })));
    return null;
  }
  const ctxs = await Promise.all(entries.map((e) => context({ ...common, ...e, plugins })));
  await Promise.all(ctxs.map((c) => c.watch()));
  return ctxs;
}

// Run directly (not imported by dev.mjs).
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await buildElectron({ watchMode: watch });
}
