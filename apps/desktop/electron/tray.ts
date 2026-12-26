/**
 * Tray icon (DESIGN.md §6.22): the monochrome mark with a count badge — amber for sessions that
 * need you, accent for running ones — and a menu: Show codado, "N sessions need you" (opens the
 * next one), New session, Quit codado… On Windows the taskbar button also gets the badge as its
 * overlay icon. Lane "shell".
 */
import { Menu, nativeImage, nativeTheme, Tray, type BrowserWindow, type NativeImage } from 'electron';
import type { AppCommand } from '../src/lib/ipc-contract';
import { execFile } from 'node:child_process';
import { ACCENT, AMBER, INK, WHITE, badgePng, badgeText, markPng, type MarkStyle } from './icons';

export interface BadgeCounts {
  needsYou: number;
  running: number;
}

export interface TrayActions {
  show(): void;
  command(cmd: AppCommand): void;
  quit(): void;
}

/** 16 px tray icon at every common scale factor. */
const TRAY_REPS: Array<[size: number, scale: number]> = [
  [16, 1],
  [20, 1.25],
  [24, 1.5],
  [32, 2],
];

export function appIcon(size = 256): NativeImage {
  return nativeImage.createFromBuffer(markPng(size, { variant: 'color' }));
}

function trayVariant(): MarkStyle['variant'] {
  if (process.platform === 'win32') return nativeTheme.shouldUseDarkColorsForSystemIntegratedUI ? 'light' : 'dark';
  // Linux panels are dark far more often than not; the white mark reads on both mid and dark.
  return 'light';
}

function badgeStyle(counts: BadgeCounts): MarkStyle['badge'] {
  if (counts.needsYou > 0) return { text: badgeText(counts.needsYou), fill: AMBER, ink: INK };
  if (counts.running > 0) return { text: badgeText(counts.running), fill: ACCENT, ink: WHITE };
  return null;
}

/** Whether the Linux desktop shows tray icons; false when it cannot be told. */
function linuxTrayHost(): Promise<boolean> {
  const name = 'org.kde.StatusNotifierWatcher';
  const args = ['--session', '--print-reply', '--reply-timeout=3000', `--dest=${name}`, '/StatusNotifierWatcher', 'org.freedesktop.DBus.Properties.Get', `string:${name}`, 'string:IsStatusNotifierHostRegistered'];
  return new Promise((resolve) => execFile('dbus-send', args, { timeout: 5_000 }, (e, out) => resolve(!e && /boolean true/.test(out))));
}

export class AppTray {
  private tray: Tray | null = null;
  private counts: BadgeCounts = { needsYou: 0, running: 0 };
  private readonly images = new Map<string, NativeImage>();
  private lastKey = '';
  /** Something shows the icon. On Linux that depends on the desktop: stock GNOME shows none. */
  private hosted = process.platform !== 'linux';

  constructor(
    private readonly actions: TrayActions,
    private readonly window: () => BrowserWindow | null,
  ) {}

  create(): void {
    if (this.tray) return;
    try {
      this.tray = new Tray(this.trayImage());
    } catch (e) {
      console.warn('[codado] no tray available:', (e as Error).message);
      return;
    }
    if (process.platform === 'linux') void linuxTrayHost().then((yes) => (this.hosted = yes));
    this.tray.setToolTip('codado');
    this.tray.on('click', () => this.actions.show());
    this.render(true);
    nativeTheme.on('updated', () => this.render(true));
  }

  update(counts: BadgeCounts): void {
    if (counts.needsYou === this.counts.needsYou && counts.running === this.counts.running) return;
    this.counts = counts;
    this.render(false);
  }

  get current(): BadgeCounts {
    return this.counts;
  }

  /** There is an icon to come back from. */
  get available(): boolean {
    return this.tray !== null && this.hosted;
  }

  /** Draws the badge again. */
  refresh(): void {
    this.render(true);
  }

  destroy(): void {
    this.tray?.destroy();
    this.tray = null;
  }

  private render(force: boolean): void {
    const badge = badgeStyle(this.counts);
    const key = `${trayVariant()}|${badge?.text ?? ''}|${badge?.fill.join(',') ?? ''}|${this.counts.needsYou}|${this.counts.running}`;
    if (!force && key === this.lastKey) return;
    this.lastKey = key;
    if (this.tray) {
      this.tray.setImage(this.trayImage());
      const parts: string[] = [];
      if (this.counts.needsYou) parts.push(`${this.counts.needsYou} need${this.counts.needsYou === 1 ? 's' : ''} you`);
      if (this.counts.running) parts.push(`${this.counts.running} running`);
      this.tray.setToolTip(parts.length ? `codado — ${parts.join(' · ')}` : 'codado');
      this.tray.setContextMenu(this.menu());
    }
    this.applyTaskbarOverlay(badge ?? null);
  }

  private menu(): Menu {
    const n = this.counts.needsYou;
    const items: Electron.MenuItemConstructorOptions[] = [{ label: 'Show codado', click: () => this.actions.show() }];
    if (n > 0) {
      items.push({ label: `${n} session${n === 1 ? '' : 's'} need${n === 1 ? 's' : ''} you`, click: () => this.actions.command({ type: 'next_needs_you' }) });
    }
    items.push(
      { label: 'New session', click: () => this.actions.command({ type: 'new_session' }) },
      { type: 'separator' },
      { label: 'Quit codado…', click: () => this.actions.quit() },
    );
    return Menu.buildFromTemplate(items);
  }

  private trayImage(): NativeImage {
    const style: MarkStyle = { variant: trayVariant(), badge: badgeStyle(this.counts) };
    const key = `tray|${style.variant}|${style.badge?.text ?? ''}|${style.badge?.fill.join(',') ?? ''}`;
    let img = this.images.get(key);
    if (!img) {
      img = nativeImage.createEmpty();
      for (const [size, scaleFactor] of TRAY_REPS) img.addRepresentation({ scaleFactor, width: size, height: size, buffer: markPng(size, style) });
      this.images.set(key, img);
    }
    return img;
  }

  /** Windows taskbar button overlay (16 px DIP): the same badge, or none. */
  private applyTaskbarOverlay(badge: MarkStyle['badge']): void {
    if (process.platform !== 'win32') return;
    const win = this.window();
    if (!win || win.isDestroyed()) return;
    if (!badge) {
      win.setOverlayIcon(null, '');
      return;
    }
    const key = `overlay|${badge.text}|${badge.fill.join(',')}`;
    let img = this.images.get(key);
    if (!img) {
      img = nativeImage.createEmpty();
      for (const [size, scaleFactor] of TRAY_REPS) img.addRepresentation({ scaleFactor, width: size, height: size, buffer: badgePng(size, badge.text, badge.fill, badge.ink) });
      this.images.set(key, img);
    }
    const what = this.counts.needsYou ? `${this.counts.needsYou} need you` : `${this.counts.running} running`;
    win.setOverlayIcon(img, what);
  }
}
