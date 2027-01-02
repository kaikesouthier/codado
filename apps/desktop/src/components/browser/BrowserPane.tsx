/**
 * The browser pane (docs/BROWSER_PLAN.md): the focused session's browser, live, beside the
 * transcript. The daemon parks the real window off screen while this app claims the pane
 * (`browser_client`), streams the viewed tab as JPEG frames (`browser_frame`, one in flight until
 * `browser_view_ack`) and takes the user's mouse, wheel and keys (`browser_input`). "Pop out" puts
 * the real window on screen for what a picture cannot do (dropdowns, file pickers).
 */
import { ArrowLeft, ArrowRight, EyeOff, Globe, RotateCw, SquareArrowOutUpRight, X } from 'lucide-react';
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type FormEvent, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent } from 'react';
import { browserInput, browserView, browserViewAck, browserWindow, useConnection } from '@/lib/api';
import { onBrowserViewEvent, type BrowserViewEvent } from '@/lib/browserView';
import type { BrowserInputEvent, BrowserViewState, EventOf, SessionId } from '@/lib/protocol/types';
import { Button, IconButton, Tooltip, cx } from '../common';
import { addressToUrl, isAppKey, isPasteKey, keyInput, mouseInput, tabLabel, toPage, wheelInput, type KeyLike, type Size } from './browserInput';
import { clampPaneWidth, PANE_MIN_W, readPaneWidth, savePaneWidth } from './paneState';

export const POP_OUT_TOOLTIP = "Open as its own window — for dropdowns, file pickers, or anything the pane doesn't show";

/** Wait this long after the pane stops resizing before the page is resized to it. */
const RESIZE_DEBOUNCE_MS = 150;

type Frame = EventOf<'browser_frame'>;

const IS_MAC = typeof navigator !== 'undefined' && /mac/i.test(navigator.platform || navigator.userAgent);

let bitmaps: boolean | undefined;
/** Frames decode off the main thread (createImageBitmap) onto a canvas; else an <img> shows them. */
function canDrawBitmaps(): boolean {
  if (bitmaps === undefined) {
    try {
      bitmaps = typeof createImageBitmap === 'function' && typeof document !== 'undefined' && !!document.createElement('canvas').getContext('2d');
    } catch {
      bitmaps = false;
    }
  }
  return bitmaps;
}

/** The base64 picture as bytes. */
function bytesOf(data: string): Uint8Array<ArrayBuffer> {
  const from = (Uint8Array as unknown as { fromBase64?: (s: string) => Uint8Array<ArrayBuffer> }).fromBase64;
  if (from) return from(data);
  const bin = atob(data);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/**
 * Draws frames one at a time and acknowledges each, drawn or dropped: a frame that arrives while
 * one is being decoded waits; a newer one replaces (and acknowledges) the waiting one.
 */
export class FrameQueue {
  private busy = false;
  private next: Frame | null = null;
  private disposed = false;

  constructor(
    private readonly draw: (f: Frame) => Promise<boolean>,
    private readonly ack: (frame: number) => void,
  ) {}

  push(f: Frame): void {
    if (this.disposed) return this.ack(f.frame);
    if (this.busy) {
      if (this.next) this.ack(this.next.frame);
      this.next = f;
      return;
    }
    void this.run(f);
  }

  private async run(f: Frame): Promise<void> {
    this.busy = true;
    try {
      if (!this.disposed) await this.draw(f);
    } catch {
      /* a picture that does not decode is dropped */
    } finally {
      this.ack(f.frame);
      this.busy = false;
      const n = this.next;
      this.next = null;
      if (n) void this.run(n);
    }
  }

  dispose(): void {
    this.disposed = true;
    if (this.next) this.ack(this.next.frame);
    this.next = null;
  }
}

/** The pane's width handle: drag, or arrow keys, on the pane's left edge. */
export function ResizeHandle({ width, onWidth, label = 'Resize the browser pane' }: { label?: string; width: number; onWidth: (w: number, done: boolean) => void }) {
  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const startW = width;
    const el = e.currentTarget;
    el.setPointerCapture?.(e.pointerId);
    const move = (ev: PointerEvent) => onWidth(clampPaneWidth(startW + (startX - ev.clientX)), false);
    const up = (ev: PointerEvent) => {
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', up);
      el.removeEventListener('pointercancel', up);
      onWidth(clampPaneWidth(startW + (startX - ev.clientX)), true);
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
  };
  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 64 : 16;
    if (e.key === 'ArrowLeft') onWidth(clampPaneWidth(width + step), true);
    else if (e.key === 'ArrowRight') onWidth(clampPaneWidth(width - step), true);
    else return;
    e.preventDefault();
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={width}
      aria-valuemin={PANE_MIN_W}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      className="absolute inset-y-0 -left-1 z-10 w-2 cursor-col-resize touch-none outline-none hover:bg-accent/30 focus-visible:bg-accent/40"
    />
  );
}

export interface BrowserPaneProps {
  sessionId: SessionId;
  onClose: () => void;
  /** Room the pane always leaves beside it (the transcript, a docked inspector), in px. */
  reserve?: number;
}

/** The pane itself (AppShell mounts it for the focused session while it is open). */
export function BrowserPane({ sessionId, onClose, reserve = 400 }: BrowserPaneProps) {
  const connected = useConnection().status === 'connected';
  const [width, setWidth] = useState(readPaneWidth);
  const [state, setState] = useState<BrowserViewState | null>(null);
  const [unsupported, setUnsupported] = useState(false);
  /** The tab the user picked; null follows the agent. */
  const [pick, setPick] = useState<string | null>(null);
  const [box, setBox] = useState<Size>({ width: 0, height: 0 });
  const [scale, setScale] = useState(() => (typeof window === 'undefined' ? 1 : window.devicePixelRatio || 1));
  const [hasFrame, setHasFrame] = useState(false);
  const [address, setAddress] = useState('');
  const [editing, setEditing] = useState(false);
  const [navigating, setNavigating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [promptText, setPromptText] = useState('');

  const stageRef = useRef<HTMLDivElement>(null);
  const keysRef = useRef<HTMLTextAreaElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  /** The last picture drawn: its page size (input coordinates) and tab. */
  const frameRef = useRef<{ width: number; height: number; tab: string } | null>(null);
  const sessionRef = useRef(sessionId);
  const stateRef = useRef(state);
  stateRef.current = state;

  // ---- the session's state ------------------------------------------------------------------

  const viewed = state?.tabs.find((t) => t.name === state.viewing) ?? null;
  const showsPicture = !!state && !unsupported && !(state.popped && !state.headless) && state.tabs.length > 0;

  // Another session: start over (the next `browser_view` asks for it).
  useLayoutEffect(() => {
    sessionRef.current = sessionId;
    setState(null);
    setPick(null);
    setHasFrame(false);
    setError(null);
    setNavigating(false);
    frameRef.current = null;
  }, [sessionId]);

  // The agent moved to another tab, or started a call: follow it again.
  const follow = useRef<{ current: string | null; busy: boolean } | null>(null);
  useEffect(() => {
    const now = { current: state?.current ?? null, busy: !!state?.busy };
    const prev = follow.current;
    follow.current = now;
    if (prev && (prev.current !== now.current || (!prev.busy && now.busy))) setPick(null);
  }, [state?.current, state?.busy]);
  useEffect(() => {
    if (pick && state && !state.tabs.some((t) => t.name === pick)) setPick(null);
  }, [pick, state]);

  // The address field shows the viewed page unless the user is typing.
  useEffect(() => {
    if (!editing) setAddress(viewed?.url ?? '');
  }, [viewed?.url, editing]);
  // A navigation the user started is over once the address changes (or after a while).
  useEffect(() => {
    setNavigating(false);
  }, [viewed?.url]);
  useEffect(() => {
    if (!navigating) return;
    const t = setTimeout(() => setNavigating(false), 10_000);
    return () => clearTimeout(t);
  }, [navigating]);
  useEffect(() => {
    if (!state?.dialog) setPromptText('');
  }, [state?.dialog]);

  // ---- the view: size, tab, scale ------------------------------------------------------------

  useLayoutEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      return { width: Math.round(r.width), height: Math.round(r.height) };
    };
    setBox(measure());
    if (typeof ResizeObserver === 'undefined') return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ro = new ResizeObserver(() => {
      clearTimeout(timer);
      timer = setTimeout(() => setBox((b) => {
        const m = measure();
        return m.width === b.width && m.height === b.height ? b : m;
      }), RESIZE_DEBOUNCE_MS);
    });
    ro.observe(el);
    return () => {
      clearTimeout(timer);
      ro.disconnect();
    };
  }, []);

  // devicePixelRatio changes with the monitor and the app's zoom.
  useEffect(() => {
    if (typeof window === 'undefined' || !window.matchMedia) return;
    let mq: MediaQueryList | null = null;
    const watch = () => {
      setScale(window.devicePixelRatio || 1);
      mq?.removeEventListener?.('change', watch);
      mq = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`);
      mq.addEventListener?.('change', watch);
    };
    watch();
    return () => mq?.removeEventListener?.('change', watch);
  }, []);

  // A reconnect may reach a newer daemon: ask again.
  useEffect(() => {
    if (!connected) setUnsupported(false);
  }, [connected]);

  const applyState = useCallback((s: BrowserViewState) => {
    if (s.session_id !== sessionRef.current) return;
    setState(s);
  }, []);

  // Open, resize, another session, a tab picked, a reconnect: tell the daemon what to show.
  useEffect(() => {
    if (!connected || unsupported) return;
    let alive = true;
    const size = box.width > 0 && box.height > 0 ? { width: box.width, height: box.height } : {};
    browserView({ sessionId, tab: pick, ...size, scale })
      .then((s) => {
        if (!alive) return;
        if (s === null) setUnsupported(true);
        else applyState(s);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [connected, unsupported, sessionId, pick, box.width, box.height, scale, applyState]);

  // Closed (or the app went away): stop the view.
  useEffect(
    () => () => {
      void browserView({ sessionId: null }).catch(() => {});
    },
    [],
  );

  // ---- frames --------------------------------------------------------------------------------

  const draw = useCallback(async (f: Frame): Promise<boolean> => {
    const canvas = canvasRef.current;
    const ctx = canvas ? canvas.getContext('2d') : null;
    if (canvas && ctx) {
      const bmp = await createImageBitmap(new Blob([bytesOf(f.data)], { type: 'image/jpeg' }));
      try {
        if (canvas.width !== bmp.width) canvas.width = bmp.width;
        if (canvas.height !== bmp.height) canvas.height = bmp.height;
        ctx.drawImage(bmp, 0, 0);
      } finally {
        bmp.close();
      }
    } else if (imgRef.current) {
      imgRef.current.src = `data:image/jpeg;base64,${f.data}`;
    } else {
      return false;
    }
    frameRef.current = { width: f.width, height: f.height, tab: f.tab };
    setHasFrame(true);
    return true;
  }, []);

  useEffect(() => {
    const queue = new FrameQueue(draw, browserViewAck);
    const off = onBrowserViewEvent((ev: BrowserViewEvent) => {
      if (ev.type === 'browser_view_state') return applyState(ev.state);
      const s = stateRef.current;
      // Not this pane's picture (another session, a stale view, a popped-out window): acknowledged unseen.
      if (ev.session_id !== sessionRef.current || (s && s.popped && !s.headless)) return browserViewAck(ev.frame);
      queue.push(ev);
    });
    return () => {
      off();
      queue.dispose();
    };
  }, [draw, applyState]);

  // ---- input ---------------------------------------------------------------------------------

  const send = useCallback(
    (input: BrowserInputEvent, tab?: string | null) => {
      browserInput(sessionId, input, tab ?? frameRef.current?.tab ?? null).catch((e: unknown) => {
        if (input.kind !== 'navigate') return;
        setNavigating(false);
        setError(e instanceof Error ? e.message : String(e));
      });
    },
    [sessionId],
  );

  const pointAt = useCallback((e: { clientX: number; clientY: number }, clamp = false) => {
    const el = stageRef.current;
    const f = frameRef.current;
    if (!el || !f) return null;
    const r = el.getBoundingClientRect();
    return toPage({ x: e.clientX - r.left, y: e.clientY - r.top }, { width: r.width, height: r.height }, f, clamp);
  }, []);

  // Moves and wheel turns are sent at most once per animation frame (the latest move; summed wheel).
  const pending = useRef<{ move: BrowserInputEvent | null; wheel: Extract<BrowserInputEvent, { kind: 'wheel' }> | null; raf: number }>({ move: null, wheel: null, raf: 0 });
  const flush = useCallback(() => {
    const p = pending.current;
    if (p.raf) cancelAnimationFrame(p.raf);
    p.raf = 0;
    if (p.move) send(p.move);
    if (p.wheel) send(p.wheel);
    p.move = null;
    p.wheel = null;
  }, [send]);
  const schedule = useCallback(() => {
    const p = pending.current;
    if (!p.raf) p.raf = requestAnimationFrame(() => {
      p.raf = 0;
      flush();
    });
  }, [flush]);
  useEffect(() => () => cancelAnimationFrame(pending.current.raf), []);

  const dragging = useRef(false);
  const onMouseDown = (e: ReactMouseEvent<HTMLDivElement>) => {
    keysRef.current?.focus({ preventScroll: true });
    e.preventDefault();
    const at = pointAt(e);
    if (!at) return;
    flush();
    send(mouseInput('down', at, e));
    if (dragging.current) return;
    dragging.current = true;
    // The page keeps the mouse until the buttons are up, wherever the pointer goes.
    const move = (ev: MouseEvent) => {
      const p = pointAt(ev, true);
      if (!p) return;
      pending.current.move = mouseInput('move', p, ev);
      schedule();
    };
    const up = (ev: MouseEvent) => {
      const p = pointAt(ev, true);
      flush();
      if (p) send(mouseInput('up', p, ev));
      if (ev.buttons !== 0) return;
      dragging.current = false;
      window.removeEventListener('mousemove', move, true);
      window.removeEventListener('mouseup', up, true);
    };
    window.addEventListener('mousemove', move, true);
    window.addEventListener('mouseup', up, true);
  };
  const onMouseMove = (e: ReactMouseEvent<HTMLDivElement>) => {
    if (dragging.current) return;
    const at = pointAt(e);
    if (!at) return;
    pending.current.move = mouseInput('move', at, e);
    schedule();
  };

  // Wheel: a native listener, so the app never scrolls or zooms instead.
  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const at = pointAt(e);
      const f = frameRef.current;
      if (!at || !f) return;
      const w = wheelInput(at, e, f) as Extract<BrowserInputEvent, { kind: 'wheel' }>;
      const prev = pending.current.wheel;
      pending.current.wheel = prev && prev.modifiers === w.modifiers ? { ...w, delta_x: (prev.delta_x ?? 0) + (w.delta_x ?? 0), delta_y: (prev.delta_y ?? 0) + (w.delta_y ?? 0) } : w;
      if (prev && prev.modifiers !== w.modifiers) send(prev);
      schedule();
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [pointAt, schedule, send]);

  /** Keys the page saw go down: released when the page loses the keyboard (Ctrl+K, a click outside). */
  const held = useRef(new Map<string, KeyLike>());
  const onKey = (action: 'down' | 'up') => (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    // An input method is composing (its text arrives at compositionend), or the key is the app's.
    if (e.nativeEvent.isComposing || e.keyCode === 229 || isAppKey(e)) return;
    // Ctrl/Cmd+V pastes: the textarea gets the `paste` event, sent as text.
    if (isPasteKey(e)) return;
    e.preventDefault();
    e.stopPropagation();
    if (!frameRef.current) return;
    const k = e.nativeEvent;
    const id = k.code || k.key;
    if (action === 'down') held.current.set(id, { key: k.key, code: k.code, keyCode: k.keyCode, location: k.location, repeat: false, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false });
    else held.current.delete(id);
    send(keyInput(action, k, IS_MAC));
  };
  const releaseKeys = () => {
    for (const k of held.current.values()) send(keyInput('up', k, IS_MAC));
    held.current.clear();
  };

  const clearKeys = () => {
    if (keysRef.current) keysRef.current.value = '';
  };

  // ---- toolbar -------------------------------------------------------------------------------

  const navTab = state?.viewing ?? null;
  const go = (e: FormEvent) => {
    e.preventDefault();
    const url = addressToUrl(address);
    if (!url) {
      setError('Type an http or https address');
      return;
    }
    setError(null);
    setEditing(false);
    setNavigating(true);
    send({ kind: 'navigate', url }, navTab);
    keysRef.current?.focus({ preventScroll: true });
  };

  const popOut = (popped: boolean) => {
    browserWindow(sessionId, popped)
      .then((s) => s && applyState(s))
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)));
  };

  const answerDialog = (accept: boolean) => {
    const d = state?.dialog;
    if (!d) return;
    send({ kind: 'dialog', accept, text: accept && d.kind === 'prompt' ? promptText : null }, navTab);
    setState((s) => (s ? { ...s, dialog: null } : s));
  };

  const onWidth = (w: number, done: boolean) => {
    setWidth(w);
    if (done) savePaneWidth(w);
  };

  const hasTabs = !!state && state.tabs.length > 0;
  const canPop = hasTabs && !state.headless;
  const popped = !!state?.popped && !state.headless;
  const dialog = state?.dialog ?? null;

  return (
    <aside
      aria-label="Browser"
      data-focus-zone="browser"
      data-browser-pane
      style={{ width, maxWidth: `calc(100% - ${reserve}px)` }}
      className="relative flex min-h-0 min-w-72 shrink-0 flex-col border-l border-border-subtle bg-app"
    >
      <ResizeHandle width={width} onWidth={onWidth} />
      <div className="flex shrink-0 items-center gap-0.5 border-b border-border-subtle px-1.5 py-1.5">
        <IconButton label="Back" size={28} disabled={!hasTabs || popped} onClick={() => send({ kind: 'back' }, navTab)}>
          <ArrowLeft size={15} strokeWidth={1.75} />
        </IconButton>
        <IconButton label="Forward" size={28} disabled={!hasTabs || popped} onClick={() => send({ kind: 'forward' }, navTab)}>
          <ArrowRight size={15} strokeWidth={1.75} />
        </IconButton>
        {navigating ? (
          <IconButton
            label="Stop"
            size={28}
            onClick={() => {
              setNavigating(false);
              send({ kind: 'stop' }, navTab);
            }}
          >
            <X size={15} strokeWidth={1.75} />
          </IconButton>
        ) : (
          <IconButton label="Reload" size={28} disabled={!hasTabs || popped} onClick={() => send({ kind: 'reload' }, navTab)}>
            <RotateCw size={14} strokeWidth={1.75} />
          </IconButton>
        )}
        <form onSubmit={go} className="mx-1 min-w-0 flex-1">
          <input
            aria-label="Address"
            value={address}
            disabled={!hasTabs || popped}
            spellCheck={false}
            placeholder={hasTabs ? 'Address' : ''}
            onFocus={(e) => {
              setEditing(true);
              e.currentTarget.select();
            }}
            onBlur={() => setEditing(false)}
            onChange={(e) => {
              setEditing(true);
              setError(null);
              setAddress(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key !== 'Escape') return;
              e.preventDefault();
              setAddress(viewed?.url ?? '');
              setError(null);
              e.currentTarget.blur();
            }}
            className="h-7 w-full min-w-0 rounded-sm border border-border bg-sunken px-2 text-xs text-fg outline-none placeholder:text-fg-3 focus:outline-2 focus:outline-offset-1 focus:outline-focus disabled:opacity-60"
          />
        </form>
        <Tooltip content={POP_OUT_TOOLTIP} side="bottom">
          <Button variant="ghost" size="sm" disabled={!canPop || popped} icon={<SquareArrowOutUpRight size={13} strokeWidth={1.75} />} onClick={() => popOut(true)}>
            Pop out
          </Button>
        </Tooltip>
        <IconButton label="Close the browser pane" shortcut="Ctrl Shift B" size={28} onClick={onClose}>
          <X size={15} strokeWidth={1.75} />
        </IconButton>
      </div>

      {hasTabs ? (
        <div role="tablist" aria-label="Browser tabs" className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border-subtle px-2 py-1">
          {state.tabs.map((t) => {
            const selected = t.name === state.viewing;
            const agent = t.name === state.current;
            return (
              <button
                key={t.name}
                type="button"
                role="tab"
                aria-selected={selected}
                title={`${t.title ? `${t.title}\n` : ''}${t.url}${agent ? '\nThe agent works in this tab' : ''}`}
                onClick={() => setPick(t.name === state.current ? null : t.name)}
                className={cx(
                  'inline-flex h-6 max-w-44 min-w-0 shrink-0 items-center gap-1.5 rounded-sm px-2 text-xs transition-colors duration-(--dur-fast)',
                  selected ? 'bg-active text-fg' : 'text-fg-2 hover:bg-hover hover:text-fg',
                )}
              >
                {agent ? <span aria-label="The agent's tab" className="size-1.5 shrink-0 rounded-full bg-st-running" /> : null}
                <span className="truncate">{tabLabel(t)}</span>
                {t.private ? <EyeOff size={11} strokeWidth={1.75} aria-label="Private" className="shrink-0 text-fg-3" /> : null}
              </button>
            );
          })}
        </div>
      ) : null}

      {state?.handoff && !popped ? (
        <div role="status" className="flex shrink-0 items-center gap-3 border-b border-warn-border bg-warn-soft px-3 py-2 text-sm text-fg">
          <div className="min-w-0 flex-1">
            <p className="font-medium">The agent handed this page to you — finish it, then press Done in the page</p>
            {canPop ? (
              <p className="text-xs text-fg-2">
                A check like Cloudflare&apos;s needs your own mouse, which clicks in this pane are not: pop the window out (or press Take over in the page) and
                solve it there.
              </p>
            ) : null}
          </div>
          {canPop ? (
            <Button variant="secondary" size="sm" icon={<SquareArrowOutUpRight size={13} strokeWidth={1.75} />} onClick={() => popOut(true)}>
              Pop out
            </Button>
          ) : null}
        </div>
      ) : null}
      {error ? (
        <div role="alert" className="flex shrink-0 items-center gap-2 border-b border-border-subtle bg-danger-soft px-3 py-1.5 text-xs text-fg">
          <span className="min-w-0 flex-1">{error}</span>
          <IconButton label="Dismiss" size={24} onClick={() => setError(null)}>
            <X size={13} strokeWidth={1.75} />
          </IconButton>
        </div>
      ) : null}

      <div
        ref={stageRef}
        data-browser-stage
        onMouseDown={showsPicture ? onMouseDown : undefined}
        onMouseMove={showsPicture ? onMouseMove : undefined}
        onContextMenu={(e) => e.preventDefault()}
        className={cx('relative min-h-0 flex-1 overflow-hidden bg-sunken', showsPicture && 'focus-within:outline-2 focus-within:-outline-offset-2 focus-within:outline-focus')}
      >
        {canDrawBitmaps() ? (
          <canvas ref={canvasRef} aria-hidden className={cx('pointer-events-none absolute inset-0 size-full object-contain', !(showsPicture && hasFrame) && 'invisible')} />
        ) : (
          <img ref={imgRef} alt="" aria-hidden className={cx('pointer-events-none absolute inset-0 size-full object-contain', !(showsPicture && hasFrame) && 'invisible')} />
        )}
        {showsPicture ? (
          <textarea
            ref={keysRef}
            aria-label={`Web page${viewed ? `: ${tabLabel(viewed)}` : ''}`}
            aria-roledescription="browser page"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            onKeyDown={onKey('down')}
            onKeyUp={onKey('up')}
            onBlur={releaseKeys}
            onCompositionEnd={(e) => {
              if (e.data) send({ kind: 'text', text: e.data });
              clearKeys();
            }}
            onPaste={(e) => {
              e.preventDefault();
              const text = e.clipboardData?.getData('text/plain') ?? '';
              if (text) send({ kind: 'text', text });
            }}
            onInput={(e) => {
              if (!(e.nativeEvent as InputEvent).isComposing) clearKeys();
            }}
            className="absolute top-0 left-0 size-px resize-none overflow-hidden border-0 p-0 opacity-0"
          />
        ) : null}

        {unsupported ? (
          <Placeholder>This daemon can’t show its browser here. Update codado to use the pane.</Placeholder>
        ) : popped ? (
          <Placeholder>
            <span>The browser is in its own window</span>
            <Button size="sm" onClick={() => popOut(false)}>
              Dock back
            </Button>
          </Placeholder>
        ) : state && !hasTabs ? (
          <Placeholder>
            <Globe size={20} strokeWidth={1.5} aria-hidden className="text-fg-3" />
            <span>The browser opens when the agent starts browsing</span>
          </Placeholder>
        ) : null}

        {state?.busy && showsPicture ? (
          <div role="status" className="pointer-events-none absolute bottom-2 left-2 inline-flex items-center gap-1.5 rounded-full bg-raised/90 px-2.5 py-1 text-2xs text-fg-2 shadow-pop">
            <span aria-hidden className="size-1.5 animate-pulse rounded-full bg-st-running" />
            The agent is using the browser
          </div>
        ) : null}

        {dialog && showsPicture ? (
          <div className="absolute inset-0 flex items-start justify-center bg-black/30 p-4" onMouseDown={(e) => e.stopPropagation()}>
            <div role="alertdialog" aria-label="Page dialog" aria-describedby="browser-dialog-message" className="mt-6 w-full max-w-sm rounded-lg border border-border bg-raised p-3 shadow-pop">
              <p id="browser-dialog-message" className="text-sm whitespace-pre-wrap text-fg">
                {dialog.message || (dialog.kind === 'beforeunload' ? 'Leave this page? Changes you made may not be saved.' : 'The page asks:')}
              </p>
              {dialog.kind === 'prompt' ? (
                <input
                  aria-label="Answer"
                  value={promptText}
                  onChange={(e) => setPromptText(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') answerDialog(true);
                  }}
                  className="mt-2 h-7 w-full rounded-sm border border-border bg-sunken px-2 text-sm text-fg outline-none focus:outline-2 focus:outline-offset-1 focus:outline-focus"
                />
              ) : null}
              <div className="mt-3 flex justify-end gap-2">
                {dialog.kind !== 'alert' ? (
                  <Button size="sm" onClick={() => answerDialog(false)}>
                    Cancel
                  </Button>
                ) : null}
                <Button size="sm" variant="primary" onClick={() => answerDialog(true)}>
                  OK
                </Button>
              </div>
            </div>
          </div>
        ) : null}
      </div>
    </aside>
  );
}

function Placeholder({ children }: { children: React.ReactNode }) {
  return <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 p-6 text-center text-sm text-fg-2">{children}</div>;
}
