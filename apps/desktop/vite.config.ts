import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
import { defineConfig, type Plugin } from 'vite';

/**
 * Production CSP (docs/desktop/PROTOCOL_ADDITIONS.md "Webview hardening"). Injected at build time
 * only: the dev server needs React Refresh's inline preamble. The renderer itself never talks to
 * the network in Electron (main owns the daemon connection); connect-src keeps the browser-bridge
 * dev/test mode working.
 */
const CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self' ws://127.0.0.1:* http://127.0.0.1:* ws://localhost:* http://localhost:*",
  "worker-src 'self' blob:",
  "object-src 'none'",
  "base-uri 'none'",
  'frame-src codado-canvas:',
  "form-action 'none'",
].join('; ');

function cspPlugin(): Plugin {
  return {
    name: 'codado-csp',
    apply: 'build',
    transformIndexHtml(html) {
      return html.replace('<head>', `<head>\n    <meta http-equiv="Content-Security-Policy" content="${CSP}" />`);
    },
  };
}

export default defineConfig({
  // Relative asset URLs: the packaged app serves dist/ from the app:// protocol.
  base: './',
  plugins: [react(), tailwindcss(), cspPlugin()],
  resolve: {
    alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
  },
  server: { port: 5199, strictPort: true, host: '127.0.0.1' },
  preview: { port: 4199, strictPort: true, host: '127.0.0.1' },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'chrome140',
    sourcemap: true,
    chunkSizeWarningLimit: 2000,
  },
  worker: { format: 'es' },
});
