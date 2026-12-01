import { Folder, Server } from 'lucide-react';
import { HoverCard } from 'radix-ui';
import { useRef, useState, type ReactElement } from 'react';
import { useModel, useModels, type Line2, type SessionRowModel } from '@/lib/api';
import { baseName, formatCost, modelLabel, sshHost } from '@/lib/format';
import { StatusGlyph, cx } from '../common';
import { SshChip } from '../header/Header';

/** Line 2 text: "Shell · <mono>cargo bench</mono> · 6m 12s", toned (DESIGN.md §6.2). */
export function Line2Text({ line, className }: { line: Line2; className?: string }) {
  return (
    <span className={cx(line.tone === 'warn' ? 'text-warn' : line.tone === 'danger' ? 'text-danger' : 'text-fg-3', className)}>
      {line.text}
      {line.code ? <code className="text-[11px]">{line.code}</code> : null}
      {line.suffix}
    </span>
  );
}

/**
 * Hover peek card (280 px) for truncated rows and rail tiles: project + SSH chip, glyph + title,
 * line 2, model · context % · cost (DESIGN.md §6.4).
 */
export function SessionPeek({ row }: { row: SessionRowModel }) {
  const s = row.session;
  const models = useModels();
  const model = useModel(s.model);
  const host = sshHost(s.cwd);
  const ctx = model?.context_window ? Math.round((s.usage.last_context_tokens / model.context_window) * 100) : null;
  return (
    <div className="tnum flex w-70 flex-col gap-0.75 text-xs text-fg-3">
      <div className="flex items-center gap-1.5 text-2xs">
        {host ? <Server size={12} strokeWidth={2} aria-hidden /> : <Folder size={12} strokeWidth={2} aria-hidden />}
        <span className="truncate">{baseName(s.cwd)}</span>
        {host ? <SshChip host={host} /> : null}
      </div>
      <div className="flex items-center gap-1.5 text-sm font-semibold text-fg">
        <StatusGlyph kind={row.glyph} showIdle size={14} />
        <span className="min-w-0 truncate">{s.title || 'Untitled'}</span>
      </div>
      {row.line2 ? <Line2Text line={row.line2} className="truncate" /> : null}
      <div className="truncate">
        {[modelLabel(models, s.model), ctx != null ? `${ctx}% context` : null, formatCost(s.usage.cost_usd)].filter(Boolean).join(' · ')}
      </div>
    </div>
  );
}

/**
 * Whether the trigger is really hovered or keyboard-focused when an open timer fires. A click on a
 * row starts two open timers in Radix (pointerenter and focus); opening the session moves focus to
 * the composer, and that blur clears only the second one. If the pointer left within 500 ms, the
 * first timer then opened the peek with nothing left to close it: it stayed over the transcript.
 */
function triggerLive(el: Element | null): boolean {
  if (!el) return false;
  try {
    return el.matches(':hover') || el.matches(':focus-visible');
  } catch {
    return true; // an engine without these selectors: keep the old behaviour
  }
}

/**
 * Hover card wrapper (500 ms) placing the peek to the right of its trigger. `canOpen` decides at
 * open time (e.g. only when the row title is truncated); the trigger is never remounted.
 */
export function PeekCard({ row, children, canOpen }: { row: SessionRowModel; children: ReactElement; canOpen?: () => boolean }) {
  const [open, setOpen] = useState(false);
  // Typed as Radix's default <a>; the rail passes a button (asChild), which is fine at run time.
  const triggerRef = useRef<HTMLAnchorElement>(null);
  return (
    <HoverCard.Root openDelay={500} closeDelay={80} open={open} onOpenChange={(o) => setOpen(o && triggerLive(triggerRef.current) && (canOpen ? canOpen() : true))}>
      <HoverCard.Trigger asChild ref={triggerRef}>
        {children}
      </HoverCard.Trigger>
      <HoverCard.Portal>
        <HoverCard.Content
          side="right"
          align="start"
          sideOffset={10}
          collisionPadding={8}
          className="z-(--z-tooltip) animate-fade-in rounded-lg border border-border bg-raised px-3 py-2.5 shadow-pop"
        >
          <SessionPeek row={row} />
        </HoverCard.Content>
      </HoverCard.Portal>
    </HoverCard.Root>
  );
}
