import { Reply } from 'lucide-react';
import { Markdown } from './Markdown';

/**
 * The short answer codado gave at once to a message sent while it was working (docs/QUICK_REPLY.md):
 * on codado's side, under the message, quieter than the answer of the turn.
 */
export function QuickReply({ text }: { text: string }) {
  return (
    <div className="tx-quick" role="note" aria-label="Quick reply">
      <span className="tx-quick-label">
        <Reply size={12} strokeWidth={1.75} aria-hidden />
        Quick reply
      </span>
      <Markdown text={text} tone="muted" className="selectable" />
    </div>
  );
}
