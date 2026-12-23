import { Search, Star } from 'lucide-react';
import { useEffect, useRef, type ReactNode } from 'react';
import { ProviderTile, cx } from '../common';
import { providerHealth, type PickerProvider } from './catalog';
import { MINE, RESULTS } from './views';

function Entry({ on, onClick, icon, label, detail, tone, faded }: { on: boolean; onClick(): void; icon: ReactNode; label: string; detail: string | number | null; tone?: 'warn' | 'danger'; faded?: boolean }) {
  const ref = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (on) ref.current?.scrollIntoView({ block: 'nearest' });
  }, [on]);
  return (
    <button
      ref={ref}
      type="button"
      aria-pressed={on}
      onClick={onClick}
      className={cx(
        'flex min-h-9 w-full items-center gap-2.5 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors duration-(--dur-fast)',
        on ? 'bg-accent-soft font-semibold text-accent-text' : 'font-medium text-fg-2 hover:bg-hover hover:text-fg',
        faded && !on && 'text-fg-3',
      )}
    >
      <span className="grid size-4 shrink-0 place-items-center">{icon}</span>
      <span className="min-w-0 flex-1">
        <span className="block truncate">{label}</span>
        {tone ? <span className={cx('block truncate text-2xs font-medium', tone === 'warn' ? 'text-warn' : 'text-danger')}>{detail}</span> : null}
      </span>
      {!tone && detail !== null ? <span className="tnum shrink-0 text-xs font-medium text-fg-3">{detail}</span> : null}
    </button>
  );
}

function Heading({ children }: { children: ReactNode }) {
  return <div className="px-2.5 pt-4 pb-1.5 text-2xs font-medium text-fg-3">{children}</div>;
}

/**
 * The picker's left list (DESIGN.md §6.15): "Your models" (while searching: "All providers"), then
 * providers that are ready with their model counts, then those that need attention with the reason.
 * During a search the counts are matches, and an entry narrows the results to that provider.
 */
export function ProviderRail({
  view,
  mineCount,
  results,
  matches,
  ready,
  attention,
  now,
  onOpen,
}: {
  view: string;
  mineCount: number;
  /** Search results over every provider; null when not searching. */
  results: number | null;
  matches: ReadonlyMap<string, number> | null;
  ready: readonly PickerProvider[];
  attention: readonly PickerProvider[];
  now: number;
  onOpen(id: string): void;
}) {
  const count = (g: PickerProvider) => (matches ? (matches.get(g.provider) ?? 0) : g.models.length);
  return (
    <div role="group" aria-label="Providers" className="w-52 shrink-0 overflow-y-auto border-r border-border-subtle bg-sunken px-2.5 py-3">
      {results !== null ? (
        <Entry on={view === RESULTS} onClick={() => onOpen(RESULTS)} icon={<Search size={14} strokeWidth={1.75} aria-hidden />} label="All providers" detail={results} />
      ) : (
        <Entry on={view === MINE} onClick={() => onOpen(MINE)} icon={<Star size={14} strokeWidth={1.75} aria-hidden />} label="Your models" detail={mineCount} />
      )}
      {ready.length ? <Heading>Ready</Heading> : null}
      {ready.map((g) => (
        <Entry key={g.provider} on={view === g.provider} onClick={() => onOpen(g.provider)} icon={<ProviderTile provider={g.provider} />} label={g.label} detail={count(g)} faded={matches !== null && !count(g)} />
      ))}
      {attention.length ? <Heading>Needs attention</Heading> : null}
      {attention.map((g) => {
        const h = providerHealth(g.status, now);
        const word = h.short === 'no key' ? 'No key' : h.short.charAt(0).toUpperCase() + h.short.slice(1);
        return (
          <Entry key={g.provider} on={view === g.provider} onClick={() => onOpen(g.provider)} icon={<ProviderTile provider={g.provider} />} label={g.label} detail={word} tone={h.tone === 'danger' ? 'danger' : 'warn'} faded={matches !== null && !count(g)} />
        );
      })}
    </div>
  );
}
