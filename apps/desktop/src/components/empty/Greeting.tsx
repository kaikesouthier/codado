import { useNow } from '@/lib/api';
import { getBridge } from '@/lib/bridge';
import { BrandMark } from '../common';

export function partOfDay(h: number): string {
  return h < 5 ? 'Good evening' : h < 12 ? 'Good morning' : h < 18 ? 'Good afternoon' : 'Good evening';
}

/** First name of the OS account when the shell exposes it (optional bridge field), else null. */
function osFirstName(): string | null {
  const b = getBridge();
  const n = typeof b.userName === 'string' ? b.userName.trim() : '';
  if (!n) return null;
  const first = n.split(/[\s._-]+/)[0] ?? n;
  return first.charAt(0).toUpperCase() + first.slice(1);
}

/** Serif 30 px greeting (DESIGN.md §6.20): mark · "Good evening, Alice." + "What are we building?" in text-3; time-of-day aware. */
export function Greeting() {
  const now = useNow(60_000);
  const name = osFirstName();
  return (
    <h1 className="m-0 mt-12 mb-6 flex items-center gap-4 font-prose text-2xl leading-[1.15] font-normal tracking-[-0.01em] text-fg [font-variant-numeric:lining-nums]">
      <BrandMark size={34} />
      <span>
        {partOfDay(new Date(now).getHours())}
        {name ? `, ${name}` : ''}. <span className="text-fg-3">What are we building?</span>
      </span>
    </h1>
  );
}
