import type { CSSProperties } from 'react';
import { cx } from './cx';

export interface SliderProps {
  label: string;
  value: number;
  min: number;
  max: number;
  step: number;
  onChange(value: number): void;
  /** Readout on the right ("100%", "16 px"). */
  format?(value: number): string;
  className?: string;
}

/**
 * Range slider (Settings › Appearance sizes): native `<input type=range>` for keyboard and AT,
 * styled per the reference (4 px track, accent fill, 16 px thumb) in ui.css (`.ui-slider`).
 */
export function Slider({ label, value, min, max, step, onChange, format, className }: SliderProps) {
  const pct = ((value - min) / (max - min)) * 100;
  return (
    <span className={cx('grid grid-cols-[160px_56px] items-center gap-3', className)}>
      <input
        type="range"
        aria-label={label}
        min={min}
        max={max}
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="ui-slider"
        style={{ '--fill': `${pct}%` } as CSSProperties}
      />
      <span className="text-right font-mono text-xs leading-none font-semibold text-fg">{format ? format(value) : value}</span>
    </span>
  );
}
