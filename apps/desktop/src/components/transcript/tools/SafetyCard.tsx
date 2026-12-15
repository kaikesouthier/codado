import { ShieldAlert, ShieldCheck } from 'lucide-react';
import { useState } from 'react';
import { updateConfigFrom, useConfig, useDaemonFeature, useFeature } from '@/lib/api';
import { own } from '@/lib/own';
import { FEATURE_SAFETY_EXACT, type SafetyAllow, type SafetyHit, type SafetyReport, type ToolCallPart } from '@/lib/protocol/types';
import { metadataOf } from '@/lib/tools';
import { Button, Tag } from '../../common';
import { openSettings } from '../../app/route';
import { DEFAULT_SAFETY, SAFETY_LABEL, allowKey, safetyRow } from '../../settings/SafetySection';
import { saveSetting } from '../../settings/SettingsCard';

/** The safety report a call's output carries (`metadata.safety`), if any. */
export function safetyReport(part: ToolCallPart): SafetyReport | null {
  const r = metadataOf<{ safety?: SafetyReport }>(part).safety;
  return r && typeof r === 'object' && Array.isArray(r.hits) ? r : null;
}

/**
 * The narrow exception that would let `hit` through: its host when it names one, otherwise its
 * command, exactly (`exact_command`: a flagged command that ends in ` *`, `rm -rf build *`, must
 * not turn into a prefix that lets every `rm -rf build …` through). None for `codado` hits (no
 * setting changes those) or hits with neither.
 *
 * `exact`: the daemon takes exact commands ({@link FEATURE_SAFETY_EXACT}). An older one does not,
 * and reads a `command` as a prefix when it ends in ` *` (and refuses one with other wildcard
 * characters): such a command gets no button there, the rest goes as a `command`, which that
 * daemon matches exactly.
 */
export function exceptionFor(hit: SafetyHit, exact = true): SafetyAllow | null {
  if (hit.category === 'codado' || hit.fixed) return null;
  if (hit.host) return { category: hit.category, host: hit.host };
  if (!hit.command) return null;
  if (exact) return { category: hit.category, exact_command: hit.command };
  return /[*?]/.test(hit.command) ? null : { category: hit.category, command: hit.command };
}

/**
 * Under a call the safety limits refused or noted (DESIGN.md §6.10): what it would have done, by
 * category, and the two ways forward that are the user's alone: an exception for exactly this
 * command or host, or the Safety settings. Allowing does not rerun the call; the agent's next try
 * runs. A refused `codado` hit offers neither: nothing changes those.
 */
export function SafetyCard({ part }: { part: ToolCallPart }) {
  const report = safetyReport(part);
  const config = useConfig();
  const canWrite = useFeature('update_config') !== false && !!config;
  const exact = useDaemonFeature(FEATURE_SAFETY_EXACT);
  const [added, setAdded] = useState<string[]>([]);
  if (!report || report.outcome === 'asked') return null;
  const refused = report.outcome === 'refused';
  const allow = config?.safety?.allow ?? DEFAULT_SAFETY.allow;
  const exceptions = report.hits.map((h) => exceptionFor(h, exact)).filter((a): a is SafetyAllow => !!a);
  const key = allowKey;
  const unique = exceptions.filter((a, i) => exceptions.findIndex((b) => key(b) === key(a)) === i);
  const has = (a: SafetyAllow) => added.includes(key(a)) || allow.some((b) => key(b) === key(a));
  // Added to the list as the daemon has it now: an exception written into config.toml by hand
  // meanwhile is kept.
  const addException = async (a: SafetyAllow) => {
    const save = () =>
      updateConfigFrom((c) => {
        const current = c.safety?.allow ?? [];
        return current.some((b) => key(b) === key(a)) ? null : { safety: { allow: [...current, a] } };
      });
    if ((await saveSetting('the exception', save)) !== null) setAdded((xs) => [...xs, key(a)]);
  };
  const first = report.hits[0];
  return (
    <div role="note" aria-label={refused ? 'Stopped by a safety limit' : 'Safety note'} className={refused ? 'tx-safety-card is-refused' : 'tx-safety-card is-noted'}>
      <div className="flex items-start gap-2">
        {refused ? <ShieldAlert size={15} strokeWidth={2} className="mt-0.5 shrink-0 text-danger" aria-hidden /> : <ShieldCheck size={15} strokeWidth={2} className="mt-0.5 shrink-0 text-fg-3" aria-hidden />}
        <div className="min-w-0 flex-1">
          <b className="block text-sm font-semibold text-fg">{refused ? 'Stopped by a safety limit' : 'Ran with a safety note'}</b>
          <ul className="m-0 mt-1 flex list-none flex-col gap-1 p-0">
            {report.hits.map((h, i) => (
              <li key={i} className="flex flex-wrap items-center gap-1.5 text-xs text-fg-2">
                <Tag tone={refused ? 'danger' : 'outline'}>{own(SAFETY_LABEL, h.category) ?? h.category}</Tag>
                <span>{h.summary}</span>
                {h.command ? <code className="text-code-sm text-fg-3">{h.command}</code> : null}
              </li>
            ))}
          </ul>
          {report.tightened ? <p className="m-0 mt-1 text-xs text-fg-3">Stricter than usual: this turn had read content from outside (a web page, search results, a download, git history, an agent's report or another tool).</p> : null}
          {refused && !unique.length ? (
            <p className="m-0 mt-1 text-xs text-fg-3">
              {report.hits.every((h) => h.category === 'codado' || h.fixed)
                ? "codado's own settings, keys and data are never the agent's to change; no exception allows that."
                : 'This codado cannot take an exception for exactly this command (update it), so only the Safety settings can let it through.'}
            </p>
          ) : null}
        </div>
      </div>
      {refused ? (
        <div className="mt-2 flex flex-wrap items-center gap-2 pl-6">
          {unique.map((a) =>
            has(a) ? (
              <span key={key(a)} className="text-xs text-fg-3">
                Allowed {a.host ? `host ${a.host}` : 'this command'}: the agent's next try runs.
              </span>
            ) : (
              <Button key={key(a)} size="sm" disabled={!canWrite} onClick={() => void addException(a)}>
                {a.host ? `Allow ${a.host}` : 'Allow this command'}
              </Button>
            ),
          )}
          <Button size="sm" variant="ghost" onClick={() => openSettings('safety', first ? safetyRow(first.category) : undefined)}>
            Safety settings
          </Button>
        </div>
      ) : null}
    </div>
  );
}
