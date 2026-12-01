import { Eye } from 'lucide-react';
import { useFeature, useWatch } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { Button, Tag } from '../common';
import { openWatchDialog, watchCounters, watchPill, watchSummary, watchTriggerLabel } from '../watch/watchModel';
import { InspectorSection } from './Inspector';

/**
 * Watchguard in the inspector Overview: off → one line and "Watch…"; on → the state, the
 * objective, when it checks, the last verdict, the counters and "Edit". Hidden when the daemon has
 * no watchguard.
 */
export function WatchSection({ sessionId }: { sessionId: SessionId }) {
  const supported = useFeature('set_watch');
  const watch = useWatch(sessionId);
  if (supported === false) return null;
  const pill = watchPill(watch);
  return (
    <InspectorSection
      icon={<Eye size={14} strokeWidth={1.75} />}
      title="Watch"
      count={pill ? <Tag tone={pill.tone}>{pill.label}</Tag> : watch?.state === 'off' ? <Tag tone="outline">Off</Tag> : undefined}
    >
      {watch ? (
        <div className="flex flex-col gap-2 text-sm">
          <p className="m-0 line-clamp-4 break-words text-fg" title={watch.objective}>
            {watch.objective}
          </p>
          <p className="m-0 text-xs text-fg-2">{watchSummary(watch)}</p>
          {watch.last_error ? <p className="m-0 text-xs break-words text-warn">{watch.last_error}</p> : null}
          <p className="tnum m-0 text-xs text-fg-3">
            {watchTriggerLabel(watch)} · {watchCounters(watch)}
          </p>
          <div>
            <Button size="sm" onClick={() => openWatchDialog(sessionId)}>
              Edit watch
            </Button>
          </div>
        </div>
      ) : (
        <div className="flex flex-col items-start gap-2">
          <p className="m-0 text-xs text-fg-3">Keep this session working toward an objective: checks after it stops, nudges when it stalls, tells you when it is done.</p>
          <Button size="sm" onClick={() => openWatchDialog(sessionId)}>
            Watch…
          </Button>
        </div>
      )}
    </InspectorSection>
  );
}
