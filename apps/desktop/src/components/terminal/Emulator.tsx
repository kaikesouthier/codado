/**
 * One terminal on screen (xterm.js). The daemon keeps what it printed: mounting replays it, and
 * every piece is acknowledged once drawn, so a flood never piles up here. Loaded on demand.
 */
import '@xterm/xterm/css/xterm.css';
import { FitAddon } from '@xterm/addon-fit';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { Terminal, type ITheme } from '@xterm/xterm';
import { useEffect, useRef } from 'react';
import { terminalAck, terminalAttach, terminalDetach, terminalInput, terminalResize, useConnection } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { onTerminalOutput } from '@/lib/terminals';
import { isShellKey } from './terminalKeys';
import { onFocusTerminal, rememberSize } from './terminalState';

function theme(): ITheme {
  const css = getComputedStyle(document.documentElement);
  const v = (n: string) => css.getPropertyValue(`--${n}`).trim();
  const [green, red, yellow, blue, magenta, cyan] = ['term-green', 'term-red', 'term-yellow', 'term-blue', 'term-magenta', 'term-cyan'].map(v);
  return {
    background: v('term-bg'),
    foreground: v('term-fg'),
    cursor: v('accent-text'),
    cursorAccent: v('term-bg'),
    selectionBackground: v('accent-border'),
    selectionInactiveBackground: v('border-strong'),
    black: v('term-bg'),
    brightBlack: v('term-dim'),
    white: v('term-fg'),
    brightWhite: v('text'),
    green,
    brightGreen: green,
    red,
    brightRed: red,
    yellow,
    brightYellow: yellow,
    blue,
    brightBlue: blue,
    magenta,
    brightMagenta: magenta,
    cyan,
    brightCyan: cyan,
  };
}

function bytes(base64: string): Uint8Array {
  const s = atob(base64);
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}

/** What the emulator answers by itself to a program's question: not sent for what is only replayed. */
// eslint-disable-next-line no-control-regex
const ANSWER = /^\x1b(?:\[[?>]?[\d;]*\$?[a-zA-Z]$|\]|P)/;

export interface EmulatorProps {
  id: string;
  label: string;
  /** The selected text changed (empty: nothing is selected). */
  onSelection(text: string): void;
}

export default function Emulator({ id, label, onSelection }: EmulatorProps) {
  const host = useRef<HTMLDivElement>(null);
  const connected = useConnection().status === 'connected';
  const selection = useRef(onSelection);
  useEffect(() => {
    selection.current = onSelection;
  }, [onSelection]);

  useEffect(() => {
    const el = host.current;
    if (!el || !connected) return;
    const css = getComputedStyle(document.documentElement);
    const term = new Terminal({
      fontFamily: css.getPropertyValue('--font-mono').trim() || 'monospace',
      fontSize: 12.5,
      lineHeight: 1.25,
      scrollback: 10_000,
      cursorBlink: true,
      // Windows' console layer garbles the marks around a paste (a stray `~`, a lost first line).
      ignoreBracketedPasteMode: /Windows/.test(navigator.userAgent),
      // The app's theme may be light; what programs print is made for dark ones.
      minimumContrastRatio: 4.5,
      theme: theme(),
    });
    // Links a program marks as such (OSC 8): like the ones found in its text.
    term.options.linkHandler = { activate: (e, uri) => void ((e.ctrlKey || e.metaKey) && getBridge().openExternal(uri)) };
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.loadAddon(new WebLinksAddon((e, uri) => (e.ctrlKey || e.metaKey) && void getBridge().openExternal(uri)));
    // The daemon answers where the cursor is and what the terminal can do (it must also when no
    // window shows it): a second answer would be typed into the shell.
    for (const final of ['n', 'c']) term.parser.registerCsiHandler({ final }, () => true);

    let alive = true;
    let replaying = 0;
    const offs: Array<() => void> = [];
    const copy = () => {
      void navigator.clipboard.writeText(term.getSelection()).catch(() => {});
      term.clearSelection();
    };
    term.attachCustomKeyEventHandler((e) => {
      if (!isShellKey(e)) return false;
      const key = e.key.toLowerCase();
      if (!(e.ctrlKey || e.metaKey) || e.altKey) return true;
      if (key === 'c' && (e.shiftKey || term.hasSelection())) {
        if (e.type === 'keydown' && term.hasSelection()) copy();
        e.preventDefault();
        return false;
      }
      // Left to the page: it pastes, as one piece where the shell supports it.
      return key !== 'v';
    });
    const onContext = (e: MouseEvent) => {
      // Like the terminals of Windows: copies what is selected, else pastes.
      e.preventDefault();
      if (term.hasSelection()) return copy();
      void navigator.clipboard
        .readText()
        .then((t) => alive && t && term.paste(t))
        .catch(() => {});
    };

    const start = () => {
      if (!alive) return;
      term.open(el);
      term.textarea?.setAttribute('aria-label', label);
      el.addEventListener('contextmenu', onContext);
      offs.push(() => el.removeEventListener('contextmenu', onContext));
      const measure = () => {
        // Hidden, or squeezed to nothing: the shell keeps its size.
        if (el.clientWidth < 40 || el.clientHeight < 20) return;
        fit.fit();
        rememberSize(term.cols, term.rows);
      };
      measure();
      offs.push(
        onTerminalOutput(id, (ev) => {
          if (ev.replay) replaying++;
          if (ev.reset) term.write('\x1bc');
          term.write(bytes(ev.data), () => {
            if (ev.replay) replaying--;
            if (alive) terminalAck(id, ev.offset);
          });
        }),
      );
      const typed = term.onData((data) => {
        if (replaying && ANSWER.test(data)) return;
        terminalInput(id, data);
      });
      const binary = term.onBinary((data) => terminalInput(id, data));
      const selected = term.onSelectionChange(() => selection.current(term.getSelection()));
      offs.push(
        () => typed.dispose(),
        () => binary.dispose(),
        () => selected.dispose(),
      );
      void terminalAttach(id, term.cols, term.rows).catch(() => {});

      let sent = `${term.cols}x${term.rows}`;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const ro = new ResizeObserver(() => {
        clearTimeout(timer);
        timer = setTimeout(() => {
          measure();
          const now = `${term.cols}x${term.rows}`;
          if (now === sent) return;
          sent = now;
          terminalResize(id, term.cols, term.rows);
        }, 60);
      });
      ro.observe(el);
      const mo = new MutationObserver(() => {
        term.options.theme = theme();
      });
      mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
      offs.push(
        () => clearTimeout(timer),
        () => ro.disconnect(),
        () => mo.disconnect(),
      );
      offs.push(onFocusTerminal(() => term.focus()));
    };
    // Measured with the real font, or every column would be off once it arrives.
    void Promise.race([document.fonts?.load?.('12.5px "JetBrains Mono Variable"') ?? Promise.resolve(), new Promise((r) => setTimeout(r, 1000))]).then(start, start);

    return () => {
      alive = false;
      offs.forEach((off) => off());
      terminalDetach(id);
      selection.current('');
      term.dispose();
    };
  }, [id, label, connected]);

  return <div ref={host} data-terminal style={{ fontFeatureSettings: 'var(--ff-mono-features)' }} className="size-full min-h-0 min-w-0" />;
}
