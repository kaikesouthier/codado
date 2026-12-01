import { PanelLeft, Plus, Search, Settings } from 'lucide-react';
import { useEffect, useMemo, type KeyboardEvent } from 'react';
import { setAppSettings, useSessionList } from '@/lib/api';
import { tileIndex } from '@/lib/format';
import { BrandMark, IconButton, StatusGlyph, cx } from '../common';
import { newSessionInCurrentProject } from '../app/GlobalShortcuts';
import { useBreakpoint } from '../app/layout';
import { useSidebarSort } from './listOrder';
import { openPalette, openSession, openSettings, setSidebarOrder, SIDEBAR_OVERLAY_KEY } from '../app/route';
import { setUiValue } from '@/lib/uiState';
import { PeekCard } from './SessionPeek';

/**
 * 56 px rail (< 1100 or collapsed, DESIGN.md §6.4): mark · New session · Search · per project a
 * project tile (first letter, "SSH" corner tag) followed by its session tiles with the status
 * glyph at 115 %; the open session gets a raised tile, accent inset border and a 3 px accent bar.
 * Every tile has an aria-label and a hover peek. Footer: expand sidebar, Settings.
 */
export function Rail() {
  const [sort] = useSidebarSort();
  const groups = useSessionList({ groupBy: 'project', sort });
  const bp = useBreakpoint();
  const order = useMemo(() => groups.flatMap((g) => g.rows.map((r) => r.session.id)), [groups]);
  useEffect(() => setSidebarOrder(order), [order]);
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const tiles = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[data-tile]'));
    const cur = tiles.findIndex((t) => t === document.activeElement);
    e.preventDefault();
    tiles[Math.max(0, Math.min(tiles.length - 1, cur + (e.key === 'ArrowDown' ? 1 : -1)))]?.focus();
  };
  return (
    <aside aria-label="Sessions" data-focus-zone="sidebar" className="flex w-(--rail-w) min-h-0 flex-col items-center gap-1 border-r border-border-subtle bg-app pb-2">
      <div className="drag-region grid h-(--header-h) w-full shrink-0 place-items-center">
        <BrandMark size={24} />
      </div>
      <IconButton label="New session" shortcut="Ctrl N" tooltipSide="right" onClick={() => newSessionInCurrentProject()}>
        <Plus size={16} strokeWidth={1.75} />
      </IconButton>
      <IconButton label="Search" shortcut="Ctrl K" tooltipSide="right" onClick={() => openPalette('all')}>
        <Search size={16} strokeWidth={1.75} />
      </IconButton>
      <div aria-hidden className="my-1 h-px w-6 shrink-0 bg-border-subtle" />
      <nav aria-label="Session list" onKeyDown={onKeyDown} className="flex min-h-0 w-full flex-1 flex-col items-center gap-1 overflow-x-hidden overflow-y-auto py-1 ui-noscrollbar">
        {groups.map((g) => (
          <div key={g.key} role="group" aria-label={g.label} className="flex flex-col items-center gap-1">
            <span aria-hidden className="relative mt-2 grid h-5 w-7 place-items-center">
              <span className="grid h-4.5 w-5.5 place-items-center rounded-xs text-[10.5px] leading-none font-bold text-on-accent" style={{ background: `var(--tile-${tileIndex(g.cwd ?? g.key)})` }}>
                {g.label[0]?.toUpperCase()}
              </span>
              {g.sshHost ? (
                <span className="absolute -right-px -bottom-0.75 h-2.75 rounded-[3px] border border-border bg-app px-0.5 text-[7.5px] leading-2.25 font-bold tracking-[.02em] text-fg-2">SSH</span>
              ) : null}
            </span>
            {g.rows.map((r) => (
              <PeekCard key={r.session.id} row={r}>
                <a
                  href={`#session/${r.session.id}`}
                  data-tile
                  aria-label={`${r.session.title || 'Untitled'}${r.glyph !== 'idle' ? `, ${r.glyph.replace('_', ' ')}` : ''}`}
                  aria-current={r.open ? 'page' : undefined}
                  onClick={(e) => {
                    e.preventDefault();
                    openSession(r.session.id, { split: e.ctrlKey || e.metaKey });
                  }}
                  className={cx(
                    'relative grid h-8 w-9 shrink-0 place-items-center rounded-md transition-colors duration-(--dur-fast) focus-visible:-outline-offset-2',
                    r.open ? 'bg-raised shadow-[var(--shadow-1),inset_0_0_0_1.5px_var(--accent-border)]' : 'hover:bg-hover',
                  )}
                >
                  {r.open ? <span aria-hidden className="absolute top-2 bottom-2 -left-2.5 w-0.75 rounded-r-[3px] bg-accent-text" /> : null}
                  <StatusGlyph kind={r.glyph} showIdle className="scale-115" />
                </a>
              </PeekCard>
            ))}
          </div>
        ))}
      </nav>
      <div className="grid shrink-0 gap-1">
        {/* Below 1100 px the sidebar cannot dock: it opens as an overlay sheet over the rail. */}
        <IconButton
          label="Expand sidebar"
          shortcut="Ctrl B"
          tooltipSide="right"
          onClick={() => (bp === 'narrow' ? setUiValue(SIDEBAR_OVERLAY_KEY, true) : void setAppSettings({ sidebarCollapsed: false }))}
        >
          <PanelLeft size={16} strokeWidth={1.75} />
        </IconButton>
        <IconButton label="Settings" shortcut="Ctrl ," tooltipSide="right" onClick={() => openSettings()}>
          <Settings size={16} strokeWidth={1.75} />
        </IconButton>
      </div>
    </aside>
  );
}
