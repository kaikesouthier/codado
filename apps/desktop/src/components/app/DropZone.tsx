import { Paperclip } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { addDroppedFiles, useSession } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { focusComposer } from '../composer/Composer';
import { HOME_COMPOSER } from '../composer/target';
import { currentActive, currentSplit, getActivePane, getMainView, setActivePane, type PaneId } from './route';
import { pushToast } from './toastStore';

function hasFiles(e: DragEvent): boolean {
  return !!e.dataTransfer && Array.from(e.dataTransfer.types).includes('Files');
}

interface DropTarget {
  key: string;
  sessionId: SessionId | null;
  pane: PaneId | 'home';
}

/**
 * Where a drop goes: in split view the pane under the pointer (`over`, the drag event's target; the
 * overlay has `pointer-events: none`), else the focused pane; Home's composer; nowhere (Settings).
 */
export function dropTarget(over?: EventTarget | null): DropTarget | null {
  const view = getMainView();
  if (view === 'settings') return null;
  if (view !== 'session') return { key: HOME_COMPOSER, sessionId: null, pane: 'home' };
  const split = currentSplit();
  let pane: PaneId = split && getActivePane() === 'split' ? 'split' : 'main';
  if (split) {
    const hovered = over instanceof Element ? over.closest('section[data-pane]')?.getAttribute('data-pane') : null;
    if (hovered === 'main' || hovered === 'split') pane = hovered;
  }
  const sid = pane === 'split' ? split : currentActive();
  return sid ? { key: sid, sessionId: sid, pane } : { key: HOME_COMPOSER, sessionId: null, pane: 'home' };
}

/**
 * Window-wide drag-and-drop (DESIGN.md §6.14): dragging files anywhere shows the drop zone
 * (`--z-dropzone`: canvas at 85 % opacity, no blur, 2 px dashed accent inset 12 px, "Drop to attach
 * to <session>"); dropping adds chips to the composer on screen (real paths in Electron).
 */
export function DropZone() {
  const [over, setOver] = useState<{ sessionId: SessionId | null } | null>(null);
  const depth = useRef(0);
  const session = useSession(over?.sessionId ?? null);

  useEffect(() => {
    const show = (t: DropTarget | null) => {
      if (t) setOver((o) => (o && o.sessionId === t.sessionId ? o : { sessionId: t.sessionId }));
    };
    const onEnter = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth.current++;
      show(dropTarget(e.target));
    };
    const onOver = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      const t = dropTarget(e.target);
      if (e.dataTransfer) e.dataTransfer.dropEffect = t ? 'copy' : 'none';
      // Split view: the label follows the pane under the pointer.
      show(t);
    };
    const onLeave = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      depth.current = Math.max(0, depth.current - 1);
      if (!depth.current) setOver(null);
    };
    const onDrop = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth.current = 0;
      setOver(null);
      const t = dropTarget(e.target);
      const files = e.dataTransfer?.files;
      if (!t || !files?.length) return;
      // Text dropped into a field stays text; only files become attachments.
      const added = addDroppedFiles(t.key, files, t.sessionId);
      if (added.length) {
        // The pane that got the chips becomes the active one, and its composer takes focus.
        if (t.pane !== 'home' && currentSplit()) setActivePane(t.pane);
        const pane = t.pane;
        requestAnimationFrame(() => focusComposer(pane));
      } else pushToast({ kind: 'info', title: 'Nothing to attach', body: 'Folders cannot be attached; drop files instead.', ttl: 3000 });
    };
    const reset = () => {
      depth.current = 0;
      setOver(null);
    };
    window.addEventListener('dragenter', onEnter);
    window.addEventListener('dragover', onOver);
    window.addEventListener('dragleave', onLeave);
    window.addEventListener('drop', onDrop);
    window.addEventListener('dragend', reset);
    window.addEventListener('blur', reset);
    return () => {
      window.removeEventListener('dragenter', onEnter);
      window.removeEventListener('dragover', onOver);
      window.removeEventListener('dragleave', onLeave);
      window.removeEventListener('drop', onDrop);
      window.removeEventListener('dragend', reset);
      window.removeEventListener('blur', reset);
    };
  }, []);

  if (!over) return null;
  const name = over.sessionId ? session?.title || 'this session' : 'the new session';
  return (
    <div className="ui-dropzone" role="status" aria-live="polite">
      <div className="relative flex flex-col items-center gap-3 text-center">
        <span className="grid size-12 place-items-center rounded-xl bg-accent-soft text-accent-text">
          <Paperclip size={22} strokeWidth={1.75} aria-hidden />
        </span>
        <span className="text-lg font-semibold text-fg">
          Drop to attach to <span className="text-accent-text">{name}</span>
        </span>
        <span className="text-sm text-fg-3">Images, code and text files · up to the daemon's size limit</span>
      </div>
    </div>
  );
}
