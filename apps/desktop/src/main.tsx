import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles/globals.css';
import { App } from './App';
import { bootstrap } from './lib/boot';

/** Renderer entry (lane "ui"): bootstrap the bridge/store (lane "data"), then render. */
async function main() {
  await bootstrap();
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}

void main().catch((e: unknown) => {
  console.error('[codado] failed to start', e);
  const root = document.getElementById('root');
  if (root) root.textContent = `codado failed to start: ${String(e)}`;
});
