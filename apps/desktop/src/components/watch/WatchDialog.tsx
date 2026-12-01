import { useEffect, useId, useState } from 'react';
import { clearWatch, firstUserText, setWatch, useSession, useWatch } from '@/lib/api';
import { defaultWatchSettings } from '@/lib/protocol/schemas';
import type { SessionId, WatchSettings, WatchTrigger } from '@/lib/protocol/types';
import { Button, Modal, Segmented, Switch, cx } from '../common';
import { closeWatchDialog, useWatchDialog, watchCounters, watchSummary } from './watchModel';

const OBJECTIVE_MAX = 4000;

/** The Watch dialog of the session it was opened for (one per app; see `openWatchDialog`). */
export function WatchDialog() {
  const sid = useWatchDialog();
  return sid ? <WatchForm key={sid} sessionId={sid} /> : null;
}

interface Draft {
  objective: string;
  enabled: boolean;
  trigger: Exclude<WatchTrigger, 'unknown'>;
  interval: string;
  nudges: string;
  budget: string;
}

function draftFrom(sid: SessionId, settings: WatchSettings | null, objective: string | null): Draft {
  const s = settings ?? defaultWatchSettings();
  return {
    objective: objective ?? firstUserText(sid).slice(0, OBJECTIVE_MAX),
    enabled: settings ? s.enabled : true,
    trigger: s.trigger === 'interval' ? 'interval' : 'turn_end',
    interval: String(s.interval_minutes),
    nudges: String(s.max_nudges),
    budget: String(s.budget_usd),
  };
}

/** Integer in [min, max], or null. */
function int(v: string, min: number, max: number): number | null {
  const n = Number(v.trim());
  return Number.isInteger(n) && n >= min && n <= max ? n : null;
}

/**
 * Watch settings (DESIGN.md §6.24 dialog): the objective (prefilled from the first user message),
 * when to check, the nudge cap and the budget. Start / Save (or Ctrl+Enter, or Enter in a number
 * field) sends `set_watch`; Stop watching sends `clear_watch`. The daemon validates too; its message
 * shows inline.
 */
function WatchForm({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const watch = useWatch(sessionId);
  const [draft, setDraft] = useState<Draft>(() => draftFrom(sessionId, watch?.settings ?? null, watch?.objective ?? null));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ids = { objective: useId(), interval: useId(), nudges: useId(), budget: useId(), help: useId() };
  // The session went away (deleted elsewhere): nothing to watch.
  useEffect(() => {
    if (!session) closeWatchDialog();
  }, [session]);

  const interval = int(draft.interval, 1, 1440);
  const nudges = int(draft.nudges, 0, 100);
  const budgetNum = Number(draft.budget.trim());
  const budget = draft.budget.trim() !== '' && Number.isFinite(budgetNum) && budgetNum >= 0 && budgetNum <= 100 ? budgetNum : null;
  const objective = draft.objective.trim();
  const invalid = !objective ? 'Write the objective the session works toward.' : draft.trigger === 'interval' && interval === null ? 'Minutes: a whole number from 1 to 1440.' : nudges === null ? 'Nudge cap: a whole number from 0 to 100.' : budget === null ? 'Budget: an amount from $0 to $100.' : null;
  const set = (patch: Partial<Draft>) => setDraft((d) => ({ ...d, ...patch }));

  const save = async () => {
    if (invalid || busy) return;
    setBusy(true);
    setError(null);
    try {
      await setWatch(sessionId, objective, {
        enabled: draft.enabled,
        trigger: draft.trigger,
        ...(draft.trigger === 'interval' ? { interval_minutes: interval! } : {}),
        max_nudges: nudges!,
        budget_usd: budget!,
        // A judge model chosen before (over the protocol) is kept.
        model: watch?.settings.model ?? null,
      });
      closeWatchDialog();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const stop = async () => {
    setBusy(true);
    setError(null);
    try {
      await clearWatch(sessionId);
      closeWatchDialog();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      onOpenChange={(o) => !o && closeWatchDialog()}
      title={watch ? 'Watch settings' : 'Watch this session'}
      className="top-[14vh] left-1/2 w-120 max-w-[calc(100vw-32px)] -translate-x-1/2 pb-4"
    >
      <div
        className="flex flex-col gap-4 px-4 pt-1.5"
        onKeyDown={(e) => {
          // Enter in a number field saves (Ctrl+Enter in the objective, which takes line breaks).
          if (e.key === 'Enter' && (e.target as HTMLElement).tagName === 'INPUT') {
            e.preventDefault();
            void save();
          }
        }}
      >
        <p id={ids.help} className="m-0 text-xs leading-normal text-fg-3">
          A cheap model checks this session against the objective after it stops, and nudges it when it stalls or drifts. It tells you when the objective is met
          or the session needs you. It never approves permissions or runs tools.
        </p>
        {watch ? (
          <p className="m-0 rounded-md bg-sunken-2 px-2.5 py-2 text-xs text-fg-2" data-testid="watch-status">
            {watchSummary(watch)} <span className="tnum text-fg-3">{watchCounters(watch)}</span>
          </p>
        ) : null}
        <div className="flex flex-col gap-1.5">
          <label htmlFor={ids.objective} className="text-xs font-semibold text-fg-2">
            Objective
          </label>
          <textarea
            id={ids.objective}
            autoFocus
            rows={4}
            maxLength={OBJECTIVE_MAX}
            aria-describedby={ids.help}
            value={draft.objective}
            placeholder="What should this session get done?"
            onChange={(e) => set({ objective: e.target.value })}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                void save();
              }
            }}
            className="min-h-20 resize-y rounded-md border border-border bg-sunken px-2.5 py-2 text-sm leading-normal text-fg outline-none placeholder:text-fg-3 focus:outline-2 focus:outline-offset-2 focus:outline-focus"
          />
        </div>
        <div className="flex flex-col gap-1.5">
          <span className="text-xs font-semibold text-fg-2">Check</span>
          <div className="flex flex-wrap items-center gap-2">
            <Segmented<Draft['trigger']>
              label="When to check"
              value={draft.trigger}
              onChange={(trigger) => set({ trigger })}
              items={[
                { value: 'turn_end', label: 'After each turn' },
                { value: 'interval', label: 'While idle, every' },
              ]}
            />
            {draft.trigger === 'interval' ? (
              <span className="flex items-center gap-1.5 text-sm text-fg-2">
                <NumberBox id={ids.interval} label="Minutes between checks" value={draft.interval} onChange={(interval) => set({ interval })} width="w-16" />
                min
              </span>
            ) : null}
          </div>
        </div>
        <div className="flex flex-wrap gap-6">
          <div className="flex flex-col gap-1.5">
            <label htmlFor={ids.nudges} className="text-xs font-semibold text-fg-2">
              Nudge cap
            </label>
            <NumberBox id={ids.nudges} label="Nudge cap" value={draft.nudges} onChange={(nudges) => set({ nudges })} width="w-20" />
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={ids.budget} className="text-xs font-semibold text-fg-2">
              Budget for checks
            </label>
            <span className="flex items-center gap-1 text-sm text-fg-2">
              $
              <NumberBox id={ids.budget} label="Budget for checks in dollars" value={draft.budget} onChange={(b) => set({ budget: b })} width="w-20" step="0.05" />
            </span>
          </div>
          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-semibold text-fg-2">On</span>
            <span className="flex h-8 items-center">
              <Switch checked={draft.enabled} onChange={(enabled) => set({ enabled })} label="Watch on" />
            </span>
          </div>
        </div>
        {error || invalid ? (
          <p role={error ? 'alert' : undefined} className={cx('m-0 text-xs', error ? 'text-danger' : 'text-fg-3')}>
            {error ?? invalid}
          </p>
        ) : null}
        <div className="flex items-center gap-2 pt-1">
          {watch ? (
            <Button variant="ghost" className="text-danger" disabled={busy} onClick={() => void stop()}>
              Stop watching
            </Button>
          ) : null}
          <span className="flex-1" />
          <Button variant="ghost" onClick={closeWatchDialog}>
            Cancel
          </Button>
          <Button variant="primary" disabled={!!invalid || busy} onClick={() => void save()}>
            {watch ? 'Save' : 'Start watching'}
          </Button>
        </div>
      </div>
    </Modal>
  );
}

function NumberBox({ id, label, value, onChange, width, step = '1' }: { id: string; label: string; value: string; onChange(v: string): void; width: string; step?: string }) {
  return (
    <input
      id={id}
      aria-label={label}
      type="number"
      inputMode="decimal"
      step={step}
      min="0"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      className={cx('tnum h-8 rounded-md border border-border bg-sunken px-2 text-sm text-fg outline-none focus:outline-2 focus:outline-offset-2 focus:outline-focus', width)}
    />
  );
}
