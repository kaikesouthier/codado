/**
 * Which code blocks get a Run button, and what it runs. The command goes to the terminal as the
 * user sees it in the block: only the prompts in front of it (`$ `, `PS C:\>`) are left out.
 */

/** Longer than this is a script to save, not something to type at a prompt. */
const MAX_LINES = 40;

const LANGS: Record<string, string> = {
  powershell: 'powershell',
  pwsh: 'powershell',
  ps1: 'powershell',
  ps: 'powershell',
  bash: 'bash',
  sh: 'bash',
  zsh: 'bash',
  shell: 'bash',
  'shell-session': 'bash',
  shellsession: 'bash',
  console: 'bash',
  terminal: 'bash',
  cmd: 'cmd',
  bat: 'cmd',
  batch: 'cmd',
  dos: 'cmd',
};

const PROMPT = /^\s*(?:\$|PS(?: [^>\n]*)?>|[A-Za-z]:\\[^>\n]*>) (?=\S)/;

/** A command that goes on in the next line: `\\`, `` ` `` or `^` at its end, an open quote, a heredoc. */
function unfinished(line: string): boolean {
  const l = line.trimEnd();
  return /[\\`^|]$/.test(l) || /&&$/.test(l) || /<<|@["']$|[{(]$/.test(l) || (l.match(/(?<!\\)"/g)?.length ?? 0) % 2 === 1 || (l.match(/(?<!\\)'/g)?.length ?? 0) % 2 === 1;
}

export interface Runnable {
  /** `powershell`, `bash` or `cmd`. */
  shell: string;
  command: string;
}

/** What Run would type for this block; null: it gets no button. */
export function runnable(lang: string, meta: string | undefined, code: string): Runnable | null {
  const shell = LANGS[lang.trim().toLowerCase()];
  // A block with a file's name is that file's content.
  if (!shell || meta?.trim()) return null;
  const lines = code.replace(/\r\n?/g, '\n').split('\n');
  if (lines[0]?.startsWith('#!')) return null;
  // With prompts shown, the lines without one are what the commands printed.
  const prompted = lines.filter((l) => PROMPT.test(l));
  // Not when a command goes on in the next line: that line would be left out.
  if (prompted.some((l) => unfinished(l.replace(PROMPT, '')))) return null;
  const kept = prompted.length ? prompted.map((l) => l.replace(PROMPT, '')) : lines;
  const command = kept.join('\n').replace(/^\n+|\s+$/g, '');
  if (!command || command.split('\n').length > MAX_LINES) return null;
  // Only comments: nothing to run.
  const comment = shell === 'cmd' ? /^\s*(?:rem\b|::|$)/i : /^\s*(?:#|$)/;
  if (command.split('\n').every((l) => comment.test(l))) return null;
  return { shell, command };
}
