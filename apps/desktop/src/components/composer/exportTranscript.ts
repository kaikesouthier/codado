/**
 * `/export` and the palette's "Export transcript": the loaded transcript as Markdown, saved through
 * a download (Electron shows its native Save dialog). Pure formatter + a tiny side-effect wrapper.
 */
import { getMessages } from '@/lib/api';
import { formatClock } from '@/lib/format';
import type { Message, Session } from '@/lib/protocol/types';
import { toolTarget, toolVerb } from '@/lib/tools';

export function transcriptMarkdown(session: Pick<Session, 'title' | 'cwd' | 'model'>, messages: readonly Message[]): string {
  const out: string[] = [`# ${session.title || 'Untitled session'}`, '', `- Workspace: \`${session.cwd}\``, `- Model: \`${session.model}\``, ''];
  for (const m of messages) {
    const who = m.role === 'user' ? (m.origin === 'user' ? 'You' : m.origin) : 'Assistant';
    out.push(`## ${who} · ${formatClock(m.created_at)}`, '');
    for (const p of m.parts) {
      if (p.type === 'text') out.push(p.text.trim(), '');
      else if (p.type === 'reasoning') {
        if (p.text.trim()) out.push('<details><summary>Thinking</summary>', '', p.text.trim(), '', '</details>', '');
      } else if (p.type === 'tool_call') out.push(`> ${toolVerb(p.name, p.state)} \`${toolTarget(p, session.cwd)}\``, '');
      else if (p.type === 'attachment') out.push(`> Attachment: ${p.attachment.name}`, '');
    }
  }
  return `${out.join('\n').replace(/\n{3,}/g, '\n\n').trim()}\n`;
}

function safeFileName(title: string): string {
  return (title || 'transcript').replace(/[\\/:*?"<>|\u0000-\u001f]+/g, ' ').trim().slice(0, 80) || 'transcript';
}

/** Download the transcript of a session as `<title>.md`. Returns false when nothing is loaded. */
export function exportTranscript(session: Session): boolean {
  const messages = getMessages(session.id).filter((m) => m.removed_at == null);
  if (!messages.length) return false;
  const blob = new Blob([transcriptMarkdown(session, messages)], { type: 'text/markdown;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = `${safeFileName(session.title)}.md`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
  return true;
}
