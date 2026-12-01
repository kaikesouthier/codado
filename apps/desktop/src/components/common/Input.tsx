import type { ComponentProps, ReactNode } from 'react';
import { cx } from './cx';

export interface InputProps extends ComponentProps<'input'> {
  /** Leading icon in text-3. */
  icon?: ReactNode;
  /** Class for the outer box (the input itself is unstyled). */
  boxClassName?: string;
}

/** 32 px input on --bg-sunken with a 2 px focus ring (DESIGN.md §5). */
export function Input({ icon, boxClassName, className, ...rest }: InputProps) {
  return (
    <label
      className={cx(
        'flex h-8 items-center gap-2 rounded-md border border-border bg-sunken px-2.5 text-sm text-fg focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-focus',
        boxClassName,
      )}
    >
      {icon ? <span className="text-fg-3">{icon}</span> : null}
      <input className={cx('min-w-0 flex-1 bg-transparent outline-none placeholder:text-fg-3', className)} {...rest} />
    </label>
  );
}
