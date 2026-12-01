/**
 * Test helpers for lane "ui" component tests: a MockBridge-backed client and a settle() that lets
 * the mock answer and flushes the store's frame batch. Imported by *.test.tsx only.
 */
import { act } from '@testing-library/react';
import { initBridge } from '@/lib/bridge';
import { client } from '@/lib/client';
import { createMockBridge, type MockBridgeOptions } from '@/lib/mock/bridge';
import { store } from '@/lib/store/store';

export async function settle(ms = 20): Promise<void> {
  await act(async () => {
    await new Promise((r) => setTimeout(r, ms));
    store.flush();
  });
}

/** Start the client on a mock daemon and wait for the session list. */
export async function startMock(opts: MockBridgeOptions = {}) {
  const bridge = createMockBridge({ stream: false, latencyMs: 0, ...opts });
  initBridge(bridge);
  client.start(bridge);
  for (let i = 0; i < 100 && store.sessions.size === 0; i++) await settle(10);
  await settle(30);
  return bridge;
}

export { store };
