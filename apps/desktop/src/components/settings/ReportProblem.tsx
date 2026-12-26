import { ArrowUpRight, Bug } from 'lucide-react';
import { useState } from 'react';
import { useActiveSessionId, useConfig, useConnection, useSession } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { Button, Input, Modal } from '../common';
import { pushToast } from '../app/toastStore';
import { redact, reportUrl, type ReportFields } from './report';
import { SetRow } from './SettingsCard';

const FIELDS: Array<{ id: Exclude<keyof ReportFields, 'what'>; label: string }> = [
  { id: 'version', label: 'codado version' },
  { id: 'os', label: 'OS' },
  { id: 'model', label: 'Provider and model' },
];

/** Settings › Daemon & about › "Report a problem". */
export function ReportProblemRow({ os }: { os: string }) {
  const [open, setOpen] = useState(false);
  return (
    <SetRow row="report" label="Report a problem" help="Opens the bug form on GitHub, filled in with your version. You see everything before it opens, and submit it there.">
      <Button icon={<Bug size={14} strokeWidth={1.75} aria-hidden />} onClick={() => setOpen(true)}>
        Report a problem
      </Button>
      {open ? <ReportDialog os={os} onClose={() => setOpen(false)} /> : null}
    </SetRow>
  );
}

function ReportDialog({ os, onClose }: { os: string; onClose(): void }) {
  const bridge = getBridge();
  const daemon = useConnection().info.daemon;
  const config = useConfig();
  const session = useSession(useActiveSessionId());
  const commit = daemon?.build?.commit;
  const [f, setF] = useState<ReportFields>(() => ({
    what: '',
    version: `codado ${bridge.appVersion}${daemon ? ` · daemon ${daemon.version}${commit && commit !== 'unknown' ? ` (${commit.slice(0, 12)})` : ''}` : ''}`,
    os,
    model: session ? session.model : (config?.default_model ?? ''),
  }));
  const set = (id: keyof ReportFields, v: string) => setF((o) => ({ ...o, [id]: v }));
  const [cleaned, setCleaned] = useState(false);
  const send = async () => {
    // Opening the form already hands the text to GitHub: what is taken out shows here first.
    const clean = Object.fromEntries(Object.entries(f).map(([k, v]) => [k, redact(v, bridge.userName)])) as unknown as ReportFields;
    if (Object.entries(clean).some(([k, v]) => v !== f[k as keyof ReportFields])) {
      setF(clean);
      setCleaned(true);
      return;
    }
    const { url, fits } = reportUrl(f);
    if (!fits) await navigator.clipboard.writeText(f.what).catch(() => {});
    const opened = await bridge.openExternal(url).catch(() => false);
    if (opened) {
      if (!fits) pushToast({ kind: 'info', title: 'Paste your text into the form', body: 'It is too long to fill in by itself, so codado copied it.', ttl: 12000 });
      onClose();
    }
    else pushToast({ kind: 'error', title: "Couldn't open the browser", body: 'The form is at github.com/kaikesouthier/codado/issues.', ttl: 8000 });
  };
  return (
    <Modal open onOpenChange={(o) => !o && onClose()} title="Report a problem" className="top-1/2 left-1/2 w-[min(560px,calc(100vw-32px))] -translate-x-1/2 -translate-y-1/2">
      <form
        className="grid max-h-[min(80vh,680px)] gap-3 overflow-y-auto px-4 pt-2 pb-4"
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        <label className="grid gap-1 text-xs text-fg-3">
          What happened
          <textarea
            autoFocus
            rows={6}
            value={f.what}
            onChange={(e) => set('what', e.target.value)}
            placeholder="What you did, what you expected, and what happened instead"
            className="resize-y rounded-md border border-border bg-sunken px-2.5 py-2 text-sm text-fg outline-none focus-visible:outline-2 focus-visible:outline-focus"
          />
        </label>
        {FIELDS.map((x) => (
          <label key={x.id} className="grid gap-1 text-xs text-fg-3">
            {x.label}
            <Input value={f[x.id]} onChange={(e) => set(x.id, e.target.value)} aria-label={x.label} />
          </label>
        ))}
        <p className="m-0 text-xs text-fg-3">Issues on GitHub are public. Text that looks like a key, an email address or your user name is taken out, but check the rest yourself.</p>
        {cleaned ? (
          <p role="status" className="m-0 text-xs font-medium text-fg">
            Some private text was taken out. Look it over, then continue.
          </p>
        ) : null}
        <div className="flex justify-end gap-2">
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" icon={<ArrowUpRight size={14} strokeWidth={1.75} aria-hidden />}>
            Continue on GitHub
          </Button>
        </div>
      </form>
    </Modal>
  );
}
