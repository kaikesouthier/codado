import { ImageIcon, KeyRound, RefreshCw, Search, TriangleAlert } from 'lucide-react';
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react';
import { isAgentSession } from '@/lib/agents';
import { refreshModels, updateConfig, useAttachmentDrafts, useConfig, useFeature, useModels, useModelsLoaded, useNow, useProviders, useSession, useSessions } from '@/lib/api';
import { findModel, modelRefOf, providerTile, splitModelRef } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef } from '@/lib/protocol/types';
import { Button, IconButton, Kbd, Modal, Segmented, Spinner } from '../common';
import { focusedSessionId, getActivePane, openSettings, useModelPicker, type ModelPickerState } from '../app/route';
import { pushToast } from '../app/toastStore';
import { nextEffort } from '../composer/EffortSegment';
import { effortFor, useComposerTarget } from '../composer/target';
import { AgentModelsFooter } from './AgentModelsFooter';
import { MAX_AGENT_MODELS, sameList, setDefaultAgentModels, useAgentModels } from './agentModels';
import { ContextSizeNote } from './ContextSizeNote';
import { coldCacheCost, matchesFilter, needsKey, pickerProviders, providerCollapsed, providerHealth, providerHost, recentModels, searchModels, type ModelFilter } from './catalog';
import { ModelFilters } from './ModelFilters';
import { ModelPickerFooter } from './ModelPickerFooter';
import { ModelRow, PICKER_COLS } from './ModelRow';
import { usePinnedModels, togglePin } from './pins';
import { ProviderRail } from './ProviderRail';
import { MINE, RESULTS } from './views';

/** Model picker host: mounts the dialog only while open, so every open starts fresh. */
export function ModelPicker() {
  const [state, setState] = useModelPicker();
  if (!state.open) return null;
  return <PickerDialog state={state} onClose={() => setState({ open: false })} />;
}

const MIN_W = 720;

/**
 * Position: beside the composer, in its column (or under the header). Every style is a complete object:
 * a `fixed` element with both `top` and `bottom` is stretched between them, and a leftover
 * translate would shift it off the column, so each branch replaces the style rather than merging.
 * Measured again on resize, and until the composer is in the DOM (the picker can open before it).
 */
function usePickerPosition(from: 'composer' | 'header', zone: string): CSSProperties {
  const [style, setStyle] = useState<CSSProperties>(() => place(from, zone));
  useLayoutEffect(() => {
    const measure = () =>
      setStyle((prev) => {
        const next = place(from, zone);
        return sameStyle(prev, next) ? prev : next;
      });
    measure();
    window.addEventListener('resize', measure);
    // The composer may mount after the dialog (a new session, a pane switch): keep trying until it
    // is there, and follow it while it is laid out.
    let tries = 0;
    let raf = 0;
    const settle = () => {
      measure();
      if (++tries < 90 && !document.querySelector(`[data-focus-zone="${zone}"]`)) raf = requestAnimationFrame(settle);
    };
    raf = requestAnimationFrame(settle);
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null;
    ro?.observe(document.body);
    return () => {
      window.removeEventListener('resize', measure);
      cancelAnimationFrame(raf);
      ro?.disconnect();
    };
  }, [from, zone]);
  return style;
}

function sameStyle(a: CSSProperties, b: CSSProperties): boolean {
  const ak = Object.keys(a) as Array<keyof CSSProperties>;
  const bk = Object.keys(b) as Array<keyof CSSProperties>;
  return ak.length === bk.length && ak.every((k) => a[k] === b[k]);
}

/** Less room than this beside the composer does not hold a usable list. */
const MIN_USABLE = 340;
/** One height for every view, so the dialog does not jump while the user moves between providers. */
const MAX_H = 580;

/** Below this height the list needs the footer's row of key hints more than the reader does. */
const ROOMY = 460;

/**
 * Beside the composer, never over it: a session's opens upward from the dock, a new chat's opens
 * below the message box, and each takes the other side when its own is too small. Only a window
 * with no room on either side puts it under the header, over the page.
 */
function place(from: 'composer' | 'header', zone: string): CSSProperties {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const comp = document.querySelector<HTMLElement>(`[data-focus-zone="${zone}"]`);
  const header = document.querySelector<HTMLElement>('header.ui-header');
  const hb = header?.getBoundingClientRect().bottom ?? 56;
  const top = Math.max(8, hb + 8);
  // Never taller than what is left of the window (at 200% interface size it is a small one; a
  // height floor would push the footer off screen).
  const size = (room: number) => ({ height: Math.min(MAX_H, Math.max(0, room)), maxHeight: Math.max(0, room) });
  const under = size(vh - top - 16);
  const r = comp?.getBoundingClientRect();
  // No composer, or one that is not laid out (a hidden pane): centred under the header.
  if (!r || r.width < 1 || r.height < 1) {
    const width = Math.min(800, Math.max(160, vw - 48));
    return { left: Math.max(8, (vw - width) / 2), width, top, ...under };
  }
  const width = Math.min(Math.max(r.width, MIN_W), Math.max(160, vw - 16));
  const left = Math.max(8, Math.min(r.left - (width - r.width) / 2, Math.max(8, vw - width - 8)));
  if (from === 'composer') {
    const above = r.top - 8 - top;
    const below = vh - (r.bottom + 8) - 16;
    const up = { left, width, bottom: Math.max(8, vh - r.top + 8), ...size(above) };
    const down = { left, width, top: r.bottom + 8, ...size(below) };
    const [first, firstRoom, second, secondRoom] = zone === 'home-composer' ? ([down, below, up, above] as const) : ([up, above, down, below] as const);
    if (firstRoom >= MIN_USABLE) return first;
    if (secondRoom >= MIN_USABLE) return second;
  }
  return { left, width, top, ...under };
}

/** Most search results drawn at once: past this, typing more is quicker than scrolling. */
const MAX_RESULTS = 80;

interface Row {
  model: ModelInfo;
  ref: ModelRef;
  /** Its provider cannot run it (key rejected or missing). */
  unusable: boolean;
}

interface Section {
  /** Heading inside the list ("Favourites", "Recent"); null when the pane's title says it all. */
  title: string | null;
  rows: Row[];
}

/** Elements whose own Enter / Space must win over "use the highlighted model". */
const CONTROL = 'button, a[href], [role="button"], [role="radio"], [role="tab"], [role="checkbox"], [role="switch"]';

/**
 * Model picker (DESIGN.md §6.15): search across every provider on top; on the left "Your models"
 * (favourites and recent) and one entry per provider, split into Ready and Needs attention; on the
 * right the models of that entry; the chosen model and its effort at the bottom.
 */
function PickerDialog({ state, onClose }: { state: Extract<ModelPickerState, { open: true }>; onClose(): void }) {
  const [initial] = useState(() => {
    const sid = focusedSessionId();
    const kind = state.target ?? (sid ? 'session' : 'home');
    return { kind, sid: kind === 'session' ? sid : null, zone: kind === 'home' ? 'home-composer' : kind === 'session' ? `${getActivePane()}-composer` : 'none' };
  });
  const target = useComposerTarget(initial.sid);
  const session = useSession(initial.sid);
  const sessions = useSessions();
  const config = useConfig();
  const models = useModels();
  const modelsLoaded = useModelsLoaded();
  const providers = useProviders();
  const pinned = usePinnedModels();
  const drafts = useAttachmentDrafts(target.key);
  const canSetDefault = useFeature('update_config') !== false;
  const now = useNow(30_000);
  const listId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const isDefault = initial.kind === 'default';
  const currentRef: ModelRef | null = isDefault ? (config?.default_model ?? null) : target.model;
  const currentEffort: Effort = isDefault ? (config?.default_effort ?? 'high') : target.effort;
  // The other side of the picker: the models this chat's agents may use. An agent keeps to the
  // list of the chat it belongs to, so it has none of its own.
  const forAgents = useAgentModels(initial.kind, initial.sid);
  const hasAgents = forAgents.supported && !(session && isAgentSession(session));
  const [side, setSide] = useState<'chat' | 'agents'>(state.agents ? 'agents' : 'chat');
  const agents = hasAgents && side === 'agents';
  /** The model whose context size is being corrected. */
  const [sizing, setSizing] = useState<ModelRef | null>(null);
  const imageCount = isDefault || agents ? 0 : drafts.filter((d) => d.kind === 'image' && d.status !== 'error').length;

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<ModelFilter>('all');
  /** The entry the user opened; null = not chosen yet (see `opening`). */
  const [chosen, setChosen] = useState<string | null>(null);
  /** While searching: the provider the results are narrowed to, else every provider. */
  const [scope, setScope] = useState<string>(RESULTS);
  const [refreshing, setRefreshing] = useState(false);
  const [highlight, setHighlight] = useState<ModelRef | null>(currentRef);
  const [effort, setEffort] = useState<Effort>(currentEffort);
  /** The pointer moved the highlight: the row is under it already, so the list must not scroll. */
  const byPointer = useRef(false);

  const style = usePickerPosition(state.from, initial.zone);
  const searching = query.trim() !== '';

  const { ready, attention } = useMemo(() => pickerProviders(models, providers, now), [models, providers, now]);
  const entries = useMemo(() => new Map([...ready, ...attention].map((g) => [g.provider, g])), [ready, attention]);
  const toRow = useCallback((m: ModelInfo): Row => ({ model: m, ref: modelRefOf(m), unusable: providerCollapsed(entries.get(m.provider)?.status) }), [entries]);

  // "Your models": favourites, then what the latest sessions ran on (this one's first). One whose
  // provider lost its key shows only if it is the current model or a favourite, dimmed.
  const mine = useMemo<Section[]>(() => {
    const pick = (refs: Iterable<ModelRef>) => [...refs].flatMap((ref) => findModel(models, ref) ?? []).map(toRow);
    const recent = recentModels([...(currentRef ? [{ model: currentRef }] : []), ...sessions.filter((s) => !isAgentSession(s))]);
    return [
      { title: 'Favourites', rows: pick(pinned) },
      { title: 'Recent', rows: pick(recent.filter((ref) => !pinned.has(ref))).filter((r) => !r.unusable || r.ref === currentRef) },
    ].filter((s) => s.rows.length);
  }, [models, sessions, pinned, currentRef, toRow]);
  const mineCount = mine.reduce((n, s) => n + s.rows.length, 0);

  // Opens on "Your models" once there is something to choose between, else on the current provider.
  const currentProvider = currentRef ? splitModelRef(currentRef).provider : '';
  const opening = mineCount > 1 ? MINE : entries.has(currentProvider) ? currentProvider : (ready[0]?.provider ?? MINE);
  const browsed = chosen && (chosen === MINE || entries.has(chosen)) ? chosen : opening;
  const view = searching ? (entries.has(scope) ? scope : RESULTS) : browsed;
  const provider = entries.get(view) ?? null;
  const blocked = !!provider && providerCollapsed(provider.status);

  const preferred = useMemo(() => new Set(mine.flatMap((s) => s.rows.map((r) => r.ref))), [mine]);
  const found = useMemo(() => (searching ? searchModels(models, query, preferred).filter((m) => matchesFilter(m, filter)) : []), [searching, models, query, preferred, filter]);
  const matches = useMemo(() => {
    if (!searching) return null;
    const n = new Map<string, number>();
    for (const m of found) n.set(m.provider, (n.get(m.provider) ?? 0) + 1);
    return n;
  }, [searching, found]);

  const { sections, more, hidden } = useMemo(() => {
    let list: Section[];
    if (view === MINE) list = mine.map((s) => ({ ...s, rows: s.rows.filter((r) => matchesFilter(r.model, filter)) })).filter((s) => s.rows.length);
    else {
      const from = searching ? (provider ? found.filter((m) => m.provider === provider.provider) : found) : (provider?.models ?? []).filter((m) => matchesFilter(m, filter));
      list = [{ title: null, rows: from.map(toRow) }];
    }
    let hiddenRows = 0;
    if (view !== MINE) {
      const usable = list[0]!.rows.filter((r) => !r.unusable || r.ref === currentRef);
      hiddenRows = list[0]!.rows.length - usable.length;
      list = usable.length ? [{ title: null, rows: usable }] : [];
    }
    const cut = searching && list[0] ? Math.max(0, list[0].rows.length - MAX_RESULTS) : 0;
    if (cut) list = [{ title: null, rows: list[0]!.rows.slice(0, MAX_RESULTS) }];
    return { sections: list, more: cut, hidden: hiddenRows };
  }, [view, mine, filter, searching, provider, found, toRow, currentRef]);
  const rows = useMemo(() => sections.flatMap((s) => s.rows), [sections]);

  const hl = rows.find((r) => r.ref === highlight) ?? rows[0];
  const hlModel = hl?.model;

  // Keep the footer effort valid for the highlighted model.
  useEffect(() => {
    if (hlModel) setEffort((e) => effortFor(hlModel, modelRefOf(hlModel) === currentRef ? currentEffort : e));
  }, [hlModel, currentRef, currentEffort]);
  const hlRef = hl?.ref;
  useEffect(() => {
    if (byPointer.current) {
      byPointer.current = false;
      return;
    }
    if (hlRef) listRef.current?.querySelector(`[data-ref="${CSS.escape(hlRef)}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [hlRef, view]);

  const open = (id: string) => {
    if (searching) setScope(id);
    else setChosen(id);
    setHighlight(searching ? null : currentRef);
    if (listRef.current) listRef.current.scrollTop = 0;
  };
  const search = (text: string) => {
    setQuery(text);
    // A new search looks everywhere and starts on its best match; clearing it returns to the entry
    // that was open.
    if (!text.trim() || !searching) setScope(RESULTS);
    setHighlight(text.trim() ? null : currentRef);
    if (listRef.current) listRef.current.scrollTop = 0;
  };

  const setAsDefault = async (m: ModelInfo, eff: Effort) => {
    try {
      await updateConfig({ default_model: modelRefOf(m), default_effort: effortFor(m, eff) });
      pushToast({ kind: 'info', title: `${m.display_name} is the default for new sessions`, ttl: 3000 });
    } catch (e) {
      pushToast({ kind: 'error', title: "Couldn't change the default model", body: e instanceof Error ? e.message : String(e), ttl: 6000 });
    }
  };
  const use = (r: Row, asDefault = false) => {
    if (agents) {
      const chosenOnes = forAgents.list;
      if (chosenOnes.includes(r.ref)) return forAgents.set(chosenOnes.filter((x) => x !== r.ref));
      if (r.unusable) return open(r.model.provider);
      if (chosenOnes.length >= MAX_AGENT_MODELS) return pushToast({ kind: 'info', title: `A list holds up to ${MAX_AGENT_MODELS} models`, ttl: 4000 });
      return forAgents.set([...chosenOnes, r.ref]);
    }
    // A favourite whose provider lost its key: show what is wrong instead of picking it.
    if (r.unusable && r.ref !== currentRef) return open(r.model.provider);
    const eff = r.ref === hl?.ref ? effort : effortFor(r.model, currentEffort);
    onClose();
    if (isDefault || asDefault) void setAsDefault(r.model, eff);
    else target.setModel(r.ref, effortFor(r.model, eff));
  };
  const refresh = async () => {
    setRefreshing(true);
    try {
      await refreshModels();
    } catch (e) {
      pushToast({ kind: 'error', title: "Couldn't refresh the model list", body: e instanceof Error ? e.message : String(e), ttl: 6000 });
    } finally {
      setRefreshing(false);
    }
  };
  const toSettings = () => {
    onClose();
    openSettings('providers');
  };

  // Stable handlers, so moving the highlight redraws two rows and not a catalog of hundreds.
  const latest = useRef({ use, view });
  latest.current = { use, view };
  const onHover = useCallback((ref: ModelRef) => {
    byPointer.current = true;
    setHighlight(ref);
  }, []);
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  const onPick = useCallback((ref: ModelRef) => {
    const r = rowsRef.current.find((x) => x.ref === ref);
    if (r) latest.current.use(r);
  }, []);
  const onSize = useCallback((ref: ModelRef) => {
    setHighlight(ref);
    setSizing(ref);
  }, []);
  const onTogglePin = useCallback((ref: ModelRef) => {
    // Stay on this entry: the first favourites must not move the user to "Your models".
    setChosen((c) => c ?? (latest.current.view === RESULTS ? c : latest.current.view));
    togglePin(ref);
  }, []);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing) return;
    // Focused buttons (a provider, a filter, a star, the effort segment, Refresh) keep their own
    // Enter; Tab / Shift+Tab move focus normally inside the dialog's focus trap.
    const t = e.target as HTMLElement;
    const inSearch = t === inputRef.current;
    const onControl = !inSearch && !!t.closest?.(CONTROL);
    const i = hl ? rows.indexOf(hl) : -1;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!rows.length) return;
      const n = (i + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length;
      setHighlight(rows[n]!.ref);
    } else if ((e.key === 'ArrowLeft' || e.key === 'ArrowRight') && inSearch && !query && !e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
      // With text in the box the arrows move its caret.
      e.preventDefault();
      const ids = [...(mineCount ? [MINE] : []), ...entries.keys()];
      if (!ids.length) return;
      open(ids[(ids.indexOf(view) + (e.key === 'ArrowRight' ? 1 : -1) + ids.length) % ids.length]!);
    } else if (e.key === 'Home' && e.ctrlKey) {
      e.preventDefault();
      if (rows[0]) setHighlight(rows[0].ref);
    } else if (e.key === 'End' && e.ctrlKey) {
      e.preventDefault();
      if (rows.length) setHighlight(rows[rows.length - 1]!.ref);
    } else if (e.key === 'Enter' && hl && !onControl) {
      e.preventDefault();
      use(hl, e.shiftKey && canSetDefault);
    } else if (e.key.toLowerCase() === 'e' && (e.ctrlKey || e.metaKey) && !e.altKey && !agents && hlModel?.effort_levels.length) {
      // Ctrl E cycles the footer effort (Shift reverses). preventDefault keeps the global Ctrl E
      // (the session's effort) from firing too.
      e.preventDefault();
      const levels = hlModel.effort_levels;
      if (e.shiftKey) {
        const idx = levels.indexOf(effort);
        setEffort(levels[(idx - 1 + levels.length) % levels.length]!);
      } else setEffort(nextEffort(hlModel, effort) ?? effort);
    }
  };

  const sizeModel = (sizing && findModel(models, sizing)) || hlModel;
  const showKeys = typeof style.height !== 'number' || style.height >= ROOMY;
  const enterLabel = isDefault ? 'set as default' : initial.kind === 'home' ? 'use for the new session' : 'use in this session';
  const hasDeepSeek = rows.some((r) => r.model.provider === 'deepseek');
  const title = provider ? provider.label : view === MINE ? 'Your models' : 'All providers';
  const host = provider ? providerHost(config?.providers[provider.provider]?.base_url) : null;
  const health = provider ? providerHealth(provider.status, now) : null;
  const troubled = !!provider && attention.includes(provider);

  return (
    <Modal
      open
      onOpenChange={(o) => !o && onClose()}
      title="Choose a model"
      hideTitle
      style={style}
      className="ui-card flex flex-col overflow-hidden"
      onKeyDown={onKeyDown}
      onOpenAutoFocus={(e) => {
        e.preventDefault();
        inputRef.current?.focus();
      }}
    >
      <div className="flex h-14 shrink-0 items-center gap-3 border-b border-border-subtle pr-3 pl-5 text-fg-3">
        <Search size={18} strokeWidth={1.75} aria-hidden />
        <input
          ref={inputRef}
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={hl ? `${listId}-${hl.ref}` : undefined}
          aria-label="Search models"
          value={query}
          onChange={(e) => search(e.target.value)}
          placeholder="Search every provider"
          className="min-w-0 flex-1 bg-transparent text-md text-fg outline-none placeholder:text-fg-3"
        />
        {hasAgents ? (
          <Segmented
            label="Choose models for"
            value={side}
            onChange={(v) => setSide(v as 'chat' | 'agents')}
            items={[
              { value: 'chat', label: isDefault ? 'New chats' : 'This chat' },
              { value: 'agents', label: isDefault ? 'Their agents' : 'Its agents', count: forAgents.list.length || undefined },
            ]}
          />
        ) : null}
        <IconButton label="Refresh model list" size={28} onClick={() => void refresh()} disabled={refreshing}>
          {refreshing ? <Spinner size={14} decorative /> : <RefreshCw size={15} strokeWidth={1.75} />}
        </IconButton>
        <Kbd keys="Esc" />
      </div>
      <div className="flex min-h-0 flex-1">
        <ProviderRail view={view} mineCount={mineCount} results={searching ? found.length : null} matches={matches} ready={ready} attention={attention} now={now} onOpen={open} />
        <div className="flex min-w-0 flex-1 flex-col">
          <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 px-5 pt-4 pb-3">
            <h3 className="m-0 min-w-0 truncate text-md font-semibold text-fg">{title}</h3>
            {host ? <span className="min-w-0 truncate text-xs text-fg-3">{host}</span> : null}
            <ModelFilters value={filter} onChange={setFilter} />
          </div>
          {provider && health && troubled ? (
            <div role="note" className="mx-5 mb-3 flex shrink-0 items-center gap-3 rounded-lg border border-border-subtle bg-sunken px-4 py-3 text-sm text-fg-2">
              {blocked ? <KeyRound size={16} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden /> : <TriangleAlert size={16} strokeWidth={1.75} className="shrink-0 text-warn" aria-hidden />}
              <span className="min-w-0 flex-1">
                <b className="font-semibold text-fg">{health.text}.</b>{' '}
                {blocked ? (hidden ? `${hidden} ${hidden === 1 ? 'model is' : 'models are'} hidden until it has a working key.` : 'It needs a working key.') : health.tone === 'warn' ? 'You can still pick a model.' : 'Its models may not answer.'}
              </span>
              {health.tone === 'warn' ? null : (
                <Button size="sm" onClick={toSettings}>
                  {needsKey(provider.status) ? 'Add key' : blocked ? 'Fix key' : 'Open settings'}
                </Button>
              )}
            </div>
          ) : null}
          {imageCount ? (
            <div className="mx-5 mb-3 flex shrink-0 items-center gap-2.5 rounded-lg border border-border-subtle bg-sunken px-4 py-2.5 text-xs text-fg-2">
              <ImageIcon size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
              <span>
                <b className="font-semibold text-fg">
                  {imageCount} {imageCount === 1 ? 'image' : 'images'} attached.
                </b>{' '}
                Text-only models can't see {imageCount === 1 ? 'it' : 'them'}, so they are dimmed. You can still pick one; the image is sent as a placeholder.
              </span>
            </div>
          ) : null}
          {rows.length ? (
            <div aria-hidden className={`grid shrink-0 items-center gap-x-3 px-6 pb-1.5 text-2xs font-medium text-fg-3 ${PICKER_COLS}`}>
              <span className="col-start-2">Model</span>
              <span className="text-right">Context</span>
              <span className="text-right" title={`US dollars per 1M tokens${hasDeepSeek ? '. DeepSeek: off-peak price, double at peak' : ''}`}>
                In / out per 1M
              </span>
            </div>
          ) : null}
          <div ref={listRef} id={listId} role="listbox" aria-label={agents ? 'Models for agents' : 'Models'} aria-multiselectable={agents || undefined} className="min-h-0 flex-1 overflow-y-auto px-3 pb-3">
            {sections.map((s) => (
              <div key={s.title ?? ''} role="group" aria-label={s.title ?? title}>
                {s.title && sections.length > 1 ? <div className="px-3 pt-3 pb-1.5 text-xs font-medium text-fg-3 first:pt-1">{s.title}</div> : null}
                {s.rows.map((r) => (
                  <ModelRow
                    key={r.ref}
                    id={`${listId}-${r.ref}`}
                    model={r.model}
                    providerLabel={provider ? null : providerTile(r.model.provider).label}
                    current={r.ref === currentRef}
                    selected={hl?.ref === r.ref}
                    note={r.unusable ? 'Its provider needs a working key' : imageCount > 0 && !r.model.supports_images ? "Can't see the attached image" : null}
                    pinned={pinned.has(r.ref)}
                    checked={agents ? forAgents.list.includes(r.ref) : null}
                    onSize={onSize}
                    onHover={onHover}
                    onPick={onPick}
                    onTogglePin={onTogglePin}
                  />
                ))}
              </div>
            ))}
            {more ? <p className="m-0 px-3 py-3 text-xs text-fg-3">{more} more. Type a little more to narrow them down.</p> : null}
            {!rows.length && !blocked ? (
              <p role="status" className="m-0 flex items-center justify-center gap-2 px-3 py-12 text-center text-sm text-fg-3">
                {!modelsLoaded ? (
                  <>
                    <Spinner size={14} decorative /> Loading models…
                  </>
                ) : !models.length ? (
                  'No models yet. Add a provider key in Settings › Providers, then refresh.'
                ) : searching ? (
                  `No models match “${query.trim()}”${provider ? ` at ${provider.label}` : ''}.${hidden ? ` ${hidden} in providers that need a key.` : ''}`
                ) : filter !== 'all' ? (
                  'No models match this filter.'
                ) : (
                  'No models here.'
                )}
              </p>
            ) : null}
          </div>
        </div>
      </div>
      {sizeModel?.context_source ? <ContextSizeNote key={modelRefOf(sizeModel)} model={sizeModel} editing={sizing === modelRefOf(sizeModel)} onEdit={(on) => {
            setSizing(on ? modelRefOf(sizeModel) : null);
            // Its field goes away: the keys work in the list again.
            if (!on) inputRef.current?.focus();
          }}
        /> : null}
      {agents ? (
        <AgentModelsFooter
          list={forAgents.list}
          empty={isDefault ? "None chosen: agents use their chat's model." : "None chosen: agents use this chat's model."}
          onRemove={(ref) => forAgents.set(forAgents.list.filter((x) => x !== ref))}
          onClear={() => forAgents.set([])}
          onDefault={
            isDefault || !canSetDefault || sameList(forAgents.list, forAgents.standard)
              ? null
              : () => void setDefaultAgentModels(forAgents.list)
          }
          onDone={onClose}
          showKeys={showKeys}
        />
      ) : (
      <ModelPickerFooter
        model={hlModel}
        effort={effort}
        onEffort={setEffort}
        coldCost={hlModel && !isDefault ? coldCacheCost(session?.usage.last_context_tokens ?? 0, hlModel) : null}
        isCurrent={!!hl && hl.ref === currentRef}
        enterLabel={enterLabel}
        showDefault={canSetDefault && !isDefault}
        showKeys={showKeys}
      />
      )}
    </Modal>
  );
}
