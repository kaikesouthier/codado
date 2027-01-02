/** The mock daemon's terminals: a shell that echoes what is typed and knows `echo` and `exit`. */
import { ProtocolError } from '../protocol/schemas';
import type { Command, Event, SessionId, TerminalInfo } from '../protocol/types';

type TerminalCommand = Extract<Command, { type: `terminal_${string}` }>;

export function isTerminalCommand(cmd: Command): cmd is TerminalCommand {
  return cmd.type.startsWith('terminal_');
}

interface MockTerminal {
  info: TerminalInfo;
  printed: string;
  line: string;
  attached: boolean;
}

const SHELLS = [
  { id: 'powershell', label: 'PowerShell' },
  { id: 'bash', label: 'Git Bash' },
  { id: 'cmd', label: 'Command Prompt' },
];

const base64 = (s: string) => btoa(String.fromCharCode(...new TextEncoder().encode(s)));

export class MockTerminals {
  readonly all = new Map<string, MockTerminal>();
  /** Every command line that was run, in order. */
  readonly ran: string[] = [];
  readonly acked = new Map<string, number>();
  private next = 1;

  constructor(
    private readonly emit: (ev: Event) => void,
    private readonly cwdOf: (id: SessionId) => string,
  ) {}

  handle(cmd: TerminalCommand): unknown {
    switch (cmd.type) {
      case 'terminal_list':
        return { terminals: [...this.all.values()].filter((t) => (cmd.session_id ? t.info.session_id === cmd.session_id : false)).map((t) => ({ ...t.info })), shells: SHELLS };
      case 'terminal_open':
        return this.open(cmd.session_id, cmd.shell ?? 'powershell');
      case 'terminal_run': {
        const shell = cmd.shell ?? 'powershell';
        const free = [...this.all.values()].find((t) => t.info.session_id === cmd.session_id && t.info.shell === shell && t.info.running && !t.line);
        const info = free ? free.info : this.open(cmd.session_id, shell);
        this.type(this.get(info.id), `${cmd.command}\r`);
        return { ...info };
      }
      case 'terminal_attach': {
        const t = this.get(cmd.terminal_id);
        t.attached = true;
        this.emit({ type: 'terminal_output', terminal_id: t.info.id, data: base64(t.printed), offset: t.printed.length, reset: true, replay: true });
        return { ...t.info };
      }
      case 'terminal_detach':
        for (const t of this.all.values()) if (!cmd.terminal_id || t.info.id === cmd.terminal_id) t.attached = false;
        return {};
      case 'terminal_ack':
        this.acked.set(cmd.terminal_id, cmd.offset);
        return {};
      case 'terminal_input':
        this.type(this.get(cmd.terminal_id), cmd.data);
        return {};
      case 'terminal_resize':
        this.get(cmd.terminal_id);
        return {};
      case 'terminal_close': {
        const t = this.get(cmd.terminal_id);
        this.all.delete(t.info.id);
        this.emit({ type: 'terminal_state', terminal: { ...t.info, running: false }, closed: true });
        return {};
      }
    }
  }

  private get(id: string): MockTerminal {
    const t = this.all.get(id);
    if (!t) throw new ProtocolError({ code: 'terminal', message: 'This terminal is closed.' });
    return t;
  }

  private open(session: SessionId, shell: string): TerminalInfo {
    const label = SHELLS.find((s) => s.id === shell)?.label;
    if (!label) throw new ProtocolError({ code: 'terminal', message: `This computer has no shell called ${shell}.` });
    const info: TerminalInfo = { id: `term_${this.next++}`, session_id: session, shell, label, title: '', cwd: this.cwdOf(session), running: true, exit_code: null };
    const t: MockTerminal = { info, printed: '', line: '', attached: false };
    this.all.set(info.id, t);
    this.print(t, this.prompt(t));
    this.emit({ type: 'terminal_state', terminal: { ...info }, closed: false });
    return { ...info };
  }

  private prompt(t: MockTerminal): string {
    return t.info.shell === 'powershell' ? `PS ${t.info.cwd}> ` : t.info.shell === 'cmd' ? `${t.info.cwd}>` : '\x1b[32m$\x1b[0m ';
  }

  private print(t: MockTerminal, text: string): void {
    t.printed += text;
    if (t.attached) this.emit({ type: 'terminal_output', terminal_id: t.info.id, data: base64(text), offset: t.printed.length, reset: false, replay: false });
  }

  private type(t: MockTerminal, data: string): void {
    for (const c of data) {
      if (c !== '\r') {
        t.line += c;
        this.print(t, c === '\n' ? '\r\n' : c);
        continue;
      }
      const line = t.line;
      t.line = '';
      if (line) this.ran.push(line);
      const exit = /^exit(?: (\d+))?$/.exec(line);
      if (exit) {
        t.info = { ...t.info, running: false, exit_code: Number(exit[1] ?? 0) };
        this.print(t, '\r\n');
        this.emit({ type: 'terminal_state', terminal: { ...t.info }, closed: false });
        return;
      }
      this.print(t, `\r\n${line.startsWith('echo ') ? `${line.slice(5)}\r\n` : ''}${this.prompt(t)}`);
    }
  }
}
