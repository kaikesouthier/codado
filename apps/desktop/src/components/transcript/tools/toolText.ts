/**
 * Header text for tool calls by state (DESIGN.md §6.10 state table): verbs, the partial target of
 * a call whose input is still streaming, denial notes. Pure. Lane "transcript".
 */
import type { ReadMetadata, ToolCallPart } from '@/lib/protocol/types';
import { metadataOf, toolTarget, toolVerb } from '@/lib/tools';
import { relativeToCwd } from '@/lib/format';

/** Header verb: "Waiting" / "Denied" / "Stopped" replace the tool verb in those states. */
export function stateVerb(part: ToolCallPart): string {
  switch (part.state) {
    case 'awaiting_permission':
      return part.name === 'ask_user' ? 'Asking' : 'Waiting';
    case 'denied':
      return part.name === 'ask_user' ? 'Dismissed' : 'Denied';
    case 'aborted':
      return 'Stopped';
    default:
      return toolVerb(part.name, part.state);
  }
}

const PARTIAL_KEYS = ['path', 'file_path', 'command', 'cmd', 'url', 'pattern', 'job_id', 'description', 'title', 'prompt'];

/** Target while the input JSON is still streaming: the first known string field, even unterminated. */
export function partialTarget(input: string): string {
  for (const k of PARTIAL_KEYS) {
    const m = new RegExp(`"${k}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)`).exec(input);
    if (m?.[1]) {
      try {
        return (JSON.parse(`"${m[1].replace(/\\$/, '')}"`) as string).split('\n')[0]!;
      } catch {
        return m[1].split('\\n')[0]!;
      }
    }
  }
  return '';
}

/** Target shown in the header: title / parsed input, else the partial input while streaming. */
export function headerTarget(part: ToolCallPart, cwd?: string): string {
  const t = toolTarget(part, cwd);
  if (t) return t;
  if (part.state === 'streaming' || part.state === 'pending') {
    const p = partialTarget(part.input);
    return p && cwd ? relativeToCwd(p, cwd) : p;
  }
  return '';
}

/** The user's note from a denial output (`Denied by the user: "never touch .env"`). */
export function denialNote(part: ToolCallPart): string | null {
  const c = part.output?.content ?? '';
  const m = /[“"]([^"”]+)[”"]/.exec(c);
  return m?.[1] ?? null;
}

export function isImageRead(part: ToolCallPart): boolean {
  if (part.name !== 'read') return false;
  return !!metadataOf<ReadMetadata>(part).image || !!part.output?.attachments.some((a) => a.kind.type === 'image');
}
