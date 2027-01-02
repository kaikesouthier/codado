/**
 * The models a chat's agents may use (docs/TEAMS_PLAN.md): a session's list (`meta.agent_options`),
 * the one picked for the next new chat, or the default for new chats (`agent_models`). Empty: no
 * list, agents run on the chat's model. Lane "ui".
 */
import { useEffect, useState } from 'react';
import { setAgentOptions, updateConfig, useAgentOptions, useConfig, useModels } from '@/lib/api';
import { findModel, modelLabel } from '@/lib/format';
import type { ConfigView, ModelInfo, ModelRef, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { pushToast } from '../app/toastStore';

/** The most models a list holds (`agent_models::MAX_MODELS` in the daemon). */
export const MAX_AGENT_MODELS = 20;

/** The list picked on Home for the next chat; null = the default. */
export const HOME_AGENT_MODELS_KEY = 'home:agent-models';

const NONE: readonly ModelRef[] = Object.freeze([]);

/** An older daemon does not send `agent_models`: the lists stay hidden. */
export function agentModelsSupported(config: ConfigView | null | undefined): boolean {
  return config?.agent_models !== undefined;
}

export interface AgentModelsTarget {
  supported: boolean;
  list: readonly ModelRef[];
  /** The default for new chats. */
  standard: readonly ModelRef[];
  set(next: readonly ModelRef[]): void;
}

const failed = (e: unknown) => pushToast({ kind: 'error', title: "Couldn't change the models for agents", body: e instanceof Error ? e.message : String(e), ttl: 6000 });

export function setDefaultAgentModels(list: readonly ModelRef[]): Promise<void> {
  return updateConfig({ agent_models: [...list] }).then(
    () => undefined,
    (e: unknown) => void failed(e),
  );
}

/** Saves go out one after the other, so the last one chosen is the one that stays. */
let saving: Promise<unknown> = Promise.resolve();

/** A list shown before the daemon confirmed it. `saved`: it did, and its news may still be on the way. */
interface Chosen {
  key: string;
  list: readonly ModelRef[];
  saved?: boolean;
}

/** The list a composer (or Settings) shows and changes. */
export function useAgentModels(kind: 'session' | 'home' | 'default', sid: SessionId | null): AgentModelsTarget {
  const config = useConfig();
  const session = useAgentOptions(kind === 'session' ? sid : null).models ?? NONE;
  const [home] = useUiValue<ModelRef[] | null>(HOME_AGENT_MODELS_KEY, null);
  const standard = config?.agent_models ?? NONE;
  const key = `${kind}:${sid ?? ''}`;
  const confirmed = kind === 'session' ? session : kind === 'home' ? (home ?? standard) : standard;
  // The next pick builds on this one, not on what the daemon last said: two quick ones both count.
  const [chosen, setChosen] = useState<Chosen | null>(null);
  const shownKey = confirmed.join('\n');
  useEffect(() => {
    setChosen((c) => (c?.saved || c?.key !== key ? null : c));
  }, [shownKey, key]);
  const save = (next: readonly ModelRef[]) => {
    const mine: Chosen = { key, list: next };
    setChosen(mine);
    const send = async () => (kind === 'default' ? (await updateConfig({ agent_models: [...next] })).agent_models : (await setAgentOptions(sid!, { models: [...next] }))?.models);
    saving = saving.then(send).then(
      (stored) => setChosen((c) => (c === mine ? { key, list: stored ?? next, saved: true } : c)),
      (e: unknown) => {
        failed(e);
        setChosen((c) => (c === mine ? null : c));
      },
    );
  };
  // Saved and confirmed: the daemon's list is the one to show.
  const pending = chosen && chosen.key === key && !(chosen.saved && chosen.list.join('\n') === shownKey) ? chosen : null;
  return {
    supported: agentModelsSupported(config),
    list: pending ? pending.list : confirmed,
    standard,
    set: (next) => {
      if (kind === 'home') setUiValue(HOME_AGENT_MODELS_KEY, [...next]);
      else if (kind === 'default' || sid) save(next);
    },
  };
}

/** The list a new chat needs that its daemon would not give it by itself; null = the default will do. */
export function homeAgentModels(config: ConfigView | null | undefined): ModelRef[] | null {
  const picked = getUiValue<ModelRef[] | null>(HOME_AGENT_MODELS_KEY, null);
  return !picked || !agentModelsSupported(config) || sameList(picked, config?.agent_models ?? NONE) ? null : picked;
}

export function sameList(a: readonly ModelRef[], b: readonly ModelRef[]): boolean {
  return a.length === b.length && a.every((m) => b.includes(m));
}

/** "GLM-5.3, DeepSeek V4.1 Flash", for a tooltip or a settings row. */
export function useModelNames(list: readonly ModelRef[]): string {
  const models = useModels();
  return list.map((m) => modelLabel(models, m)).join(', ');
}

/** A listed model the catalog no longer has. */
export function isGone(models: readonly ModelInfo[], loaded: boolean, ref: ModelRef): boolean {
  return loaded && !findModel(models, ref);
}

/** "256k", "1M", "1.5m", "200,000" → tokens; null when it is not a size a model can have. */
export function parseContextSize(text: string): number | null {
  const m = /^(\d+(?:[.,]\d+)*)\s*([km]?)$/i.exec(text.trim());
  if (!m) return null;
  const unit = m[2]!.toLowerCase();
  // With a unit a comma is a decimal point ("1,5M"), without one it groups thousands.
  const n = unit ? Number(m[1]!.replace(',', '.')) * (unit === 'k' ? 1_000 : 1_000_000) : Number(m[1]!.replace(/[.,]/g, ''));
  const tokens = Math.round(n);
  return Number.isFinite(tokens) && tokens >= 4_000 && tokens <= 20_000_000 ? tokens : null;
}
