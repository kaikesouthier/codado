import { Check, ListTodo } from 'lucide-react';
import { useSession } from '@/lib/api';
import type { SessionId, TodoItem } from '@/lib/protocol/types';
import { cx } from '../common';
import { InspectorSection } from './Inspector';

const STATUS_LABEL: Record<TodoItem['status'], string> = { completed: 'Done', in_progress: 'In progress', pending: 'Pending', unknown: '' };

/** Plan (DESIGN.md §6.16): `Session.todos` — done (green filled check), in progress (accent dot ring, medium), pending (hollow); "2 of 6". */
export function PlanSection({ sessionId }: { sessionId: SessionId }) {
  const session = useSession(sessionId);
  const todos = session?.todos ?? [];
  if (!todos.length) return null;
  const done = todos.filter((t) => t.status === 'completed').length;
  return (
    <InspectorSection icon={<ListTodo size={14} strokeWidth={1.75} />} title="Plan" count={`${done} of ${todos.length}`}>
      <ul className="m-0 flex list-none flex-col gap-1.75 p-0">
        {todos.map((t, i) => (
          <li
            key={i}
            className={cx(
              'grid grid-cols-[18px_minmax(0,1fr)] items-start gap-2 text-sm leading-[1.45]',
              t.status === 'in_progress' ? 'font-medium text-fg' : t.status === 'completed' ? 'text-fg-3' : 'text-fg-2',
            )}
          >
            <span
              role="img"
              aria-label={STATUS_LABEL[t.status]}
              className={cx(
                'mt-0.5 grid size-3.75 place-items-center rounded-full border-[1.5px]',
                t.status === 'completed' ? 'border-ok bg-ok text-raised' : t.status === 'in_progress' ? 'border-accent-text' : 'border-border-strong',
              )}
            >
              {t.status === 'completed' ? <Check size={9} strokeWidth={3.2} aria-hidden /> : t.status === 'in_progress' ? <span className="size-1.75 rounded-full bg-accent-text" /> : null}
            </span>
            <span className="min-w-0 break-words">{t.content}</span>
          </li>
        ))}
      </ul>
    </InspectorSection>
  );
}
