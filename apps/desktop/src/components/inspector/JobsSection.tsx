import { Activity, CircleCheck, CircleStop, CircleX } from 'lucide-react';
import { useState } from 'react';
import { killJob, useFeature, useJobs, useNow } from '@/lib/api';
import { formatDuration, formatElapsed, formatRelativeTime } from '@/lib/format';
import type { Job, SessionId } from '@/lib/protocol/types';
import { IconButton, Spinner } from '../common';
import { pushToast } from '../app/toastStore';
import { InspectorEmpty, InspectorSection } from './Inspector';

/** "Running 1h 12m", "Exited 0 · 4m 12s · 2h", "Killed · 3m". */
export function jobLine(j: Job, now: number): string {
  if (j.status === 'running') return `Running ${formatElapsed(Math.max(0, now - j.started_at))}${j.pid ? ` · pid ${j.pid}` : ''}`;
  const ran = j.ended_at ? formatDuration(j.ended_at - j.started_at) : null;
  const ago = j.ended_at ? formatRelativeTime(j.ended_at, now) : null;
  return [j.exit_code === null ? 'Exited' : `Exited ${j.exit_code}`, ran, ago].filter(Boolean).join(' · ');
}

/**
 * Stop (DESIGN.md §6.16) through `kill_job`: the user's own action, so no permission prompt. Hidden
 * when the daemon lacks the command; the row turns into "Exited" when `job_exited` arrives.
 */
function StopJob({ j }: { j: Job }) {
  const supported = useFeature('kill_job');
  const [busy, setBusy] = useState(false);
  if (supported === false || j.status !== 'running') return null;
  return (
    <IconButton
      label={`Stop job ${j.command}`}
      size={24}
      disabled={busy}
      className="-my-0.5"
      onClick={() => {
        setBusy(true);
        void killJob(j.job_id)
          .then((after) => {
            if (after?.status === 'running') pushToast({ kind: 'info', title: 'Still stopping the job', body: 'It did not exit within 5 s; it will show as exited when it does.', ttl: 4000 });
          })
          .catch((e) => pushToast({ kind: 'error', title: "Couldn't stop the job", body: e instanceof Error ? e.message : String(e), ttl: 5000 }))
          .finally(() => setBusy(false));
      }}
    >
      {busy ? <Spinner size={12} decorative /> : <CircleStop size={14} strokeWidth={1.75} />}
    </IconButton>
  );
}

function JobRow({ j, now }: { j: Job; now: number }) {
  const failed = j.status === 'exited' && j.exit_code !== 0 && j.exit_code !== null;
  return (
    <div className="tnum grid grid-cols-[16px_minmax(0,1fr)_auto] items-start gap-2 text-xs text-fg-3">
      <span className="flex h-4.5 items-center">
        {j.status === 'running' ? (
          <Spinner size={12} label="Running" />
        ) : failed ? (
          <CircleX size={13} strokeWidth={1.75} className="text-danger" aria-label="Failed" />
        ) : (
          <CircleCheck size={13} strokeWidth={1.75} className="text-fg-3" aria-label="Exited" />
        )}
      </span>
      <span className="min-w-0">
        <code className="mb-0.5 block truncate text-code-sm leading-4.5 text-fg" title={j.command}>
          {j.command}
        </code>
        <span className={failed ? 'text-danger' : undefined}>{jobLine(j, now)}</span>
      </span>
      <StopJob j={j} />
    </div>
  );
}

/** Background jobs (DESIGN.md §6.16): spinner · command (mono) · "Running 1h 12m" · Stop. */
export function JobsSection({ sessionId }: { sessionId: SessionId }) {
  const jobs = useJobs(sessionId);
  const running = jobs.filter((j) => j.status === 'running');
  const now = useNow(running.length ? 1_000 : 60_000);
  if (!running.length) return null;
  return (
    <InspectorSection icon={<Activity size={14} strokeWidth={1.75} />} title="Background jobs" count={running.length}>
      <div className="flex flex-col gap-2.5">
        {running.map((j) => (
          <JobRow key={j.job_id} j={j} now={now} />
        ))}
      </div>
    </InspectorSection>
  );
}

/** Jobs tab: every job of the session, running first, newest first. */
export function JobsTab({ sessionId }: { sessionId: SessionId }) {
  const jobs = useJobs(sessionId);
  const anyRunning = jobs.some((j) => j.status === 'running');
  const now = useNow(anyRunning ? 1_000 : 15_000);
  if (!jobs.length) return <InspectorEmpty>No background jobs in this session.</InspectorEmpty>;
  const sorted = [...jobs].sort((a, b) => Number(b.status === 'running') - Number(a.status === 'running') || b.started_at - a.started_at);
  return (
    <div className="flex flex-col gap-3">
      {sorted.map((j) => (
        <JobRow key={j.job_id} j={j} now={now} />
      ))}
    </div>
  );
}
