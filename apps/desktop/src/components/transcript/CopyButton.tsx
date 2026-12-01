import { Check, Copy } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { cx } from '../common';

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** "Copy" ghost button (26 px) that confirms with a check for 1.5 s. Text is resolved lazily. */
export function CopyButton({
  text,
  label = 'Copy',
  iconOnly = false,
  className,
  children,
}: {
  text: string | (() => string);
  label?: string;
  iconOnly?: boolean;
  className?: string;
  children?: ReactNode;
}) {
  const [done, setDone] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const onClick = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (await copyText(typeof text === 'function' ? text() : text)) {
      setDone(true);
      clearTimeout(timer.current);
      timer.current = setTimeout(() => setDone(false), 1500);
    }
  };
  const Icon = done ? Check : Copy;
  return (
    <button
      type="button"
      aria-label={iconOnly ? (done ? 'Copied' : label) : undefined}
      title={iconOnly ? label : undefined}
      onClick={onClick}
      className={cx(iconOnly ? 'tx-icon-btn' : 'tx-ghost-btn', done && 'is-done', className)}
    >
      <Icon size={iconOnly ? 14 : 13} strokeWidth={1.75} aria-hidden />
      {iconOnly ? null : done ? 'Copied' : (children ?? 'Copy')}
    </button>
  );
}
