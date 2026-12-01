/**
 * What a composer sends to: an existing session (dock), or Home (a session that does not exist
 * yet; its model / effort / mode / folder are picked locally and passed to `create_session`).
 */
import { setEffort as apiSetEffort, setModel as apiSetModel, setPermissionMode, useConfig, useModels, useSession, useSessions } from '@/lib/api';
import { findModel, modelRefOf } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef, PermissionMode, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { HOME_CWD_KEY } from '../app/route';

/** Composer key of the Home view (drafts, attachments). */
export type ComposerKey = string;
export const HOME_COMPOSER: ComposerKey = 'home';

export const HOME_MODEL_KEY = 'home:model';
export const HOME_EFFORT_KEY = 'home:effort';
export const HOME_MODE_KEY = 'home:mode';

export interface ComposerTarget {
  key: ComposerKey;
  sessionId: SessionId | null;
  model: ModelRef | null;
  modelInfo: ModelInfo | undefined;
  effort: Effort;
  mode: PermissionMode;
  running: boolean;
  cwd: string | null;
  setModel(ref: ModelRef, effort?: Effort): void;
  setEffort(effort: Effort): void;
  setMode(mode: PermissionMode): void;
}

const warn = (what: string) => (e: unknown) => console.warn(`[codado] ${what} failed`, e);

/** Effort to use with a model: keep the current one when offered, else the model's highest ≤ high. */
export function effortFor(model: ModelInfo | undefined, effort: Effort): Effort {
  const levels = model?.effort_levels ?? [];
  if (!levels.length || levels.includes(effort)) return effort;
  return levels.includes('high') ? 'high' : levels[levels.length - 1]!;
}

export function useComposerTarget(sessionId: SessionId | null): ComposerTarget {
  const session = useSession(sessionId);
  const models = useModels();
  const config = useConfig();
  const sessions = useSessions();
  const [homeModel] = useUiValue<ModelRef | null>(HOME_MODEL_KEY, null);
  const [homeEffort] = useUiValue<Effort | null>(HOME_EFFORT_KEY, null);
  const [homeMode] = useUiValue<PermissionMode | null>(HOME_MODE_KEY, null);
  const [homeCwd] = useUiValue<string | null>(HOME_CWD_KEY, null);

  if (sessionId) {
    const model = session?.model ?? null;
    return {
      key: sessionId,
      sessionId,
      model,
      modelInfo: findModel(models, model),
      effort: session?.effort ?? 'high',
      mode: session?.permission_mode ?? 'ask_writes',
      running: session?.status === 'running' || session?.status === 'awaiting_permission',
      cwd: session?.cwd ?? null,
      setModel: (ref, effort) => void apiSetModel(sessionId, ref, effort).catch(warn('set model')),
      setEffort: (e) => void apiSetEffort(sessionId, e).catch(warn('set effort')),
      setMode: (m) => void setPermissionMode(sessionId, m).catch(warn('set mode')),
    };
  }

  const model = homeModel ?? config?.default_model ?? (models[0] ? modelRefOf(models[0]) : null);
  const modelInfo = findModel(models, model);
  return {
    key: HOME_COMPOSER,
    sessionId: null,
    model,
    modelInfo,
    effort: effortFor(modelInfo, homeEffort ?? config?.default_effort ?? 'high'),
    mode: homeMode ?? config?.permission_mode ?? 'ask_writes',
    running: false,
    cwd: homeCwd ?? sessions[0]?.cwd ?? null,
    setModel: (ref, effort) => {
      setUiValue(HOME_MODEL_KEY, ref);
      if (effort) setUiValue(HOME_EFFORT_KEY, effort);
    },
    setEffort: (e) => setUiValue(HOME_EFFORT_KEY, e),
    setMode: (m) => setUiValue(HOME_MODE_KEY, m),
  };
}

export function getHomeChoice(): { model: ModelRef | null; effort: Effort | null; mode: PermissionMode | null; cwd: string | null } {
  return {
    model: getUiValue<ModelRef | null>(HOME_MODEL_KEY, null),
    effort: getUiValue<Effort | null>(HOME_EFFORT_KEY, null),
    mode: getUiValue<PermissionMode | null>(HOME_MODE_KEY, null),
    cwd: getUiValue<string | null>(HOME_CWD_KEY, null),
  };
}
