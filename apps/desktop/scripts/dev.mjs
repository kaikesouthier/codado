// `npm run dev` (mock daemon) / `npm run dev:live` (real daemon):
// Vite dev server for the renderer + esbuild watch for main/preload + Electron, restarted when the
// main or preload bundle changes. Lane "shell".
import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import electronPath from 'electron';
import { buildElectron } from './build-electron.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const mock = process.argv.includes('--mock');

const server = await createServer({ root, configFile: path.join(root, 'vite.config.ts') });
await server.listen();
const url = server.resolvedUrls?.local[0] ?? 'http://127.0.0.1:5199/';
console.log(`[dev] renderer at ${url}${mock ? ' (mock daemon)' : ''}`);

let child = null;
let restarting = false;
function startElectron() {
  child = spawn(String(electronPath), ['.'], {
    cwd: root,
    stdio: 'inherit',
    env: { ...process.env, VITE_DEV_SERVER_URL: url, ...(mock ? { CODADO_MOCK: '1' } : {}) },
  });
  child.on('exit', (code) => {
    if (restarting) return;
    console.log(`[dev] electron exited (${code ?? 'signal'})`);
    void server.close();
    process.exit(code ?? 0);
  });
}

let timer = null;
let first = true;
await buildElectron({
  watchMode: true,
  onEnd: () => {
    if (first) return;
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (!child) return startElectron();
      restarting = true;
      child.once('exit', () => {
        restarting = false;
        startElectron();
      });
      child.kill();
    }, 150);
  },
});
first = false;
startElectron();

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    child?.kill();
    void server.close();
    process.exit(0);
  });
}
