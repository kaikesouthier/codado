/** The mock daemon's agent types: the built-in ones, two of the user's, one waiting in tidepool-web. */
import { ProtocolError } from '../protocol/schemas';
import type { AgentType, AgentTypeView, Command } from '../protocol/types';

type AgentTypeCommand = Extract<Command, { type: 'list_agent_types' | 'save_agent_type' | 'delete_agent_type' | 'trust_agent_type' }>;

export function isAgentTypeCommand(cmd: Command): cmd is AgentTypeCommand {
  return cmd.type === 'list_agent_types' || cmd.type === 'save_agent_type' || cmd.type === 'delete_agent_type' || cmd.type === 'trust_agent_type';
}

const READ = ['read', 'file_outline', 'grep', 'glob', 'list', 'git', 'web_search', 'webfetch', 'canvas'];
const ALL = [...READ, 'write', 'edit', 'shell', 'job_output', 'job_kill', 'todo', 'task', 'browser', 'desktop'];
const USER_DIR = 'C:\\Users\\alice\\AppData\\Roaming\\codado\\agents';
/** The only project that has types. */
const PROJECT = 'tidepool-web';

const builtIn = (name: string, description: string, result: string[], over: Partial<AgentType> = {}): AgentTypeView => ({
  name, description, base: 'general', result, instructions: `You are a ${name}. (The real text comes with the daemon.)`, ...over, source: 'built_in', state: 'active',
});

export class MockAgentTypes {
  types: AgentTypeView[] = [
    { name: 'general', description: 'Any work, with every tool', base: 'general', source: 'built_in', state: 'active' },
    { name: 'explore', description: 'Looks things up in the project or on the web, changes nothing', base: 'explore', source: 'built_in', state: 'active' },
    builtIn('builder', 'Writes or changes code for a part that is clear, and proves it works', ['what changed', 'checks', 'open']),
    builtIn('fixer', 'Finds the cause of a bug or a failing test, and repairs it', ['cause', 'fix', 'proof']),
    builtIn('designer', 'Makes screens, pages and pictures, and looks at them until they are right', ['files', 'looked at', 'open']),
    builtIn('writer', 'Writes documents, pages and texts for people to read', ['files', 'sources', 'open']),
    builtIn('researcher', 'Answers a question from the web and documents, with sources', ['answer', 'sources', 'unsure'], { base: 'explore' }),
    builtIn('analyst', 'Works with data: tables, logs, numbers', ['answer', 'method', 'limits']),
    builtIn('tester', 'Uses the result like a person would, and reports what breaks', ['verdict', 'tried', 'problems']),
    builtIn('reviewer', 'Checks finished code or plans for mistakes, without changing them', ['verdict', 'findings', 'checked'], { base: 'explore', effort: 'high' }),
    builtIn('fact-checker', 'Checks what a text claims against its sources', ['verdict', 'claims', 'sources'], { base: 'explore' }),
    builtIn('editor', 'Makes a text clear and right without changing what it says', ['what changed', 'questions']),
    {
      name: 'pt-reviewer', description: 'Checks Portuguese texts for a Brazilian tone', base: 'explore', models: ['glm/glm-5.3'], result: ['verdict', 'findings'],
      limits: { usd: 0.5 }, instructions: 'Read each text aloud in your head.\n\n- Flag words nobody in Brazil says.\n- Give the sentence you would write instead.',
      source: 'user', state: 'active', path: `${USER_DIR}\\pt-reviewer.md`, fingerprint: 'f1',
    },
    { name: 'release-notes', description: '', base: 'general', source: 'user', state: 'broken', path: `${USER_DIR}\\release-notes.md`, problem: 'a description is missing: one line that says when to use it' },
    {
      name: 'migrator', description: 'Writes and tries database migrations', base: 'general', tools: ['read', 'write', 'edit', 'shell', 'grep'], result: ['what changed', 'checks'],
      instructions: 'Every migration has a way back. Run it on the copy in `db/scratch`, never on the real one.',
      source: 'project', state: 'pending', path: 'C:\\Users\\alice\\work\\tidepool-web\\.codado\\agents\\migrator.md', fingerprint: 'p1',
    },
  ];

  handle(cmd: AgentTypeCommand): unknown {
    const inProject = !!cmd.project?.includes(PROJECT);
    if (cmd.type === 'list_agent_types') {
      const types = this.types.filter((t) => t.source !== 'project' || inProject).map((t) => ({ ...t }));
      const rank = { built_in: 0, user: 1, project: 2 };
      for (const t of types) t.overridden = t.state === 'active' && types.some((o) => o.name === t.name && o.state === 'active' && rank[o.source] > rank[t.source]);
      return { types, user_dir: USER_DIR, project_dir: inProject ? 'C:\\Users\\alice\\work\\tidepool-web\\.codado\\agents' : null, tools: [...ALL], read_tools: [...READ] };
    }
    const source = cmd.project ? 'project' : 'user';
    const at = (name: string, path?: string | null) => this.types.findIndex((t) => t.source === source && t.name === name && (!path || t.path === path));
    if (cmd.type === 'delete_agent_type') {
      const i = at(cmd.name, cmd.path);
      if (i < 0) throw new ProtocolError({ code: 'not_found', message: `there is no agent type \`${cmd.name}\`` });
      this.types.splice(i, 1);
      return {};
    }
    if (cmd.type === 'trust_agent_type') {
      const t = this.types[at(cmd.name, cmd.path)];
      if (!t) throw new ProtocolError({ code: 'not_found', message: `this project has no agent type \`${cmd.name}\`` });
      if (cmd.allow !== null && cmd.fingerprint !== t.fingerprint) throw new ProtocolError({ code: 'invalid', message: 'the file changed since you looked at it; look again, then decide' });
      t.state = cmd.allow === null ? 'pending' : cmd.allow ? 'active' : 'denied';
      return { ...t };
    }
    const t = cmd.agent_type;
    if (!t?.name) throw new ProtocolError({ code: 'invalid', message: 'an agent type needs a name' });
    const name = t.name.trim().toLowerCase().replace(/[\s_]+/g, '-');
    if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(name)) throw new ProtocolError({ code: 'invalid', message: 'the name must be 1 to 32 characters of a-z, 0-9 and -' });
    if (name !== cmd.replaces && at(name) >= 0) throw new ProtocolError({ code: 'invalid', message: `there is a type \`${name}\` already` });
    const view: AgentTypeView = { ...t, name, source, state: 'active', path: `${USER_DIR}\\${name}.md`, fingerprint: `f${this.types.length}` };
    const i = cmd.replaces ? at(cmd.replaces, cmd.path) : -1;
    if (i >= 0) this.types[i] = view;
    else this.types.push(view);
    return { ...view };
  }
}
