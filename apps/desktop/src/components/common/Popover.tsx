import { Popover as RP } from 'radix-ui';
import type { ReactElement, ReactNode } from 'react';
import { cx } from './cx';

export interface PopoverProps {
  trigger: ReactElement;
  children: ReactNode;
  open?: boolean;
  onOpenChange?(open: boolean): void;
  side?: 'top' | 'bottom' | 'left' | 'right';
  align?: 'start' | 'center' | 'end';
  className?: string;
}

/** Anchored popover (Radix) with the app's raised styling. */
export function Popover({ trigger, children, open, onOpenChange, side = 'bottom', align = 'start', className }: PopoverProps) {
  return (
    <RP.Root open={open} onOpenChange={onOpenChange}>
      <RP.Trigger asChild>{trigger}</RP.Trigger>
      <RP.Portal>
        <RP.Content side={side} align={align} sideOffset={6} className={cx('z-(--z-menu) animate-fade-in rounded-xl border border-border bg-raised shadow-pop outline-none', className)}>
          {children}
        </RP.Content>
      </RP.Portal>
    </RP.Root>
  );
}
