/**
 * The Optimize panel's view of a prompt helper's answer (docs/PROMPT_HELPER_PLAN.md): the daemon's
 * helper answers in plain tagged text, `<questions>` with `Q:` and `- option` lines, or `<prompt>`
 * and `<notes>`. Pure and tolerant: tags may still be streaming, and a model that ignores the format
 * still gives a usable answer. Owner: data lane.
 */

export interface HelperQuestion {
  question: string;
  options: string[];
}

export interface HelperOutput {
  /** Text outside the tags. */
  remark: string;
  questions: HelperQuestion[];
  /** The proposed prompt so far; null when the answer has none. */
  prompt: string | null;
  /** The closing tag arrived. */
  promptDone: boolean;
  notes: string[];
}

/** A tag being written at the very end of the stream (`<pro`), which must not flash on screen. */
const PARTIAL_TAG = /<\/?[a-z_]*$/i;

function section(text: string, tag: string): { body: string; done: boolean; start: number; end: number } | null {
  const open = `<${tag}>`;
  const start = text.indexOf(open);
  if (start < 0) return null;
  const from = start + open.length;
  const close = text.lastIndexOf(`</${tag}>`);
  if (close >= from) return { body: text.slice(from, close), done: true, start, end: close + tag.length + 3 };
  return { body: text.slice(from).replace(PARTIAL_TAG, ''), done: false, start, end: text.length };
}

function trimBlock(text: string): string {
  return text.replace(/^\s*\n/, '').replace(/\s+$/, '');
}

export function parseQuestions(body: string): HelperQuestion[] {
  const out: HelperQuestion[] = [];
  for (const raw of body.split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const q = /^(?:Q\d*\s*[:.)]|\*\*Q\d*\s*[:.)]\*\*)\s*(.+)$/i.exec(line);
    if (q) {
      out.push({ question: q[1]!.trim(), options: [] });
      continue;
    }
    const current = out[out.length - 1];
    const option = /^(?:[-*•]|\d+[.)])\s+(.+)$/.exec(line);
    if (option && current) current.options.push(option[1]!.trim());
    else if (current && !current.options.length) current.question += ` ${line}`;
    // A line that is neither, before any question: nothing to attach it to.
    else if (!current && line.endsWith('?')) out.push({ question: line, options: [] });
  }
  return out;
}

function parseNotes(body: string): string[] {
  return body
    .split('\n')
    .map((l) => l.trim().replace(/^(?:[-*•]|\d+[.)])\s+/, ''))
    .filter(Boolean);
}

export function parseHelperText(text: string): HelperOutput {
  const prompt = section(text, 'prompt');
  const questions = prompt ? null : section(text, 'questions');
  const notes = prompt?.done ? section(text.slice(prompt.end), 'notes') : null;
  const first = prompt?.start ?? questions?.start ?? -1;
  const before = first >= 0 ? text.slice(0, first) : text.replace(PARTIAL_TAG, '');
  return {
    remark: before.replace(/```[a-z]*\s*$/i, '').trim(),
    questions: questions ? parseQuestions(questions.body) : [],
    prompt: prompt ? trimBlock(prompt.body) : null,
    promptDone: !!prompt?.done,
    notes: notes ? parseNotes(notes.body) : [],
  };
}

/** What the user's answers become: the helper's next message. */
export function answersMessage(questions: readonly HelperQuestion[], answers: readonly string[]): string {
  const lines: string[] = [];
  questions.forEach((q, i) => {
    const a = answers[i]?.trim();
    lines.push(`Q: ${q.question}`, `A: ${a || 'No preference: use your best judgment.'}`);
  });
  return `${lines.join('\n')}\n\nNow write the prompt.`;
}

export const SKIP_QUESTIONS_MESSAGE = 'Skip the questions: use your best judgment, and name what you decided in the notes.';

/** The next message when the user asks for a change; includes their own edits to the prompt. */
export function adaptMessage(instruction: string, edited: string | null): string {
  const ask = instruction.trim();
  if (edited === null) return ask;
  return `I edited your prompt. My version:\n<my_version>\n${edited.trim()}\n</my_version>\n\n${ask || 'Keep my edits and polish the rest.'}`;
}
