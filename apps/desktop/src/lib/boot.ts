/**
 * App startup: pick + install the bridge, apply appearance before first paint, start the client,
 * reopen the last session. Owner: data lane. Called once by src/main.tsx.
 */
import { setActiveSession } from './api';
import { applyAppearance } from './appearance';
import { initBridge, selectBridge, type Bridge } from './bridge';
import { client } from './client';
import { warmHighlighter } from './highlight';

export async function bootstrap(): Promise<Bridge> {
  const bridge = initBridge(await selectBridge());
  applyAppearance(bridge.initialSettings, bridge);
  document.documentElement.dataset.platform = bridge.platform;
  document.documentElement.dataset.chrome = bridge.windowChrome;
  document.documentElement.style.setProperty('--winctl-reserved', `${bridge.windowControlsWidth}px`);
  client.start(bridge);
  const last = bridge.initialSettings.lastSessionId;
  if (last) setActiveSession(last);
  // Warm Shiki off the critical path.
  setTimeout(warmHighlighter, 500);
  return bridge;
}
