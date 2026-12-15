import { FileWarning, ShieldAlert, TriangleAlert, X } from 'lucide-react';
import { useState } from 'react';
import { dismissConfigNotice, useConfig } from '@/lib/api';
import type { ConfigNotice, ConfigNoticeKind } from '@/lib/protocol/types';
import { Button, cx } from '../common';
import { openSettings } from '../app/route';
import { openConfigFile } from './configFile';
import { saveSetting } from './SettingsCard';

/**
 * What the daemon has to say about config.toml (`ConfigView.notices`, crates/codado-daemon/src/
 * config_watch.rs): a change made outside Settings that made safety settings less strict (they
 * apply; the user should know), keys it does not know (ignored), an edit that does not parse (the
 * daemon kept the settings it had). Each stays until dismissed; the last two also go once the file
 * is fixed.
 */

/** The notices that need the user now: loosened settings and a broken edit. Unknown keys wait in Settings. */
export function urgentNotices(notices: readonly ConfigNotice[] | undefined): ConfigNotice[] {
  return (notices ?? []).filter((n) => n.kind === 'loosened' || n.kind === 'invalid');
}

const LABEL: Record<ConfigNoticeKind, string> = {
  loosened: 'Settings made less safe outside codado',
  invalid: 'config.toml does not parse',
  unknown_keys: 'Unknown keys in config.toml',
  unknown: 'About config.toml',
};

/** On top of every Settings page: one card per notice, with the file to open and Dismiss. */
export function ConfigNotices() {
  const notices = useConfig()?.notices ?? [];
  if (!notices.length) return null;
  return (
    <section aria-label="About config.toml" className="grid gap-2">
      {notices.map((n) => (
        <NoticeCard key={n.id} notice={n} />
      ))}
    </section>
  );
}

function NoticeCard({ notice }: { notice: ConfigNotice }) {
  const urgent = notice.kind === 'loosened' || notice.kind === 'invalid';
  const Icon = notice.kind === 'loosened' ? ShieldAlert : notice.kind === 'invalid' ? FileWarning : TriangleAlert;
  return (
    <div
      role={urgent ? 'alert' : 'note'}
      aria-label={LABEL[notice.kind]}
      data-config-notice={notice.kind}
      className="rounded-lg border border-border bg-raised px-4 py-3"
    >
      <div className="flex items-start gap-2">
        <Icon size={15} strokeWidth={2} className={cx('mt-0.5 shrink-0', urgent ? 'text-danger' : 'text-fg-3')} aria-hidden />
        <div className="min-w-0 flex-1">
          <b className="block text-sm font-semibold text-fg">{notice.title}</b>
          {notice.items.length ? (
            <ul className="m-0 mt-1 flex list-none flex-col gap-0.5 p-0" aria-label="Details">
              {notice.items.map((item, i) => (
                <li key={i} className="text-xs text-fg-2">
                  <code className="text-code-sm break-all">{item}</code>
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      </div>
      <div className="mt-2 flex flex-wrap items-center gap-2 pl-6">
        <Button size="sm" onClick={() => void openConfigFile()}>
          Open config file
        </Button>
        <Button size="sm" variant="ghost" onClick={() => void saveSetting('the notice', () => dismissConfigNotice(notice.id))}>
          {notice.kind === 'loosened' ? 'I made this change' : 'Dismiss'}
        </Button>
      </div>
    </div>
  );
}

/** "Not now" for the banner, by the notices it showed: a new one shows it again. */
const hidden = new Set<string>();

/**
 * Banner on top of a session while config.toml was changed outside Settings in a less safe way, or
 * does not parse: "Review" opens Settings, where the notice says what changed.
 */
export function ConfigBanner() {
  const urgent = urgentNotices(useConfig()?.notices);
  const [, setTick] = useState(0);
  if (!urgent.length) return null;
  const key = urgent.map((n) => n.id).join('\n');
  if (hidden.has(key)) return null;
  const loosened = urgent.some((n) => n.kind === 'loosened');
  return (
    <div
      role="note"
      aria-label="config.toml changed outside Settings"
      data-config-banner
      className="flex h-8.5 shrink-0 items-center gap-2 border-b border-border-subtle bg-app pr-2 pl-6 text-xs whitespace-nowrap text-fg-3"
    >
      <ShieldAlert size={14} strokeWidth={1.75} className="shrink-0 text-danger" aria-hidden />
      <span className="min-w-0 truncate">
        {loosened ? 'config.toml was changed outside Settings and some settings are less safe now.' : 'config.toml has an error; codado goes on with the settings it had.'}
      </span>
      <button type="button" className="shrink-0 font-semibold text-fg-2 underline-offset-2 hover:text-fg hover:underline" onClick={() => openSettings(loosened ? 'safety' : 'daemon')}>
        Review
      </button>
      <span className="flex-1" />
      <button
        type="button"
        aria-label="Not now"
        title="Not now"
        className="grid size-6 shrink-0 place-items-center rounded text-fg-3 hover:bg-hover hover:text-fg"
        onClick={() => {
          hidden.add(key);
          setTick((t) => t + 1);
        }}
      >
        <X size={14} strokeWidth={1.75} aria-hidden />
      </button>
    </div>
  );
}
