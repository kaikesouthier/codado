import { Tooltip as RT } from 'radix-ui';
import type { ReactElement, ReactNode } from 'react';
import { cx } from './cx';
import { Kbd } from './Kbd';

/** Wrap the app once (App.tsx). 500 ms delay per DESIGN.md §5. */
export function TooltipProvider({ children }: { children: ReactNode }) {
  return (
    <RT.Provider delayDuration={500} skipDelayDuration={200}>
      {children}
    </RT.Provider>
  );
}

export interface TooltipProps {
  content: ReactNode;
  /** Shortcut chip shown after the text ("Ctrl K"). */
  shortcut?: string;
  side?: 'top' | 'bottom' | 'left' | 'right';
  align?: 'start' | 'center' | 'end';
  children: ReactElement;
  /** Open delay override (context pill: 300 ms). */
  delay?: number;
  /** Render nothing extra (e.g. the title is not truncated). */
  disabled?: boolean;
  /** Rich card styling (context tooltip): padding 12, radius lg, no flex row. */
  card?: boolean;
  className?: string;
}

/** Raised 12 px tooltip with the shortcut. The child must accept a ref (DOM element). */
export function Tooltip({ content, shortcut, side = 'bottom', align = 'center', children, delay, disabled, card, className }: TooltipProps) {
  if (disabled) return children;
  return (
    <RT.Root delayDuration={delay}>
      <RT.Trigger asChild>{children}</RT.Trigger>
      <RT.Portal>
        <RT.Content
          side={side}
          align={align}
          sideOffset={6}
          collisionPadding={8}
          className={cx(
            'z-(--z-tooltip) animate-fade-in border bg-raised text-xs shadow-pop',
            card ? 'rounded-lg border-border p-3 text-fg-3' : 'flex max-w-80 items-center gap-2 rounded-md border-border-subtle px-2 py-1 text-fg',
            className,
          )}
        >
          {content}
          {shortcut ? <Kbd keys={shortcut.replace(/ /g, '+')} /> : null}
        </RT.Content>
      </RT.Portal>
    </RT.Root>
  );
}
