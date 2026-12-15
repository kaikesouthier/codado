import { Check } from 'lucide-react';
import { DropdownMenu } from 'radix-ui';
import { useCallback, type ReactElement, type ReactNode } from 'react';
import { cx } from './cx';
import { Kbd } from './Kbd';

export interface MenuItem {
  label: ReactNode;
  icon?: ReactNode;
  shortcut?: string;
  destructive?: boolean;
  disabled?: boolean;
  /** One-line meaning under the label (permission modes). */
  description?: ReactNode;
  /** Shows a check on the right (current choice). */
  checked?: boolean;
  /** With `checked`: an on/off setting of its own (`menuitemcheckbox`), not one of a set of choices. */
  toggle?: boolean;
  onSelect(): void;
}

export interface MenuProps {
  /** `trigger` must accept a ref. */
  trigger: ReactElement;
  items: ReadonlyArray<MenuItem | 'separator' | { heading: string }>;
  align?: 'start' | 'center' | 'end';
  side?: 'top' | 'bottom' | 'left' | 'right';
  /** Controlled open state (optional). */
  open?: boolean;
  onOpenChange?(open: boolean): void;
  className?: string;
  /** Accessible label of the menu. */
  label?: string;
}

/**
 * Dropdown menu (Radix) with the app's popover styling: radius 14, --shadow-pop. Items with a
 * boolean `checked` are a single choice (`menuitemradio` + `aria-checked`), and opening the menu
 * puts focus on the current choice instead of the first item (Ctrl Shift M → ↑↓ from "Ask writes").
 */
export function Menu({ trigger, items, align = 'start', side = 'bottom', open, onOpenChange, className, label }: MenuProps) {
  const focusChecked = useCallback((el: HTMLDivElement | null) => {
    if (!el) return;
    requestAnimationFrame(() => el.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]')?.focus({ preventScroll: true }));
  }, []);
  return (
    <DropdownMenu.Root open={open} onOpenChange={onOpenChange} modal={false}>
      <DropdownMenu.Trigger asChild>{trigger}</DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          ref={focusChecked}
          aria-label={label}
          align={align}
          side={side}
          sideOffset={6}
          collisionPadding={8}
          className={cx('z-(--z-menu) min-w-48 animate-fade-in rounded-xl border border-border bg-raised p-1 shadow-pop', className)}
        >
          {items.map((it, i) => {
            if (it === 'separator') return <DropdownMenu.Separator key={i} className="mx-1 my-1 h-px bg-border-subtle" />;
            if ('heading' in it)
              return (
                <DropdownMenu.Label key={i} className="px-2 pt-1.5 pb-1 text-2xs font-semibold tracking-[.04em] text-fg-3 uppercase">
                  {it.heading}
                </DropdownMenu.Label>
              );
            return (
              <DropdownMenu.Item
                key={i}
                // Never pass role={undefined}: it would override Radix's role="menuitem".
                role={typeof it.checked === 'boolean' ? (it.toggle ? 'menuitemcheckbox' : 'menuitemradio') : 'menuitem'}
                aria-checked={typeof it.checked === 'boolean' ? it.checked : undefined}
                disabled={it.disabled}
                onSelect={it.onSelect}
                className={cx(
                  'flex min-h-8 items-center gap-2.5 rounded-md px-2 text-sm outline-none select-none data-disabled:opacity-45 data-highlighted:bg-hover',
                  it.description ? 'py-1.5' : '',
                  it.destructive ? 'text-danger' : 'text-fg',
                )}
              >
                {/* Centered on a one-line item; level with the label's line when a description follows. */}
                {it.icon ? <span className={cx('flex shrink-0', it.description ? 'self-start pt-[3px]' : 'self-center', it.destructive ? 'text-danger' : 'text-fg-3')}>{it.icon}</span> : null}
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="flex items-center gap-2">{it.label}</span>
                  {it.description ? <span className="text-xs text-fg-3">{it.description}</span> : null}
                </span>
                {it.shortcut ? <Kbd keys={it.shortcut} /> : null}
                {it.checked ? <Check size={14} strokeWidth={2} className="shrink-0 text-accent-text" aria-hidden /> : null}
              </DropdownMenu.Item>
            );
          })}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}
