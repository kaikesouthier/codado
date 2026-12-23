import { ImageIcon, RefreshCw, Search } from 'lucide-react';
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react';
import { refreshModels, updateConfig, useAttachmentDrafts, useConfig, useFeature, useModels, useModelsLoaded, useNow, useProviders, useSession } from '@/lib/api';
import { modelRefOf } from '@/lib/format';
import type { Effort, ModelInfo, ModelRef } from '@/lib/protocol/types';
import { IconButton, Kbd, Modal, Spinner } from '../common';
import { focusedSessionId, getActivePane, openSettings, useModelPicker, type ModelPickerState } from '../app/route';
import { pushToast } from '../app/toastStore';
import { nextEffort } from '../composer/EffortSegment';
import { effortFor, useComposerTarget } from '../composer/target';
import { cheapest, coldCacheCost, groupByProvider, matchesFilter, matchesQuery, needsKey, providerCollapsed, type ModelFilter } from './catalog';
import { ModelFilterChips } from './ModelFilterChips';
import { ModelPickerFooter } from './ModelPickerFooter';
import { ModelRow, PICKER_COLS } from './ModelRow';
import { usePinnedModels, togglePin } from './pins';
import { FoldedRow, ProviderGroup, providerHost } from './ProviderGroup';

/** Model picker host: mounts the dialog only while open, so every open starts fresh. */
export function ModelPicker() {
  const [state, setState] = useModelPicker();
  if (!state.open) return null;
  return <PickerDialog state={state} onClose={() => setState({ open: false })} />;
}

const MIN_W = 640;

/**
 * Position: the column of the composer (or under the header). Every style is a complete object:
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

/** Below this much room above the composer, hugging it would not leave a usable list: the dialog
 * is anchored under the header instead. It never decides the height itself. */
const MIN_USABLE = 420;

function place(from: 'composer' | 'header', zone: string): CSSProperties {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const comp = document.querySelector<HTMLElement>(`[data-focus-zone="${zone}"]`);
  const header = document.querySelector<HTMLElement>('header.ui-header');
  const hb = header?.getBoundingClientRect().bottom ?? 56;
  const top = Math.max(8, hb + 8);
  // Under the header, never taller than what is left below it (a window at 200% interface size is
  // a small viewport; a height floor there would push the footer off screen).
  const below = Math.max(0, vh - top - 16);
  const under = { left: 24, width: Math.min(760, Math.max(160, vw - 48)), top, maxHeight: below };
  if (!comp) return under;
  const r = comp.getBoundingClientRect();
  // A composer that is there but not laid out (a hidden pane) has no box to anchor to.
  if (r.width < 1 || r.height < 1) return under;
  const w = Math.min(Math.max(r.width, MIN_W), Math.max(160, vw - 16));
  const left = Math.max(8, Math.min(r.left - (w - r.width) / 2, Math.max(8, vw - w - 8)));
  // Upward from the composer, anchored by its bottom edge. A short catalog must not leave an empty
  // block between the list and the footer, so there is no floor beyond what the content needs...
  if (from === 'composer') {
    const bottom = Math.max(8, vh - r.top + 8);
    const fits = vh - bottom - hb - 8;
    // ...but where the composer sits low (the home screen) there is no room for a usable list: it
    // opens from under the header instead, over the page (the scrim dims it), still in the column.
    if (fits < MIN_USABLE) return { ...under, left, width: w };
    return { left, width: w, bottom, maxHeight: fits };
  }
  return { left, width: w, top, maxHeight: below };
}

interface Row {
  kind: 'model';
  model: ModelInfo;
  ref: ModelRef;
  /** Its provider cannot run it (key rejected or missing): only the current model shows, dimmed. */
  unusable: boolean;
}

/** Elements whose own Enter / Space must win over "use the highlighted model". */
const CONTROL = 'button, a[href], [role="button"], [role="radio"], [role="tab"], [role="checkbox"], [role="switch"]';

function PickerDialog({ state, onClose }: { state: Extract<ModelPickerState, { open: true }>; onClose(): void }) {
  const [initial] = useState(() => {
    const sid = focusedSessionId();
    const kind = state.target ?? (sid ? 'session' : 'home');
    return { kind, sid: kind === 'session' ? sid : null, zone: kind === 'home' ? 'home-composer' : kind === 'session' ? `${getActivePane()}-composer` : 'none' };
  });
  const target = useComposerTarget(initial.sid);
  const session = useSession(initial.sid);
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
  const imageCount = isDefault ? 0 : drafts.filter((d) => d.kind === 'image' && d.status !== 'error').length;

  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<ModelFilter>('all');
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [refreshing, setRefreshing] = useState(false);
  const [highlight, setHighlight] = useState<ModelRef | null>(currentRef);
  const [effort, setEffort] = useState<Effort>(currentEffort);

  const style = usePickerPosition(state.from, initial.zone);

  const filtered = useMemo(() => models.filter((m) => matchesFilter(m, filter, pinned) && matchesQuery(m, query)), [models, filter, pinned, query]);
  const groups = useMemo(() => groupByProvider(filtered, providers, { current: currentRef, pinned, unfold: !!query || filter !== 'all' }), [filtered, providers, currentRef, pinned, query, filter]);

  // Flat list of selectable rows in display order. A provider whose key is rejected or missing
  // collapses to its header row (DESIGN.md §6.15); only the current model stays (dimmed), so the
  // footer and the "Current" tag never disappear.
  const rows = useMemo(() => {
    const out: Row[] = [];
    for (const g of groups) {
      const unusable = providerCollapsed(g.status);
      const list = unusable ? [...g.models, ...g.folded].filter((m) => modelRefOf(m) === currentRef) : expanded.has(g.provider) ? [...g.models, ...g.folded] : g.models;
      for (const m of list) out.push({ kind: 'model', model: m, ref: modelRefOf(m), unusable });
    }
    return out;
  }, [groups, expanded, currentRef]);
  const best = useMemo(() => cheapest(rows.filter((r) => !r.unusable).map((r) => r.model).filter((m) => !(imageCount > 0 && !m.supports_images))), [rows, imageCount]);

  const hl = rows.find((r) => r.ref === highlight) ?? rows[0];
  const hlModel = hl?.model;

  // Keep the highlight on a visible row and the footer effort valid for it.
  useEffect(() => {
    if (hl && hl.ref !== highlight) setHighlight(hl.ref);
  }, [hl, highlight]);
  useEffect(() => {
    if (hlModel) setEffort((e) => effortFor(hlModel, hlModel && modelRefOf(hlModel) === currentRef ? currentEffort : e));
  }, [hlModel, currentRef, currentEffort]);
  useEffect(() => {
    if (!hl) return;
    listRef.current?.querySelector(`[data-ref="${CSS.escape(hl.ref)}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [hl]);

  const use = (m: ModelInfo, eff: Effort) => {
    const ref = modelRefOf(m);
    onClose();
    if (isDefault) void setAsDefault(m, eff);
    else target.setModel(ref, effortFor(m, eff));
  };
  const setAsDefault = async (m: ModelInfo, eff: Effort) => {
    try {
      await updateConfig({ default_model: modelRefOf(m), default_effort: effortFor(m, eff) });
      pushToast({ kind: 'info', title: `${m.display_name} is the default for new sessions`, ttl: 3000 });
    } catch (e) {
      pushToast({ kind: 'error', title: "Couldn't change the default model", body: e instanceof Error ? e.message : String(e), ttl: 6000 });
    }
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

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing) return;
    // Focused buttons (Fix key, a filter chip, a pin, the effort segment, Refresh) keep their own
    // Enter; Tab / Shift+Tab move focus normally inside the dialog's focus trap.
    const t = e.target as HTMLElement;
    const onControl = t !== inputRef.current && !!t.closest?.(CONTROL);
    const i = hl ? rows.indexOf(hl) : -1;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!rows.length) return;
      const n = (i + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length;
      setHighlight(rows[n]!.ref);
    } else if (e.key === 'Home' && e.ctrlKey) {
      e.preventDefault();
      if (rows[0]) setHighlight(rows[0].ref);
    } else if (e.key === 'End' && e.ctrlKey) {
      e.preventDefault();
      if (rows.length) setHighlight(rows[rows.length - 1]!.ref);
    } else if (e.key === 'Enter' && hlModel && !onControl) {
      e.preventDefault();
      if (e.shiftKey && canSetDefault) {
        onClose();
        void setAsDefault(hlModel, effort);
      } else use(hlModel, effort);
    } else if (e.key.toLowerCase() === 'e' && (e.ctrlKey || e.metaKey) && !e.altKey && hlModel?.effort_levels.length) {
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

  const enterLabel = isDefault ? 'set as default' : initial.kind === 'home' ? 'use for the new session' : 'use in this session';
  const hasDeepSeek = models.some((m) => m.provider === 'deepseek');
  const priceNote = `$ per 1M tokens${hasDeepSeek ? ' · DeepSeek off-peak (×2 at peak)' : ''}`;
  const fromComposer = state.from === 'composer' && !!(style.bottom !== undefined);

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
      <div className="flex h-12 shrink-0 items-center gap-2.5 border-b border-border-subtle pr-2 pl-4 text-fg-3">
        <Search size={18} strokeWidth={1.75} aria-hidden />
        <input
          ref={inputRef}
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={hl ? `${listId}-${hl.ref}` : undefined}
          aria-label="Search models"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search models, providers or capabilities"
          className="min-w-0 flex-1 bg-transparent text-md text-fg outline-none placeholder:text-fg-3"
        />
        <IconButton label="Refresh model list" size={28} onClick={() => void refresh()} disabled={refreshing}>
          {refreshing ? <Spinner size={14} decorative /> : <RefreshCw size={15} strokeWidth={1.75} />}
        </IconButton>
        <Kbd keys="Esc" />
      </div>
      <ModelFilterChips models={models} value={filter} onChange={setFilter} pinned={pinned} />
      {imageCount ? (
        <div className="mx-4 mt-2.5 flex items-center gap-2 rounded-md border border-border-subtle bg-sunken px-2.5 py-1.75 text-xs text-fg-2">
          <ImageIcon size={14} strokeWidth={1.75} className="shrink-0 text-fg-3" aria-hidden />
          <span>
            <b className="font-semibold text-fg">
              {imageCount} {imageCount === 1 ? 'image' : 'images'} attached.
            </b>{' '}
            Text-only models can't see {imageCount === 1 ? 'it' : 'them'}, so they are dimmed. You can still pick one; the image is sent as a placeholder.
          </span>
        </div>
      ) : null}
      <div role="row" className={`grid shrink-0 items-center gap-x-2 px-4 pt-3 pb-1.5 text-2xs font-semibold tracking-[.02em] text-fg-3 uppercase ${PICKER_COLS}`}>
        <span>Model</span>
        <span className="text-right">Context</span>
        <span className="text-right">Input</span>
        <span className="text-right">Cached</span>
        <span className="text-right">Output</span>
        <span className="text-right">Capabilities</span>
      </div>
      <div ref={listRef} id={listId} role="listbox" aria-label="Models" className={fromComposer ? 'min-h-0 flex-1 overflow-y-auto px-2 pb-2' : 'max-h-113 min-h-0 overflow-y-auto px-2 pb-2'}>
        {groups.map((g) => {
          const rejected = providerCollapsed(g.status);
          const host = providerHost(config?.providers[g.provider]?.base_url);
          const all = [...g.models, ...g.folded];
          const list = rejected ? all.filter((m) => modelRefOf(m) === currentRef) : expanded.has(g.provider) ? all : g.models;
          return (
            <div key={g.provider} role="group" aria-label={g.label}>
              <ProviderGroup
                provider={g.provider}
                label={g.label}
                host={host}
                status={g.status}
                now={now}
                hiddenCount={rejected ? all.length - list.length : 0}
                action={rejected ? (needsKey(g.status) ? 'add' : 'fix') : null}
                onFixKey={() => {
                  onClose();
                  openSettings('providers');
                }}
              />
              {list.map((m) => {
                    const ref = modelRefOf(m);
                    return (
                      <div key={ref} data-ref={ref}>
                        <ModelRow
                          id={`${listId}-${ref}`}
                          model={m}
                          current={ref === currentRef}
                          selected={hl?.ref === ref}
                          dim={rejected || (imageCount > 0 && !m.supports_images)}
                          pinned={pinned.has(ref)}
                          best={best}
                          onHover={() => setHighlight(ref)}
                          onPick={() => use(m, ref === hl?.ref ? effort : effortFor(m, currentEffort))}
                          onTogglePin={() => togglePin(ref)}
                        />
                      </div>
                    );
                  })}
              {!rejected && g.folded.length && !expanded.has(g.provider) ? <FoldedRow names={g.folded.map((m) => m.display_name)} onExpand={() => setExpanded((s) => new Set([...s, g.provider]))} /> : null}
            </div>
          );
        })}
        {!groups.length ? (
          <p role="status" className="m-0 flex items-center justify-center gap-2 px-2 py-8 text-center text-sm text-fg-3">
            {!modelsLoaded ? (
              <>
                <Spinner size={14} decorative /> Loading models…
              </>
            ) : models.length ? (
              `No models match${query ? ` “${query}”` : ' this filter'}.`
            ) : (
              'No models yet. Add a provider key in Settings › Providers, then refresh.'
            )}
          </p>
        ) : null}
      </div>
      <ModelPickerFooter
        model={hlModel}
        effort={effort}
        onEffort={setEffort}
        coldCost={hlModel && !isDefault ? coldCacheCost(session?.usage.last_context_tokens ?? 0, hlModel) : null}
        isCurrent={!!hlModel && modelRefOf(hlModel) === currentRef}
        enterLabel={enterLabel}
        showDefault={canSetDefault && !isDefault}
        priceNote={priceNote}
      />
    </Modal>
  );
}
