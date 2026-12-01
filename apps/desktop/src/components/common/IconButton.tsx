import { forwardRef, type ComponentProps, type ReactNode } from 'react';
import { cx } from './cx';
import { Tooltip } from './Tooltip';

export interface IconButtonProps extends Omit<ComponentProps<'button'>, 'children'> {
  /** Accessible name; also the tooltip text. */
  label: string;
  /** Shortcut shown in the tooltip ("Ctrl I"). */
  shortcut?: string;
  /** 32 (default), 28 or 24 px (24 is the minimum target). */
  size?: 32 | 28 | 24;
  children: ReactNode;
  /** Skip the tooltip (e.g. inside menus). */
  noTooltip?: boolean;
  tooltipSide?: 'top' | 'bottom' | 'left' | 'right';
}

const SIZE = { 32: 'size-8 rounded-md', 28: 'size-7 rounded-sm', 24: 'size-6 rounded-sm' } as const;

/** Icon-only button: text-3 icon (≥ 3:1), hover overlay, `aria-pressed` styling for toggles. */
export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { label, shortcut, size = 32, className, children, noTooltip, tooltipSide, type = 'button', ...rest },
  ref,
) {
  const btn = (
    <button
      ref={ref}
      type={type}
      aria-label={label}
      className={cx(
        'inline-flex shrink-0 items-center justify-center text-fg-3 transition-colors duration-(--dur-fast)',
        'hover:bg-hover hover:text-fg aria-pressed:bg-active aria-pressed:text-fg aria-expanded:bg-active aria-expanded:text-fg disabled:pointer-events-none disabled:opacity-45',
        SIZE[size],
        className,
      )}
      {...rest}
    >
      {children}
    </button>
  );
  return noTooltip ? (
    btn
  ) : (
    <Tooltip content={label} shortcut={shortcut} side={tooltipSide}>
      {btn}
    </Tooltip>
  );
});
