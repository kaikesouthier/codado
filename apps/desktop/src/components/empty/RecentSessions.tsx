import { ChevronRight } from 'lucide-react';
import { useModels, useNow, type SessionRowModel } from '@/lib/api';
import { baseName, findModel, formatCost, formatRelativeTime, modelLabel } from '@/lib/format';
import { StatusGlyph } from '../common';
import { EFFORT_LABEL } from '../composer/EffortSegment';
import { openPalette, openSession } from '../app/route';

/** Recent in <project> (DESIGN.md §6.20): glyph · title · model · effort · context % · cost · age. */
export function RecentSessions({ rows, cwd }: { rows: readonly SessionRowModel[]; cwd: string | null }) {
  const models = useModels();
  const now = useNow(60_000);
  if (!rows.length) return null;
  return (
    <div className="mt-8">
      <div className="flex items-center justify-between px-2 pb-2 text-xs text-fg-3">
        <b className="font-semibold text-fg-2">Recent in {cwd ? baseName(cwd) : 'your projects'}</b>
        <button type="button" onClick={() => openPalette('sessions')} className="inline-flex h-6 items-center gap-1 rounded-sm px-1.5 hover:bg-hover hover:text-fg-2">
          All sessions <ChevronRight size={12} strokeWidth={2} aria-hidden />
        </button>
      </div>
      {rows.map((r) => {
        const s = r.session;
        const m = findModel(models, s.model);
        const ctx = m?.context_window ? `${Math.round((s.usage.last_context_tokens / m.context_window) * 100)}%` : '—';
        return (
          <a
            key={s.id}
            href={`#${s.id}`}
            onClick={(e) => {
              e.preventDefault();
              openSession(s.id);
            }}
            className="tnum grid h-9.5 grid-cols-[16px_minmax(0,1fr)_150px_44px_48px_56px_64px] items-center gap-3 rounded-md border-t border-border-subtle px-2 text-xs text-fg-3 no-underline transition-colors duration-(--dur-fast) hover:bg-hover"
          >
            <StatusGlyph kind={r.glyph} showIdle />
            <span className="truncate text-sm text-fg">{s.title || 'Untitled session'}</span>
            <span className="truncate">{modelLabel(models, s.model)}</span>
            <span>{m?.effort_levels.length ? EFFORT_LABEL[s.effort] : ''}</span>
            <span className="text-right">{ctx}</span>
            <span className="text-right">{formatCost(s.usage.cost_usd)}</span>
            <span className="text-right">{formatRelativeTime(s.updated_at, now)}</span>
          </a>
        );
      })}
    </div>
  );
}
