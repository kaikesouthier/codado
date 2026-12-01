import type { ReactNode } from 'react';
import { Button } from './Button';
import { Modal } from './Modal';

export interface ConfirmDialogProps {
  open: boolean;
  onOpenChange(open: boolean): void;
  title: string;
  body: ReactNode;
  confirmLabel: string;
  cancelLabel?: string;
  destructive?: boolean;
  onConfirm(): void;
}

/** Confirm dialog; the destructive button goes last with --danger-solid (DESIGN.md §6.24). */
export function ConfirmDialog({ open, onOpenChange, title, body, confirmLabel, cancelLabel = 'Cancel', destructive, onConfirm }: ConfirmDialogProps) {
  return (
    <Modal open={open} onOpenChange={onOpenChange} title={title} className="top-[28vh] left-1/2 w-100 max-w-[calc(100vw-32px)] -translate-x-1/2 pb-4">
      <div className="px-4 pt-1.5 text-sm text-fg-2">{body}</div>
      <div className="flex justify-end gap-2 px-4 pt-5">
        <Button variant="ghost" onClick={() => onOpenChange(false)} autoFocus={destructive}>
          {cancelLabel}
        </Button>
        <Button
          variant={destructive ? 'danger-solid' : 'primary'}
          autoFocus={!destructive}
          onClick={() => {
            onConfirm();
            onOpenChange(false);
          }}
        >
          {confirmLabel}
        </Button>
      </div>
    </Modal>
  );
}
