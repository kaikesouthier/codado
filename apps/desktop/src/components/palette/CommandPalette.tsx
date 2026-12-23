import { FileText, Folder, Search } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import {
  requestReveal,
  useActiveSessionId,
  useAppSettings,
  useCompacting,
  useFeature,
  useFileSearch,
  useSession,
  useSessionCounts,
  useSessionList,
  useSessionSearch,
  type SessionRowModel,
} from '@/lib/api';
import { baseName, formatModelAgo } from './paletteFormat';
import type { SearchHit, SessionId } from '@/lib/protocol/types';
import { getUiValue, setUiValue, useUiValue } from '@/lib/uiState';
import { Kbd, Modal, Segmented, Spinner, StatusGlyph, cx } from '../common';
import { getWindowWidth, SPLIT_MIN_WIDTH } from '../app/layout';
import { focusedSessionId, getActivePane, getMainView, getMru, HOME_CWD_KEY, openSession, PALETTE_SCOPE_KEY, usePaletteOpen, type PaletteScope } from '../app/route';
import { pushToast } from '../app/toastStore';
import { focusComposer } from '../composer/Composer';
import { draftKey } from '../composer/send';
import { HOME_COMPOSER } from '../composer/target';
import { fuzzyScore } from '../composer/triggers';
import { Line2Text } from '../sidebar/SessionPeek';
import { paletteActions, type PaletteAction } from './actions';

const SCOPES: PaletteScope[] = ['all', 'sessions', 'actions', 'files'];

/** `>` = actions, `@` = files (prefix overrides the segment). */
export function parsePaletteQuery(raw: string, scope: PaletteScope): { scope: PaletteScope; q: string } {
  if (raw.startsWith('>')) return { scope: 'actions', q: raw.slice(1).trim() };
  if (raw.startsWith('@')) return { scope: 'files', q: raw.slice(1).trim() };
  return { scope, q: raw.trim() };
}

/** Text with the first case-insensitive match of `q` (or the given ranges) in <mark>. */
export function Highlight({ text, q, ranges }: { text: string; q?: string; ranges?: ReadonlyArray<readonly [number, number]> }) {
  const spans: Array<[number, number]> = [];
  if (ranges?.length) for (const [a, b] of ranges) spans.push([Math.max(0, a), Math.min(text.length, b)]);
  else if (q) {
    const i = text.toLowerCase().indexOf(q.toLowerCase());
    if (i >= 0) spans.push([i, i + q.length]);
  }
  if (!spans.length) return <>{text}</>;
  spans.sort((x, y) => x[0] - y[0]);
  const out: ReactNode[] = [];
  let at = 0;
  spans.forEach(([a, b], k) => {
    if (a < at) return;
    if (a > at) out.push(text.slice(at, a));
    out.push(
      <mark key={k} className="bg-transparent font-semibold text-accent-text">
        {text.slice(a, b)}
      </mark>,
    );
    at = b;
  });
  if (at < text.length) out.push(text.slice(at));
  return <>{out}</>;
}

type Item =
  | { kind: 'session'; id: string; row: SessionRowModel; hit: SearchHit | null }
  | { kind: 'action'; id: string; action: PaletteAction }
  | { kind: 'file'; id: string; path: string; isDir: boolean };

/** Command palette host: mounted only while open (fresh state every time). */
export function CommandPalette() {
  const [open, setOpen] = usePaletteOpen();
  if (!open) return null;
  return <PaletteDialog onClose={() => setOpen(false)} />;
}

/**
 * Command palette (DESIGN.md §6.18): modal at 12 vh, 640 px, scrim. Search + scope segment (All /
 * Sessions / Actions / Files; Tab cycles; `>` actions, `@` files). Sections: Sessions (glyph, title
 * with the match in --accent-text, line 2 or a full-text snippet from `search_sessions`, project on
 * the right), Actions (icon, label, shortcut), Files in <project> (mono paths, mention). Keys: ↑↓,
 * ⏎ open, Ctrl ⏎ open in split, Esc.
 */
function PaletteDialog({ onClose }: { onClose(): void }) {
  const [segScope, setSegScope] = useUiValue<PaletteScope>(PALETTE_SCOPE_KEY, 'all');
  const [raw, setRaw] = useState('');
  const { scope, q } = parsePaletteQuery(raw, segScope);
  const settings = useAppSettings();
  const counts = useSessionCounts();
  const groups = useSessionList({});
  const activeId = useActiveSessionId();
  const [focused] = useState(() => (getMainView() === 'session' ? focusedSessionId() : null));
  const session = useSession(focused);
  const compactSupported = useFeature('compact_session');
  const compacting = useCompacting(focused);
  const homeCwd = getUiValue<string | null>(HOME_CWD_KEY, null);
  const cwd = session?.cwd ?? homeCwd ?? groups.find((g) => g.cwd)?.cwd ?? null;
  const listId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const [active, setActive] = useState(0);

  const wantSessions = scope === 'all' || scope === 'sessions';
  const wantFiles = (scope === 'all' && q.length >= 2) || scope === 'files';
  const search = useSessionSearch(wantSessions && q ? q : null);
  const files = useFileSearch(wantFiles ? q : null, { sessionId: focused ?? undefined, cwd: focused ? undefined : cwd ?? undefined });

  // Agents (nested in the sidebar) are sessions too: they can be found and opened from here.
  const rows = useMemo(() => groups.flatMap((g) => [...g.rows, ...Object.values(g.agents).flat()]), [groups]);
  const byId = useMemo(() => new Map(rows.map((r) => [r.session.id, r])), [rows]);

  const sessionItems = useMemo<Item[]>(() => {
    if (!wantSessions) return [];
    const limit = scope === 'sessions' ? 30 : 5;
    if (!q) {
      const mru = getMru().filter((id) => byId.has(id) && id !== activeId);
      const order = [...mru, ...rows.map((r) => r.session.id).filter((id) => !mru.includes(id) && id !== activeId)];
      return order.slice(0, limit).map((id) => ({ kind: 'session', id: `s:${id}`, row: byId.get(id)!, hit: null }));
    }
    const out: Item[] = [];
    const seen = new Set<SessionId>();
    const titleHits = rows
      .map((r) => ({ r, s: fuzzyScore(r.session.title, q) }))
      .filter((x) => x.s >= 900)
      .sort((a, b) => b.s - a.s);
    for (const { r } of titleHits) {
      seen.add(r.session.id);
      out.push({ kind: 'session', id: `s:${r.session.id}`, row: r, hit: null });
    }
    for (const h of search.hits) {
      const r = byId.get(h.session_id);
      if (!r) continue;
      if (seen.has(h.session_id)) {
        // Prefer the full-text snippet when the title itself is not what matched.
        continue;
      }
      seen.add(h.session_id);
      out.push({ kind: 'session', id: `s:${h.session_id}`, row: r, hit: h });
    }
    return out.slice(0, limit);
  }, [wantSessions, scope, q, rows, byId, search.hits, activeId]);

  const actionItems = useMemo<Item[]>(() => {
    if (scope !== 'all' && scope !== 'actions') return [];
    const all = paletteActions({
      session: session ?? null,
      running: session?.status === 'running' || session?.status === 'awaiting_permission',
      settings,
      counts,
      unreadIds: rows.filter((r) => r.unread).map((r) => r.session.id),
      compactSupported,
      compacting: !!compacting,
    });
    const scored = q ? all.map((a) => ({ a, s: Math.max(fuzzyScore(a.label, q), fuzzyScore(a.keywords ?? '', q) - 50) })).filter((x) => x.s >= 0).sort((x, y) => y.s - x.s) : all.map((a) => ({ a, s: 0 }));
    const limit = scope === 'actions' ? 50 : q ? 5 : 4;
    return scored.slice(0, limit).map(({ a }) => ({ kind: 'action', id: `a:${a.id}`, action: a }));
  }, [scope, q, session, settings, counts, rows, compactSupported, compacting]);

  const fileItems = useMemo<Item[]>(() => {
    if (!wantFiles) return [];
    const limit = scope === 'files' ? 30 : 4;
    return files.files.slice(0, limit).map((f) => ({ kind: 'file', id: `f:${f.path}`, path: f.path, isDir: f.is_dir }));
  }, [wantFiles, scope, files.files]);

  const items = useMemo(() => [...sessionItems, ...actionItems, ...fileItems], [sessionItems, actionItems, fileItems]);
  useEffect(() => setActive(0), [raw, segScope]);
  // Keep the highlight on the same row when async results land before it (they are inserted into
  // session hits), instead of moving it onto whatever now has that index.
  const lastIds = useRef<string[]>([]);
  useEffect(() => {
    const ids = items.map((i) => i.id);
    const prev = lastIds.current;
    lastIds.current = ids;
    if (ids.length === prev.length && ids.every((id, i) => id === prev[i])) return;
    const keep = prev[active];
    const at = keep ? ids.indexOf(keep) : -1;
    const next = at >= 0 ? at : items.length ? Math.min(active, items.length - 1) : 0;
    if (next !== active) setActive(next);
  }, [items, active]);
  const safeActive = items.length ? Math.min(active, items.length - 1) : 0;
  useEffect(() => {
    if (active >= items.length && items.length) setActive(items.length - 1);
  }, [active, items.length]);
  useEffect(() => {
    listRef.current?.querySelector(`[data-index="${safeActive}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [safeActive]);

  const choose = (it: Item, split: boolean) => {
    onClose();
    if (it.kind === 'session') {
      if (split && getWindowWidth() < SPLIT_MIN_WIDTH) {
        pushToast({ kind: 'info', title: 'Split view needs a wider window', body: 'Make the window at least 1240 px wide.', ttl: 3500 });
        openSession(it.row.session.id);
      } else openSession(it.row.session.id, { split });
      // A content hit scrolls the transcript to the matching message.
      if (it.hit?.message_id) requestReveal(it.row.session.id, it.hit.message_id);
    } else if (it.kind === 'action') {
      // Let the dialog close (and return focus) before the action opens its own UI.
      requestAnimationFrame(() => it.action.run());
    } else {
      const key = focused ?? HOME_COMPOSER;
      const cur = getUiValue<string>(draftKey(key), '');
      const token = /\s/.test(it.path) ? `@"${it.path}"` : `@${it.path}`;
      setUiValue(draftKey(key), `${cur}${cur && !/\s$/.test(cur) ? ' ' : ''}${token} `);
      requestAnimationFrame(() => focusComposer(focused ? getActivePane() : 'home'));
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (items.length) setActive((safeActive + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const it = items[safeActive];
      if (it) choose(it, e.ctrlKey || e.metaKey);
    } else if (e.key === 'Tab') {
      e.preventDefault();
      const i = SCOPES.indexOf(segScope);
      setSegScope(SCOPES[(i + (e.shiftKey ? -1 : 1) + SCOPES.length) % SCOPES.length]!);
      if (raw.startsWith('>') || raw.startsWith('@')) setRaw(raw.slice(1));
    } else if (e.key === 'Home' && e.ctrlKey) {
      e.preventDefault();
      setActive(0);
    } else if (e.key === 'End' && e.ctrlKey) {
      e.preventDefault();
      setActive(Math.max(0, items.length - 1));
    }
  };

  let index = 0;
  const section = (title: string, list: Item[], loading?: boolean) =>
    list.length || loading ? (
      <div role="group" aria-label={title}>
        <div className="flex items-center gap-2 px-2 pt-3 pb-1 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">
          {title}
          {loading ? <Spinner size={10} decorative /> : null}
        </div>
        {list.map((it) => {
          const i = index++;
          return <PaletteRow key={it.id} item={it} q={q} index={i} id={`${listId}-${i}`} selected={i === safeActive} onHover={() => setActive(i)} onChoose={(split) => choose(it, split)} />;
        })}
      </div>
    ) : null;

  const project = cwd ? baseName(cwd) : 'this project';
  const searching = wantSessions && !!q && search.status === 'loading';
  const filesLoading = wantFiles && files.status === 'loading' && !files.files.length;

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="Command palette"
      hideTitle
      className="ui-card top-[12vh] left-1/2 flex max-h-[76vh] w-160 max-w-[calc(100vw-32px)] -translate-x-1/2 flex-col overflow-hidden"
      onKeyDown={onKeyDown}
      onOpenAutoFocus={(e) => {
        e.preventDefault();
        inputRef.current?.focus();
      }}
    >
      <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-border-subtle pr-2 pl-4 text-fg-3">
        <Search size={18} strokeWidth={1.75} aria-hidden />
        <input
          ref={inputRef}
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={items.length ? `${listId}-${safeActive}` : undefined}
          aria-label="Search sessions, actions and files"
          value={raw}
          onChange={(e) => setRaw(e.target.value)}
          placeholder={scope === 'actions' ? 'Run an action…' : scope === 'files' ? `Find a file in ${project}…` : scope === 'sessions' ? 'Search every session…' : 'Search sessions, actions or files'}
          className="min-w-0 flex-1 bg-transparent text-md text-fg outline-none placeholder:text-fg-3"
        />
        <Segmented<PaletteScope>
          role="tabs"
          label="Scope"
          value={scope}
          onChange={(s) => {
            setSegScope(s);
            if (raw.startsWith('>') || raw.startsWith('@')) setRaw(raw.slice(1));
            inputRef.current?.focus();
          }}
          items={[
            { value: 'all', label: 'All' },
            { value: 'sessions', label: 'Sessions' },
            { value: 'actions', label: 'Actions' },
            { value: 'files', label: 'Files' },
          ]}
        />
      </div>
      <div ref={listRef} id={listId} role="listbox" aria-label="Results" className="min-h-0 flex-1 overflow-y-auto px-2 pt-1 pb-2">
        {section(q || scope === 'sessions' ? 'Sessions' : 'Recent sessions', sessionItems, searching && !sessionItems.length)}
        {section('Actions', actionItems)}
        {section(`Files in ${project}`, fileItems, filesLoading)}
        {!items.length && !searching && !filesLoading ? (
          <p className="m-0 px-2 py-8 text-center text-sm text-fg-3">
            {scope === 'files' && files.status === 'unsupported' ? "This daemon can't list files yet." : q ? `Nothing matches “${q}”.` : 'Type to search.'}
          </p>
        ) : null}
      </div>
      <div className="flex h-8 shrink-0 items-center gap-4 border-t border-border-subtle px-4 text-2xs whitespace-nowrap text-fg-3">
        <span className="flex items-center gap-1.25">
          <Kbd keys="Up" size="sm" />
          <Kbd keys="Down" size="sm" /> navigate
        </span>
        <span className="flex items-center gap-1.25">
          <Kbd keys="Enter" size="sm" /> open
        </span>
        <span className="flex items-center gap-1.25">
          <Kbd keys="Ctrl+Enter" size="sm" /> open in split
        </span>
        <span className="flex items-center gap-1.25">
          <Kbd keys="Tab" size="sm" /> scope
        </span>
        <span className="flex-1" />
        <span className="flex items-center gap-1.25">
          <Kbd keys=">" size="sm" /> actions · <Kbd keys="@" size="sm" /> files
        </span>
      </div>
    </Modal>
  );
}

function PaletteRow({ item: it, q, index, id, selected, onHover, onChoose }: { item: Item; q: string; index: number; id: string; selected: boolean; onHover(): void; onChoose(split: boolean): void }) {
  const base = 'grid min-h-9 cursor-default grid-cols-[20px_minmax(0,1fr)_auto] items-center gap-2.5 rounded-md px-2 py-1 text-sm text-fg';
  const sel = selected ? 'bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent-border)]' : 'hover:bg-hover';
  const common = {
    id,
    role: 'option' as const,
    'aria-selected': selected,
    'data-index': index,
    onMouseMove: selected ? undefined : onHover,
    onClick: (e: React.MouseEvent) => onChoose(e.ctrlKey || e.metaKey),
  };
  if (it.kind === 'session') {
    const s = it.row.session;
    return (
      <div {...common} className={cx(base, sel)}>
        <span className="flex justify-center">
          <StatusGlyph kind={it.row.glyph} showIdle />
        </span>
        <span className="min-w-0">
          <span className="block truncate">
            <Highlight text={s.title || 'Untitled session'} q={q} />
          </span>
          {it.hit && it.hit.snippet && it.hit.title !== it.hit.snippet ? (
            <span className="block truncate text-xs text-fg-3">
              “<Highlight text={it.hit.snippet} ranges={it.hit.highlights} />”{it.row.line2 ? ' · ' : ''}
              {it.row.line2 ? <Line2Text line={it.row.line2} /> : null}
            </span>
          ) : it.row.line2 ? (
            <span className="tnum block truncate text-xs">
              <Line2Text line={it.row.line2} />
            </span>
          ) : (
            <span className="tnum block truncate text-xs text-fg-3">{formatModelAgo(s)}</span>
          )}
        </span>
        <span className="flex items-center gap-1.5 text-xs whitespace-nowrap text-fg-3">
          {baseName(s.cwd)}
          {selected ? <Kbd keys="Enter" /> : null}
        </span>
      </div>
    );
  }
  if (it.kind === 'action') {
    const Icon = it.action.icon;
    return (
      <div {...common} className={cx(base, sel)}>
        <Icon size={16} strokeWidth={1.75} className="justify-self-center text-fg-3" aria-hidden />
        <span className="truncate">
          <Highlight text={it.action.label} q={q} />
        </span>
        <span className="flex items-center text-xs text-fg-3">{it.action.shortcut ? <Kbd keys={it.action.shortcut} /> : null}</span>
      </div>
    );
  }
  return (
    <div {...common} className={cx(base, sel)}>
      {it.isDir ? <Folder size={16} strokeWidth={1.75} className="justify-self-center text-fg-3" aria-hidden /> : <FileText size={16} strokeWidth={1.75} className="justify-self-center text-fg-3" aria-hidden />}
      <span className="truncate font-mono text-code">
        <Highlight text={it.path} q={q} />
      </span>
      <span className="text-xs text-fg-3">mention</span>
    </div>
  );
}
