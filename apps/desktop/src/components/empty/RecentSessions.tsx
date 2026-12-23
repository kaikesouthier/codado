import { ChevronRight } from 'lucide-react';
import { useModels, useNow, type SessionRowModel } from '@/lib/api';
import { baseName, formatRelativeTime, modelLabel } from '@/lib/format';
import { StatusGlyph } from '../common';
import { openPalette, openSession } from '../app/route';

/** Recent in <project> (DESIGN.md §6.20): glyph · title · model · age. */
export function RecentSessions({ rows, cwd }: { rows: readonly SessionRowModel[]; cwd: string | null }) {
  const models = useModels();
  const now = useNow(60_000);
  if (!rows.length) return null;
  return (
    <div className="mt-7">
      <div className="flex items-center justify-between px-2 pb-2 text-xs text-fg-3">
        <b className="font-semibold text-fg-2">Recent in {cwd ? baseName(cwd) : 'your projects'}</b>
        <button type="button" onClick={() => openPalette('sessions')} className="inline-flex h-6 items-center gap-1 rounded-sm px-1.5 hover:bg-hover hover:text-fg-2">
          All sessions <ChevronRight size={12} strokeWidth={2} aria-hidden />
        </button>
      </div>
      {rows.map((r) => {
        const s = r.session;
        return (
          <a
            key={s.id}
            href={`#${s.id}`}
            onClick={(e) => {
              e.preventDefault();
              openSession(s.id);
            }}
            className="tnum grid h-9.5 grid-cols-[16px_minmax(0,1fr)_minmax(0,180px)_64px] items-center gap-3 rounded-md px-2 text-xs text-fg-3 no-underline transition-colors duration-(--dur-fast) hover:bg-hover"
          >
            <StatusGlyph kind={r.glyph} showIdle />
            <span className="truncate text-sm text-fg">{s.title || 'Untitled session'}</span>
            <span className="truncate">{modelLabel(models, s.model)}</span>
            <span className="text-right">{formatRelativeTime(s.updated_at, now)}</span>
          </a>
        );
      })}
    </div>
  );
}
