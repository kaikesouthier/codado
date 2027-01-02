import { Dialog } from 'radix-ui';
import { useRef, type CSSProperties, type ReactNode } from 'react';
import { cx } from './cx';

export interface ModalProps {
  open: boolean;
  onOpenChange(open: boolean): void;
  /** Accessible title (visually hidden when `hideTitle`). */
  title: string;
  hideTitle?: boolean;
  children: ReactNode;
  className?: string;
  style?: CSSProperties;
  /** Strong scrim (lightbox). */
  strongScrim?: boolean;
  /** Focus management on open (e.g. focus the search input yourself and `preventDefault`). */
  onOpenAutoFocus?(e: Event): void;
  /**
   * Runs first when the dialog closes; `preventDefault()` to handle focus yourself. Otherwise the
   * Modal returns focus (Radix alone would not: with no `Dialog.Trigger` it drops focus on <body>).
   */
  onCloseAutoFocus?(e: Event): void;
  /** Where focus goes back on close (default: the element focused when the dialog opened). */
  returnFocus?: HTMLElement | null | (() => HTMLElement | null);
  onKeyDown?(e: React.KeyboardEvent<HTMLDivElement>): void;
}

/** The composer on screen (the active pane's, else the first one): the fallback focus target. */
function composerOnScreen(): HTMLElement | null {
  return (
    document.querySelector<HTMLElement>('section[data-active-pane] [data-focus-zone$="-composer"] textarea') ??
    document.querySelector<HTMLElement>('[data-focus-zone$="-composer"] textarea')
  );
}

/**
 * Modal on a scrim (no blur): palette, model picker, lightbox, confirm dialogs.
 *
 * Focus return: the element focused when the dialog opened is recorded DURING RENDER (an
 * `autoFocus` button inside the dialog takes focus in the commit phase, before any effect). On
 * close, focus goes back to it only when focus was lost (still on <body>): an action that moved
 * focus on purpose (a palette session pick focuses that composer) wins. When that element is gone
 * (a deleted sidebar row, a closed menu), the composer on screen gets focus.
 */
export function Modal({ open, onOpenChange, title, hideTitle, children, className, style, strongScrim, onOpenAutoFocus, onCloseAutoFocus, returnFocus, onKeyDown }: ModalProps) {
  const restoreRef = useRef<HTMLElement | null>(null);
  const wasOpen = useRef(false);
  if (open && !wasOpen.current && typeof document !== 'undefined') {
    const a = document.activeElement;
    restoreRef.current = a instanceof HTMLElement && a !== document.body ? a : null;
  }
  wasOpen.current = open;

  const onClose = (e: Event) => {
    onCloseAutoFocus?.(e);
    if (e.defaultPrevented) return; // the caller handled it
    e.preventDefault();
    const a = document.activeElement;
    // Only repair a LOST focus: something may already have moved it on purpose.
    if (a && a !== document.body && a.isConnected) return;
    const r = (typeof returnFocus === 'function' ? returnFocus() : returnFocus) ?? restoreRef.current;
    restoreRef.current = null;
    if (r?.isConnected && !r.closest('[role="dialog"]')) r.focus({ preventScroll: true });
    else composerOnScreen()?.focus({ preventScroll: true });
  };

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className={cx('fixed inset-0 z-(--z-scrim) animate-fade-in', strongScrim ? 'bg-scrim-strong' : 'bg-scrim')} />
        <Dialog.Content
          data-modal=""
          aria-describedby={undefined}
          onOpenAutoFocus={onOpenAutoFocus}
          onCloseAutoFocus={onClose}
          onKeyDown={onKeyDown}
          // Radix hears Esc before anything inside: a field that cancels something of its own says so.
          onEscapeKeyDown={(e) => {
            if (e.target instanceof Element && e.target.closest('[data-own-escape]')) e.preventDefault();
          }}
          style={style}
          className={cx('fixed z-(--z-modal) animate-fade-in rounded-xl border border-border bg-raised shadow-pop outline-none', className)}
        >
          <Dialog.Title className={hideTitle ? 'sr-only' : 'px-4 pt-4 text-md font-semibold text-fg'}>{title}</Dialog.Title>
          {children}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
