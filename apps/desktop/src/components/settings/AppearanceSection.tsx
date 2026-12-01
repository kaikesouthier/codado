import { Monitor, Moon, Sun } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { setAppSettings, useAppSettings } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { resolveTheme } from '@/lib/appearance';
import type { AppSettings } from '@/lib/bridge';
import { Segmented, Slider, Switch, cx } from '../common';
import { maxZoom, ZOOM_MIN } from '../app/GlobalShortcuts';
import { useWindowWidth } from '../app/layout';
import { SetRow, SettingsCard, saveSetting } from './SettingsCard';

type Theme = AppSettings['theme'];

const set = (what: string, patch: Partial<AppSettings>) => void saveSetting(what, () => setAppSettings(patch));

function ThemeCard({ value, current, label, icon, onPick, children }: { value: Theme; current: Theme; label: string; icon: ReactNode; onPick(t: Theme): void; children: ReactNode }) {
  const on = value === current;
  return (
    <button
      type="button"
      role="radio"
      aria-checked={on}
      onClick={() => onPick(value)}
      className={cx(
        'grid min-w-0 gap-2 rounded-lg border px-1.5 pt-1.5 pb-2 text-left transition-colors duration-(--dur-fast)',
        on ? 'border-accent-border bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent-border)]' : 'border-border-subtle hover:bg-hover',
      )}
    >
      {children}
      <span className="flex items-center gap-1.5 px-1 text-xs font-semibold text-fg">
        <span className="text-fg-3">{icon}</span>
        {label}
      </span>
    </button>
  );
}

/** Slider that shows its value at once and saves 150 ms after the last change (no write per pixel). */
function SavedSlider({ label, value, min, max, step, format, onCommit }: { label: string; value: number; min: number; max: number; step: number; format(v: number): string; onCommit(v: number): void }) {
  const [local, setLocal] = useState(value);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => setLocal(value), [value]);
  useEffect(() => () => clearTimeout(timer.current), []);
  return (
    <Slider
      label={label}
      value={local}
      min={min}
      max={max}
      step={step}
      format={format}
      onChange={(v) => {
        setLocal(v);
        clearTimeout(timer.current);
        timer.current = setTimeout(() => onCommit(v), 150);
      }}
    />
  );
}

/** A picture of one theme (fixed colors on purpose: it shows the theme, not the current one). */
function Preview({ kind }: { kind: 'ink' | 'paper' }) {
  return (
    <span className={`ui-tc ui-tc-${kind} block`}>
      <span className="s" />
      <span className="l a" style={{ left: '7%', top: 10, width: '16%' }} />
      <span className="l" style={{ left: '7%', top: 22, width: '12%' }} />
      <span className="l" style={{ left: '38%', top: 10, width: '46%' }} />
      <span className="l" style={{ left: '38%', top: 22, width: '34%' }} />
      <span className="c" />
    </span>
  );
}

/**
 * Settings › Appearance (DESIGN.md §6.19). Card Theme: preview cards (Ink, Paper, Match system; the
 * card for what is on screen is checked). Card Text: Reading font (Serif / Sans), Reading size, Code
 * size, Interface size (sliders with readouts), Density. Card Window and motion: Reduce motion and
 * the system title bar escape hatch (§6.1; from the next launch). No accent picker.
 */
export function AppearanceSection() {
  const s = useAppSettings();
  const bridge = getBridge();
  const shown = resolveTheme(s.theme);
  useWindowWidth(); // re-render on resize: the size cap follows the window
  // Up to 200 % (DESIGN.md §8), but never so large that the window drops below 720x450 CSS px.
  const zoomCap = Math.max(Math.round(s.zoom * 100), Math.floor(maxZoom(s.zoom) * 20) * 5);
  return (
    <>
      <SettingsCard id="appearance-theme" title="Theme">
        <div id="settings-row-theme" role="radiogroup" aria-label="Theme" className="grid grid-cols-3 gap-2 px-4 pb-4">
          <ThemeCard value="dark" current={s.theme} label="Ink" icon={<Moon size={14} strokeWidth={1.75} />} onPick={(theme) => set('the theme', { theme })}>
            <Preview kind="ink" />
          </ThemeCard>
          <ThemeCard value="light" current={s.theme} label="Paper" icon={<Sun size={14} strokeWidth={1.75} />} onPick={(theme) => set('the theme', { theme })}>
            <Preview kind="paper" />
          </ThemeCard>
          <ThemeCard value="system" current={s.theme} label={`Match system${s.theme === 'system' ? ` (${shown === 'dark' ? 'Ink' : 'Paper'})` : ''}`} icon={<Monitor size={14} strokeWidth={1.75} />} onPick={(theme) => set('the theme', { theme })}>
            <span className="ui-tc ui-tc-paper relative block">
              <span className="s" />
              <span className="l a" style={{ left: '7%', top: 10, width: '16%' }} />
              <span className="l" style={{ left: '38%', top: 10, width: '46%' }} />
              <span className="c" />
              <span className="ui-tc-split ui-tc ui-tc-ink">
                <span className="s" />
                <span className="l" style={{ left: '38%', top: 10, width: '46%' }} />
                <span className="l" style={{ left: '38%', top: 22, width: '34%' }} />
                <span className="c" />
              </span>
            </span>
          </ThemeCard>
        </div>
      </SettingsCard>
      <SettingsCard id="appearance-text" title="Text">
        <SetRow row="reading-font" label="Reading font" help="Assistant replies. Serif reads like a page; sans fits more.">
          <Segmented<AppSettings['readingFont']>
            label="Reading font"
            value={s.readingFont}
            onChange={(readingFont) => set('the reading font', { readingFont })}
            items={[
              { value: 'serif', label: 'Serif' },
              { value: 'sans', label: 'Sans' },
            ]}
          />
        </SetRow>
        <SetRow row="reading-size" label="Reading size" help="Assistant replies">
          <SavedSlider label="Reading size" value={s.proseSize} min={14} max={20} step={1} format={(v) => `${v} px`} onCommit={(proseSize) => set('the reading size', { proseSize })} />
        </SetRow>
        <SetRow row="code-size" label="Code size" help="Code blocks, diffs and tool output">
          <SavedSlider label="Code size" value={s.codeSize} min={11} max={15} step={0.5} format={(v) => `${v} px`} onCommit={(codeSize) => set('the code size', { codeSize })} />
        </SetRow>
        <SetRow row="interface-size" label="Interface size" help="Everything at once · Ctrl = / Ctrl − / Ctrl 0">
          <SavedSlider label="Interface size" value={Math.round(s.zoom * 100)} min={Math.round(ZOOM_MIN * 100)} max={zoomCap} step={5} format={(v) => `${v}%`} onCommit={(v) => set('the interface size', { zoom: v / 100 })} />
        </SetRow>
        <SetRow row="density" label="Density" help="Compact tightens rows and widens the column">
          <Segmented<AppSettings['density']>
            label="Density"
            value={s.density}
            onChange={(density) => set('the density', { density })}
            items={[
              { value: 'comfortable', label: 'Comfortable' },
              { value: 'compact', label: 'Compact' },
            ]}
          />
        </SetRow>
      </SettingsCard>
      <SettingsCard id="appearance-window" title="Window and motion">
        <SetRow row="reduce-motion" label="Reduce motion" help="Stops shimmer, spinners and expand animations">
          <Switch label="Reduce motion" checked={s.reduceMotion} onChange={(reduceMotion) => set('reduce motion', { reduceMotion })} />
        </SetRow>
        {bridge.kind === 'electron' || bridge.platform === 'linux' || bridge.platform === 'win32' ? (
          <SetRow row="title-bar" label="Use system title bar" help="Uses the native window frame. Takes effect the next time you open the app.">
            <Switch label="Use system title bar" checked={s.useSystemTitleBar} onChange={(useSystemTitleBar) => set('the title bar setting', { useSystemTitleBar })} />
          </SetRow>
        ) : null}
      </SettingsCard>
    </>
  );
}
