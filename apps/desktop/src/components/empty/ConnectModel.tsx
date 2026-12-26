import { KeyRound, HardDrive } from 'lucide-react';
import { useEffect, useState } from 'react';
import { fetchProviderPresets, useConfig, useProviders } from '@/lib/api';
import type { ProviderPreset } from '@/lib/protocol/types';
import { Button } from '../common';
import { openAddProvider, openSettings } from '../app/route';
import { anyProviderSetUp, providerEntries } from '../settings/ProvidersSection';

/** Whether no model can answer yet: the first start. False while that is not known. */
export function useNeedsProvider(): boolean {
  const config = useConfig();
  const statuses = useProviders();
  // Which services need a key is the daemon's knowledge; asked only when it decides something.
  const [presets, setPresets] = useState<readonly ProviderPreset[] | null>(null);
  const entries = config && statuses ? providerEntries(config.providers, statuses) : null;
  const maybe = !!entries && !entries.some((e) => e.config?.has_api_key || e.status?.connected);
  useEffect(() => {
    if (!maybe || presets) return;
    let live = true;
    void fetchProviderPresets().then((p) => live && setPresets(p ?? []), () => {});
    return () => {
      live = false;
    };
  }, [maybe, presets]);
  return maybe && !!presets && !anyProviderSetUp(entries, presets);
}

/** Home on the first start: nothing can be sent before a model provider is set up. */
export function ConnectModel() {
  return (
    <section aria-label="Connect a model" className="ui-card mb-6 rounded-lg border border-border bg-raised px-4 py-4 shadow-1">
      <h2 className="m-0 text-base font-semibold text-fg">First, connect a model</h2>
      <p className="mt-1 mb-3 text-sm text-fg-3">
        codado works with your own account at DeepSeek, Z.ai, OpenRouter, OpenAI, Gemini and others, or with a model on this computer through Ollama or LM Studio. Keys stay on this computer.
      </p>
      <div className="flex flex-wrap gap-2">
        <Button variant="primary" icon={<KeyRound size={14} strokeWidth={1.75} aria-hidden />} onClick={() => openSettings('providers')}>
          Add an API key
        </Button>
        <Button variant="secondary" icon={<HardDrive size={14} strokeWidth={1.75} aria-hidden />} onClick={openAddProvider}>
          Use a local model or another service
        </Button>
      </div>
    </section>
  );
}
