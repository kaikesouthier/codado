import { Server } from 'lucide-react';
import type { ReactNode } from 'react';
import { useActiveSessionId, useConnection, useNow, useProviders, useSessionCounts, useSession, useUsageSummary } from '@/lib/api';
import { formatCost, hasEstimatedCost, providerTile, sshHost } from '@/lib/format';
import type { ProviderStatus } from '@/lib/protocol/types';
import { setUiValue } from '@/lib/uiState';
import { useUpdateState } from '@/lib/updates';
import { Tooltip, cx } from '../common';
import { jumpToNextError, jumpToNextNeedsYou } from '../app/GlobalShortcuts';
import { EstimateNote } from '../header/ContextTooltip';
import { openSettings, setMainView, SIDEBAR_VIEW_KEY, useMainView } from '../app/route';
import { needsAttention, needsKey, providerHealth } from '../models/catalog';

function providerShortName(id: string): string {
  const label = providerTile(id).label;
  return label === 'z.ai' ? 'z.ai' : label.toLowerCase();
}

/**
 * Daemon uptime at minute resolution: the status bar clock ticks once a minute, so seconds were
 * stale ("up 0.6s" for the first minute, whatever the real uptime). "<1m", "12m", "3h 5m", "3d 4h".
 */
export function formatUptime(ms: number): string {
  if (!Number.isFinite(ms) || ms < 60_000) return '<1m';
  const m = Math.floor(ms / 60_000);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}

/**
 * Status bar (DESIGN.md §6.17): 24 px, full width, 11 px text-3, tabular; items are 20 px hoverable
 * buttons. ● daemon 0.4.2 · up 3d 4h (→ Settings › Daemon) · ● N running (→ Active filter) · ● N
 * needs you (warn, Ctrl J) · ● update 0.6.0 (accent, a newer release; → Settings › Updates) · ● N error (danger, filters the sidebar) · spacer · today $11.86 ·
 * provider health (→ Settings › Providers) · SSH host. Low contrast by design.
 */
export function StatusBar() {
  const { status, info } = useConnection();
  const counts = useSessionCounts();
  const usage = useUsageSummary();
  const providers = useProviders();
  const view = useMainView();
  const activeId = useActiveSessionId();
  const active = useSession(view === 'session' ? activeId : null);
  const now = useNow(60_000);
  const connected = status === 'connected';
  const host = active ? sshHost(active.cwd) : null;
  const daemonText = info.daemon ? `daemon ${info.daemon.version}` : 'daemon';
  // Working providers are one count; only those with a problem are named. One never set up is neither.
  const configured = (providers ?? []).filter((p) => !needsKey(p));
  const troubled = configured.filter((p) => needsAttention(p, now));
  const ready = configured.length - troubled.length;
  const update = useUpdateState();
  const updating = update && update.phase !== 'idle' && update.phase !== 'checking';

  return (
    <footer
      aria-label="Status"
      className="tnum col-span-2 flex h-(--statusbar-h) min-w-0 items-center gap-2 overflow-hidden border-t border-border-subtle bg-app px-2 text-2xs whitespace-nowrap text-fg-3"
    >
      <Item label={connected ? 'Daemon settings' : `Daemon ${status}`} onClick={() => openSettings('daemon')}>
        <Dot className={connected ? 'bg-ok' : status === 'connecting' ? 'bg-st-running' : 'bg-st-attn'} />
        <b className="font-semibold text-fg-2">{daemonText}</b>
        <span>{connected ? (info.daemon?.started_at ? `· up ${formatUptime(now - info.daemon.started_at)}` : '') : `· ${status}`}</span>
      </Item>
      {update?.available ? (
        <Item label={updating ? `Installing codado ${update.available.version}` : `codado ${update.available.version} is available: open Settings › Updates`} onClick={() => openSettings('daemon', 'update-status')}>
          <Dot className="bg-accent" />
          <span className="text-accent-text">update {update.available.version}</span>
        </Item>
      ) : null}
      {counts.running ? (
        <Item
          label="Show active sessions"
          onClick={() => {
            setUiValue(SIDEBAR_VIEW_KEY, 'active');
            if (view === 'settings') setMainView('session');
          }}
        >
          <Dot className="bg-st-running" />
          {counts.running} running
        </Item>
      ) : null}
      {counts.needsYou ? (
        <Item label="Next session that needs you" shortcut="Ctrl J" onClick={() => jumpToNextNeedsYou()}>
          <Dot className="bg-st-attn" />
          <span className="text-warn">{counts.needsYou} needs you</span>
        </Item>
      ) : null}
      {counts.error ? (
        <Item
          label="Show sessions with errors"
          onClick={() => {
            setUiValue(SIDEBAR_VIEW_KEY, 'error');
            jumpToNextError();
          }}
        >
          <Dot className="bg-st-error" />
          <span className="text-danger">
            {counts.error} {counts.error === 1 ? 'error' : 'errors'}
          </span>
        </Item>
      ) : null}
      <span className="min-w-2 flex-1" />
      {usage ? (
        <Item label={<SpendTooltip usage={usage} />} card>
          today <b className="font-semibold text-fg-2">{formatCost(usage.total_usd, { estimated: hasEstimatedCost(usage.estimated_usd) })}</b>
        </Item>
      ) : null}
      {configured.length ? <span aria-hidden className="h-3 w-px shrink-0 bg-border-subtle" /> : null}
      {/* Providers give way first at narrow widths (clipped), so "today $X" and the local/SSH item
          stay visible (UI-08). */}
      {configured.length ? (
        <span className="flex min-w-0 shrink items-center gap-2 overflow-hidden">
          {ready ? (
            <Item label="Provider settings" onClick={() => openSettings('providers')}>
              {ready} {ready === 1 ? 'provider' : 'providers'} ready
            </Item>
          ) : null}
          {troubled.map((p) => (
            <ProviderItem key={p.id} p={p} now={now} />
          ))}
        </span>
      ) : null}
      <span aria-hidden className="h-3 w-px shrink-0 bg-border-subtle" />
      <Item label={host ? `Remote workspace on ${host}` : 'Sessions run on this machine'} onClick={() => openSettings('daemon')}>
        <Server size={11} strokeWidth={1.75} aria-hidden />
        {host ?? 'local'}
      </Item>
    </footer>
  );
}

function ProviderItem({ p, now }: { p: ProviderStatus; now: number }) {
  const h = providerHealth(p, now);
  return (
    <Item label={`${providerTile(p.id).label}: ${h.text}`} onClick={() => openSettings('providers')}>
      <span>{providerShortName(p.id)}</span>
      <span className={cx(h.tone === 'warn' && 'text-warn', h.tone === 'danger' && 'text-danger')}>{h.short}</span>
    </Item>
  );
}

function SpendTooltip({ usage }: { usage: NonNullable<ReturnType<typeof useUsageSummary>> }) {
  return (
    <div className="w-52">
      <div className="mb-1.5 text-sm font-semibold text-fg">Spent today</div>
      <dl className="tnum m-0 grid grid-cols-[1fr_auto] gap-x-4 gap-y-1">
        {usage.by_provider.map((b) => (
          <div key={b.provider} className="contents">
            <dt>{providerTile(b.provider).label}</dt>
            <dd className="m-0 text-right text-fg">{formatCost(b.usd)}</dd>
          </div>
        ))}
        <dt className="font-semibold text-fg-2">Total</dt>
        <dd className="m-0 text-right font-semibold text-fg">{formatCost(usage.total_usd, { estimated: hasEstimatedCost(usage.estimated_usd) })}</dd>
      </dl>
      <EstimateNote usd={usage.estimated_usd} />
    </div>
  );
}

function Item({ children, label, shortcut, onClick, card }: { children: ReactNode; label: ReactNode; shortcut?: string; onClick?(): void; card?: boolean }) {
  return (
    <Tooltip content={label} shortcut={shortcut} side="top" card={card}>
      <button
        type="button"
        onClick={onClick}
        className="inline-flex h-6 shrink-0 items-center gap-1.5 rounded-sm border-y-2 border-transparent bg-clip-padding px-1 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg-2 focus-visible:-outline-offset-2"
      >
        {children}
      </button>
    </Tooltip>
  );
}

function Dot({ className }: { className: string }) {
  return <span aria-hidden className={cx('size-1.5 shrink-0 rounded-full', className)} />;
}
