/**
 * What the agent type form holds and how it becomes a type (docs/AGENT_TYPES.md). Numbers and the
 * report parts are text while they are typed. Lane "ui".
 */
import { formatContextWindow } from '@/lib/format';
import type { AgentType, AgentTypeView, Effort, ModelRef } from '@/lib/protocol/types';
import { parseContextSize } from '../models/agentModels';

/** Goes up when a type was saved, deleted or decided about (the banner looks again). */
export const AGENT_TYPES_CHANGED_KEY = 'app:agent-types-changed';

export const MAX_DESCRIPTION = 120;
export const MAX_INSTRUCTIONS = 8_000;

export interface AgentTypeForm {
  name: string;
  description: string;
  base: 'general' | 'explore';
  instructions: string;
  /** Comma-separated. */
  result: string;
  models: ModelRef[];
  context: string;
  effort: Effort | 'chat';
  tools: string[];
  worktree: 'chat' | 'yes' | 'no';
  steps: string;
  usd: string;
  minutes: string;
}

export const EMPTY_FORM: AgentTypeForm = { name: '', description: '', base: 'general', instructions: '', result: '', models: [], context: '', effort: 'chat', tools: [], worktree: 'chat', steps: '', usd: '', minutes: '' };

/** The type a chat gets by this name now. */
export function usedInstead(name: string, all: readonly AgentTypeView[]): AgentTypeView | undefined {
  return all.find((t) => t.name === name && t.state === 'active' && !t.overridden);
}

/** Whether a form holds anything that is under "More choices". */
export function hasMore(f: AgentTypeForm): boolean {
  return !!(f.models.length || f.tools.length || f.context || f.steps || f.usd || f.minutes) || f.effort !== 'chat' || f.worktree !== 'chat';
}

const num = (n: number | null | undefined) => (n == null ? '' : String(n));

export function formOf(t: AgentTypeView): AgentTypeForm {
  return {
    name: t.name,
    description: t.description,
    base: t.base === 'explore' ? 'explore' : 'general',
    instructions: t.instructions ?? '',
    result: (t.result ?? []).join(', '),
    models: [...(t.models ?? [])],
    context: t.context ? formatContextWindow(t.context) : '',
    effort: t.effort ?? 'chat',
    tools: [...(t.tools ?? [])],
    worktree: t.worktree == null ? 'chat' : t.worktree ? 'yes' : 'no',
    steps: num(t.limits?.steps),
    usd: num(t.limits?.usd),
    minutes: num(t.limits?.minutes),
  };
}

/** The type the form describes, or what is wrong with it. `was`: the type it started from. */
export function typeOf(f: AgentTypeForm, was?: AgentType): { type: AgentType } | { error: string } {
  const number = (raw: string, whole: boolean): number | null | undefined => {
    const s = raw.trim().replace(',', '.');
    if (!s) return null;
    const n = Number(s);
    return Number.isFinite(n) && n > 0 && (!whole || Number.isInteger(n)) ? n : undefined;
  };
  const [steps, usd, minutes] = [number(f.steps, true), number(f.usd, false), number(f.minutes, true)];
  if (steps === undefined || usd === undefined || minutes === undefined) return { error: 'The limits are numbers above 0.' };
  // Shown rounded: an untouched size stays exactly what it was.
  const same = was?.context && f.context === formatContextWindow(was.context) ? was.context : null;
  const context = same ?? (f.context.trim() ? parseContextSize(f.context) : null);
  if (f.context.trim() && !context) return { error: 'Write the model size like 256k or 1M.' };
  return {
    type: {
      name: f.name.trim(),
      description: f.description.trim(),
      base: f.base,
      instructions: f.instructions.trim(),
      result: f.result.split(',').map((s) => s.trim()).filter(Boolean),
      models: f.models,
      context,
      effort: f.effort === 'chat' ? null : f.effort,
      tools: f.tools,
      worktree: f.worktree === 'chat' ? null : f.worktree === 'yes',
      limits: { steps, usd, minutes },
    },
  };
}

/** What sets a type apart, in a few words: the facts under "How it works". */
export function factsOf(t: AgentType): Array<[string, string]> {
  const out: Array<[string, string]> = [['Tools', t.tools?.length ? t.tools.join(', ') : t.base === 'explore' ? 'Every tool that only reads' : 'Every tool']];
  if (t.models?.length) out.push(['Models', t.models.join(', ')]);
  if (t.context) out.push(['Model size', `${formatContextWindow(t.context)} or more`]);
  if (t.effort) out.push(['Effort', t.effort]);
  if (t.result?.length) out.push(['Report', t.result.join(', ')]);
  const l = [t.limits?.steps ? `${t.limits.steps} steps` : '', t.limits?.usd ? `$${t.limits.usd}` : '', t.limits?.minutes ? `${t.limits.minutes} minutes` : ''].filter(Boolean);
  if (l.length) out.push(['Warns after', l.join(', ')]);
  if (t.worktree != null) out.push(['Own copy of the code', t.worktree ? 'Yes' : 'No']);
  return out;
}
