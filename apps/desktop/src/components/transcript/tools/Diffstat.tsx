import { diffstatBlocks } from '@/lib/tools';

/**
 * Five diffstat blocks: proportional to +/−; below 5 changed lines each block is one line and the
 * rest stay gray (reference detail-diff: "+2" = two green, three gray).
 */
export function blocksFor(added: number, removed: number): Array<'add' | 'del' | 'none'> {
  const total = added + removed;
  if (total >= 5) return diffstatBlocks({ added, removed });
  return Array.from({ length: 5 }, (_, i) => (i < added ? 'add' : i < added + removed ? 'del' : 'none'));
}

/** `+13 −4` + five blocks (omit "−0" and "+0"). Lane "transcript". */
export function Diffstat({ added, removed }: { added: number; removed: number }) {
  const blocks = blocksFor(added, removed);
  return (
    <span className="tx-dstat" aria-label={`${added} added, ${removed} removed`}>
      {added || !removed ? <span className="tx-plus tnum">+{added}</span> : null}
      {removed ? <span className="tx-minus tnum">−{removed}</span> : null}
      <span className="tx-blocks" aria-hidden>
        {blocks.map((b, i) => (
          <i key={i} className={b === 'add' ? 'is-add' : b === 'del' ? 'is-del' : undefined} />
        ))}
      </span>
    </span>
  );
}
