import type { ComponentProps, ReactNode } from 'react';
import { cx } from './cx';
import { Kbd } from './Kbd';

export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger' | 'danger-solid';

export interface ButtonProps extends ComponentProps<'button'> {
  /** primary = accent fill (one per surface); secondary = raised + border; ghost; danger (text); danger-solid (confirm). */
  variant?: ButtonVariant;
  /** md = 32 px (--control-h), sm = 26 px. */
  size?: 'md' | 'sm';
  /** Leading icon (lucide, 16 px; 14 px in sm). */
  icon?: ReactNode;
  /** Keycap hint rendered inside the button ("Alt+Enter"). */
  kbd?: string;
}

const VARIANT: Record<ButtonVariant, string> = {
  primary: 'bg-accent text-on-accent hover:bg-accent-hover',
  secondary: 'bg-raised text-fg border border-border hover:bg-raised-hover',
  ghost: 'text-fg-2 hover:bg-hover hover:text-fg',
  danger: 'text-danger hover:bg-danger-soft',
  'danger-solid': 'bg-danger-solid text-on-accent hover:opacity-90',
};

/** One button vocabulary everywhere (DESIGN.md §5). */
export function Button({ variant = 'secondary', size = 'md', icon, kbd, className, children, type = 'button', ...rest }: ButtonProps) {
  return (
    <button
      type={type}
      className={cx(
        'inline-flex shrink-0 items-center justify-center whitespace-nowrap font-semibold transition-colors duration-(--dur-fast) select-none',
        'disabled:pointer-events-none disabled:opacity-45',
        size === 'md' ? 'h-8 gap-2 rounded-md px-3 text-sm' : 'h-6.5 gap-1.5 rounded-sm px-2.5 text-xs',
        VARIANT[variant],
        className,
      )}
      {...rest}
    >
      {icon}
      {children}
      {kbd ? <Kbd keys={kbd} tone={variant === 'primary' || variant === 'danger-solid' ? 'on-accent' : 'default'} className="h-4.25 min-w-4.25 px-1" /> : null}
    </button>
  );
}
