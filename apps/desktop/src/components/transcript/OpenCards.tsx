import { Globe, Palette, SquareTerminal } from 'lucide-react';
import { memo, type ReactNode } from 'react';
import { getMessage, useActivity, useAttachmentUrl, useStoreValue } from '@/lib/api';
import type { AttachmentMeta, Message, MessageId, SessionId } from '@/lib/protocol/types';
import { browserUrl, urlHost } from '@/lib/tools';
import { toggleBrowserPane, useBrowserPaneOpen } from '../browser/paneState';
import { designsOf, openDesign, toggleCanvasPane, useCanvasPaneOpen, type Design } from '../canvas/canvasState';
import { toggleTerminalPanel } from '../terminal/terminalState';
import { useTranscript } from './context';

/** Cards for designs under one answer; the pane's menu has the rest. */
const MAX_DESIGNS = 3;

export interface Openable {
  designs: Design[];
  /** The agent used the browser: the last page's host, or '' when it was not told. */
  browser: string | null;
  terminal: boolean;
}

/** What the messages of a turn left to look at. Pure. */
export function openables(msgs: readonly Message[], cwd?: string): Openable {
  let browser: string | null = null;
  let terminal = false;
  for (const m of msgs) {
    for (const p of m.parts) {
      if (p.type !== 'tool_call' || p.state !== 'completed') continue;
      if (p.name === 'browser') {
        const url = browserUrl(p);
        browser = url ? urlHost(url) : (browser ?? '');
      } else if (p.name === 'terminal') terminal = true;
    }
  }
  return { designs: designsOf(msgs, cwd), browser, terminal };
}

/**
 * Under a finished answer: what the agent made or used, each a click away. The designs (with their
 * last picture), the browser, the terminal. Nothing when there is nothing to open.
 */
export const OpenCards = memo(function OpenCards({ sessionId, mids }: { sessionId: SessionId; mids: readonly MessageId[] }) {
  const { cwd } = useTranscript();
  const o = useStoreValue(
    mids.map((id) => `m:${id}` as const),
    () => openables(mids.map((id) => getMessage(sessionId, id)).filter((m): m is Message => !!m), cwd),
    [sessionId, mids, cwd],
  );
  if (!o.designs.length && o.browser === null && !o.terminal) return null;
  return (
    <div className="tx-opens" role="group" aria-label="Open what the agent made or used">
      {o.designs.slice(0, MAX_DESIGNS).map((d) => {
        const name = d.path.replace(/^https?:\/\//i, '').split(/[\\/]/).filter(Boolean).pop() ?? d.path;
        const look = d.looks[d.looks.length - 1];
        return <Card key={d.path} title={name} hint="Open in the canvas" picture={look?.shots[0]?.image} icon={<Palette size={16} strokeWidth={1.75} />} onClick={() => openDesign(sessionId, d.path)} />;
      })}
      {o.browser !== null ? <Card title={o.browser || 'Browser'} hint="Open the browser" icon={<Globe size={16} strokeWidth={1.75} />} onClick={() => toggleBrowserPane(true)} /> : null}
      {o.terminal ? <Card title="Terminal" hint="Open the terminal" icon={<SquareTerminal size={16} strokeWidth={1.75} />} onClick={() => toggleTerminalPanel(sessionId, true)} /> : null}
    </div>
  );
});

function Card({ title, hint, icon, picture, onClick }: { title: string; hint: string; icon: ReactNode; picture?: AttachmentMeta; onClick: () => void }) {
  return (
    <button type="button" className="tx-open" aria-label={`${hint}: ${title}`} title={title} onClick={onClick}>
      <span className="tx-open-pic" aria-hidden>
        {picture ? <Picture image={picture} icon={icon} /> : icon}
      </span>
      <span className="tx-open-text">
        <span className="tx-open-title">{title}</span>
        <span className="tx-open-hint">{hint}</span>
      </span>
    </button>
  );
}

function Picture({ image, icon }: { image: AttachmentMeta; icon: ReactNode }) {
  const url = useAttachmentUrl(image);
  return url ? <img src={url} alt="" decoding="async" draggable={false} /> : icon;
}

/** While the agent is at a design or in the browser and its pane is closed: a way to watch. */
export function useWatchable(sessionId: SessionId): { label: string; open: () => void } | null {
  const activity = useActivity(sessionId);
  const canvas = useCanvasPaneOpen();
  const browser = useBrowserPaneOpen();
  const tool = activity?.kind === 'tool' ? activity.tool : null;
  if (tool === 'canvas' && !canvas) return { label: 'Watch in the canvas', open: () => toggleCanvasPane(true) };
  if (tool === 'browser' && !browser) return { label: 'Watch the browser', open: () => toggleBrowserPane(true) };
  return null;
}
