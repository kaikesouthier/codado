import { ShieldCheck, X } from 'lucide-react';
import { removeAllowRule, useAllowRules, useFeature } from '@/lib/api';
import type { SessionId } from '@/lib/protocol/types';
import { IconButton } from '../common';
import { pushToast } from '../app/toastStore';
import { InspectorSection } from './Inspector';

/** Allow rules (DESIGN.md §6.16): tool · pattern chip · remove. Hidden when the daemon lacks `list_allow_rules`. */
export function AllowRulesSection({ sessionId }: { sessionId: SessionId }) {
  const rules = useAllowRules(sessionId);
  const canRemove = useFeature('remove_allow_rule') !== false;
  if (!rules || !rules.length) return null;
  return (
    <InspectorSection icon={<ShieldCheck size={14} strokeWidth={1.75} />} title="Allow rules" count={rules.length}>
      <div className="flex flex-col">
        {rules.map((r) => (
          <div key={r.id} className="flex h-6.5 items-center gap-2 text-xs text-fg-3">
            <span className="w-9 shrink-0">{r.tool}</span>
            <code className="min-w-0 truncate rounded-xs border border-border-subtle bg-sunken px-1.5 py-0.5 text-code-sm leading-4 text-fg-2" title={r.pattern}>
              {r.pattern}
            </code>
            {canRemove ? (
              <IconButton
                label={`Remove rule ${r.pattern}`}
                size={24}
                className="ml-auto"
                onClick={() =>
                  void removeAllowRule(sessionId, r.id).catch((e) => pushToast({ kind: 'error', title: "Couldn't remove the rule", body: e instanceof Error ? e.message : String(e), ttl: 6000 }))
                }
              >
                <X size={13} strokeWidth={1.75} />
              </IconButton>
            ) : null}
          </div>
        ))}
      </div>
    </InspectorSection>
  );
}
