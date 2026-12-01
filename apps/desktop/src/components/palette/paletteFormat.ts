/** Small formatting helpers for palette rows. */
import { formatCost, formatRelativeTime, splitModelRef } from '@/lib/format';
import type { Session } from '@/lib/protocol/types';

export { baseName } from '@/lib/format';

/** "GLM-5.3 · $0.62 · 3d" for idle sessions without a line 2. */
export function formatModelAgo(s: Pick<Session, 'model' | 'usage' | 'updated_at'>, now: number = Date.now()): string {
  return [splitModelRef(s.model).model, formatCost(s.usage.cost_usd), formatRelativeTime(s.updated_at, now)].join(' · ');
}
