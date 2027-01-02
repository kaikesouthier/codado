/** The mock daemon's notes (the `memory` tool): a few about the user and two projects. */
import { ProtocolError } from '../protocol/schemas';
import type { Command, MemoryNote } from '../protocol/types';

type MemoryCommand = Extract<Command, { type: 'list_memories' | 'save_memory' | 'delete_memory' }>;

export function isMemoryCommand(cmd: Command): cmd is MemoryCommand {
  return cmd.type === 'list_memories' || cmd.type === 'save_memory' || cmd.type === 'delete_memory';
}

const T = Date.UTC(2026, 9, 18, 9, 0);

export class MockMemory {
  notes: MemoryNote[] = [
    { name: 'plain-words', description: 'Explain results in plain words, no jargon', kind: 'preference', text: 'Said so twice: the summary at the end is what gets read.', updated_at: T },
    { project: 'K:\\work\\storefront', name: 'use-postgres', description: 'Postgres, not SQLite', kind: 'decision', text: 'Several workers write orders at once. SQLite locked under load in the September test.', updated_at: T - 86_400_000 },
    { project: 'K:\\work\\storefront', name: 'run-migrations-first', description: 'Tests fail until the migrations ran', kind: 'lesson', text: 'Run `npm run migrate` before `npm test` after pulling.', updated_at: T - 2 * 86_400_000 },
  ];

  handle(cmd: MemoryCommand): unknown {
    if (cmd.type === 'list_memories') return { notes: this.notes.map((n) => ({ ...n })) };
    const same = (n: MemoryNote) => n.name === cmd.name && (n.project ?? null) === (cmd.project ?? null);
    if (cmd.type === 'delete_memory') {
      this.notes = this.notes.filter((n) => !same(n));
      return {};
    }
    if (!cmd.description?.trim()) throw new ProtocolError({ code: 'invalid', message: 'a note needs a description: one line that says what it is about' });
    const note: MemoryNote = { project: cmd.project ?? undefined, name: cmd.name, description: cmd.description, kind: cmd.kind, text: cmd.text, updated_at: T + 1 };
    this.notes = [note, ...this.notes.filter((n) => !same(n))];
    return { ...note };
  }
}
