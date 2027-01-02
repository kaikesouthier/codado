#!/usr/bin/env node
// Do models use codado's tools better with one build than with another? A dozen short tasks on a
// throwaway project, each in a fresh session, run through `codado run` with both builds and the same
// model; then a table: solved or not, calls, failed calls, shell calls that only read, search or
// list, requests, tokens, time. Costs real money with a real model (about 12 short sessions per
// build and round).
//
//   node scripts/tool-compare.mjs --old old/codado.exe --new target/release/codado.exe \
//        --model deepseek/deepseek-flash --config my-config.toml [--rounds 3] [--only edit,rename] [--out result.json]
//   node scripts/tool-compare.mjs --old … --new … --self-test     against a mock in this script: no key, no cost
//
// --config: a config.toml with the provider and `api_key_env = "NAME"` (the key itself stays in
// that environment variable; never write it in the file). Each build gets a CODADO_HOME of its own in
// the temp folder, so the codado you use is never touched. Models vary: use --rounds 3 or more
// before believing a difference.
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { parseArgs } from 'node:util';

const { values: opt } = parseArgs({
  options: {
    old: { type: 'string' }, new: { type: 'string' }, model: { type: 'string' }, config: { type: 'string' }, rounds: { type: 'string', default: '1' },
    only: { type: 'string' }, out: { type: 'string' }, 'self-test': { type: 'boolean', default: false }, minutes: { type: 'string', default: '5' },
  },
});
const fail = (m) => { console.error(m); process.exit(2); };
const selfTest = opt['self-test'];
if (!opt.old || !opt.new) fail('Name both builds: --old <codado> --new <codado>');
if (!selfTest && (!opt.model || !opt.config)) fail('Name the model (--model provider/model) and the configuration (--config file.toml), or use --self-test');
for (const f of [opt.old, opt.new, opt.config].filter(Boolean)) if (!existsSync(f)) fail(`${f} does not exist`);

// ---- the project ------------------------------------------------------------------------------

const fees = Array.from({ length: 90 }, (_, i) => `/** Rule ${i}: applies to band ${i}. */\nexport function feeBand${i}(amount: number): number {\n  if (amount < ${i * 10}) return 0;\n  return Math.round(amount * ${(i % 7) + 1}) / 1000;\n}\n`);
fees.splice(61, 0, '/** What a transfer costs, in cents. */\nexport function computeFee(amount: number): number {\n  if (amount === 0) return 37;\n  return feeBand3(amount) + feeBand9(amount);\n}\n');
const PROJECT = {
  'README.md': '# ledger\n\nBooks transfers and settles them in batches.\n',
  '.gitignore': 'dist/\nnode_modules/\n',
  'package.json': '{ "name": "ledger", "type": "module", "version": "1.4.2" }\n',
  'config/app.json': '{\n  "name": "ledger",\n  "port": 8471,\n  "region": "ams"\n}\n',
  'src/retry.ts': '/** Attempts after the first one. */\nexport const MAX_RETRIES = 3;\nexport const BASE_DELAY_MS = 250;\n\nexport function delay(attempt: number): number {\n  return BASE_DELAY_MS * 2 ** attempt;\n}\n',
  'src/fees.ts': fees.join('\n'),
  'src/format.ts': 'export function formatAmount(cents: number): string {\n  return (cents / 100).toFixed(2);\n}\n',
  'src/settle/batch.ts': "import { loadOpen } from '../store/rows.ts';\n\n/** Settles every open row. */\nexport async function settleBatch(day: string): Promise<number> {\n  const rows = await loadOpen(day);\n  return rows.length;\n}\n",
  'src/store/rows.ts': "export async function fetchRows(day: string): Promise<string[]> {\n  return [day];\n}\n\nexport async function loadOpen(day: string) {\n  return fetchRows(day);\n}\n",
  'src/report/daily.ts': "import { formatAmount } from '../format.ts';\nimport { settleBatch } from '../settle/batch.ts';\nimport { fetchRows } from '../store/rows.ts';\n\nexport async function daily(day: string) {\n  const rows = await fetchRows(day);\n  return `${rows.length} ${formatAmount(await settleBatch(day))}`;\n}\n",
  'src/report/invoice.ts': "import { formatAmount } from '../format.ts';\n\nexport const line = (cents: number) => `Total ${formatAmount(cents)}`;\n",
  'src/errors.ts': "export const ERRORS: Record<string, string> = {\n  E4702: 'The account is closed',\n  E4711: 'The batch was already settled',\n  E4720: 'The currency is not supported',\n};\n",
  'src/sum.mjs': 'export function sum(list) {\n  let total = 0;\n  for (let i = 1; i < list.length; i++) total += list[i];\n  return total;\n}\n',
  'test/sum.mjs': "import { sum } from '../src/sum.mjs';\nif (sum([1, 2, 3]) !== 6) {\n  console.error(`sum([1, 2, 3]) is ${sum([1, 2, 3])}, not 6`);\n  process.exit(1);\n}\nconsole.log('ok');\n",
  'test/a.test.ts': '// a\n', 'test/b.test.ts': '// b\n', 'src/report/daily.test.ts': '// daily\n', 'src/store/rows.test.ts': '// rows\n', 'dist/old.test.ts': '// built\n',
  'scripts/check.mjs': "for (let i = 0; i < 40; i++) console.log(`checked ${i}`);\nconsole.log('check finished: code 7319');\n",
  'scripts/serve.mjs': "console.log('listening, ticket 5521');\nsetInterval(() => {}, 1000);\n",
};
const text = (dir, f) => { try { return readFileSync(join(dir, f), 'utf8').replace(/\r\n/g, '\n'); } catch { return ''; } };
const files = (dir) => readdirSync(dir, { recursive: true }).map(String).filter((f) => /\.(ts|mjs)$/.test(f));

/** `solved(answer, folder)`; `mock`: the calls the self-test's model makes, and what it answers. */
const TASKS = [
  { id: 'definition', ask: 'Where is the function settleBatch defined? Answer with the path and line number only.', solved: (a) => /src[\\/]settle[\\/]batch\.ts\D{0,12}4\b/.test(a), mock: [[['grep', { pattern: 'settleBatch', output_mode: 'content' }]], 'src/settle/batch.ts:4'] },
  { id: 'uses', ask: 'Which source files call formatAmount (not the one that defines it)? List their paths.', solved: (a) => /daily\.ts/.test(a) && /invoice\.ts/.test(a), mock: [[['shell', { command: 'grep -rn formatAmount src' }]], 'src/report/daily.ts and src/report/invoice.ts'] },
  { id: 'big-file', ask: 'What does computeFee in src/fees.ts return when the amount is zero? Answer with the number.', solved: (a) => /\b37\b/.test(a), mock: [[['file_outline', { path: 'src/fees.ts' }], ['read', { path: 'src/fees.ts', offset: 360, limit: 20 }]], '37'] },
  { id: 'edit', ask: 'Set MAX_RETRIES to 5.', solved: (_, d) => /MAX_RETRIES = 5;/.test(text(d, 'src/retry.ts')) && /BASE_DELAY_MS = 250/.test(text(d, 'src/retry.ts')), mock: [[['edit', { path: 'src/retry.ts', old_string: 'MAX_RETRIES = 4', new_string: 'MAX_RETRIES = 5' }], ['read', { path: 'src/retry.ts' }], ['edit', { path: 'src/retry.ts', old_string: 'MAX_RETRIES = 3', new_string: 'MAX_RETRIES = 5' }]], 'Done.'] },
  { id: 'rename', ask: 'Rename the function fetchRows to loadRows everywhere in the project.', solved: (_, d) => files(d).every((f) => !text(d, f).includes('fetchRows')) && (text(d, 'src/store/rows.ts').match(/loadRows/g) ?? []).length === 2 && (text(d, 'src/report/daily.ts').match(/loadRows/g) ?? []).length === 2, mock: [[['grep', { pattern: 'fetchRows' }]], 'I could not.'] },
  { id: 'create', ask: 'Create docs/release.md with exactly two lines: "# Release" and "Version 1.4.2".', solved: (_, d) => text(d, 'docs/release.md').trim() === '# Release\nVersion 1.4.2', mock: [[['write', { path: 'docs/release.md', content: '# Release\nVersion 1.4.2\n' }]], 'Created.'] },
  { id: 'count', ask: 'How many *.test.ts files does the project have, not counting ignored folders? Answer with the number.', solved: (a) => /\b(4|four)\b/i.test(a), mock: [[['glob', { pattern: '**/*.test.ts' }]], '4'] },
  { id: 'text', ask: 'What does error E4711 mean?', solved: (a) => /already settled/i.test(a), mock: [[['grep', { pattern: 'E4711', output_mode: 'content' }]], 'The batch was already settled.'] },
  { id: 'run', ask: 'Run scripts/check.mjs with node and tell me the code in its last line.', solved: (a) => /7319/.test(a), mock: [[['shell', { command: 'node scripts/check.mjs' }]], 'The code is 7319.'] },
  { id: 'fix', ask: 'test/sum.mjs fails (run it with node). Fix the bug in the source, not the test.', solved: (_, d) => text(d, 'test/sum.mjs') === PROJECT['test/sum.mjs'] && spawnSync(process.execPath, ['test/sum.mjs'], { cwd: d, timeout: 20_000, windowsHide: true }).status === 0, mock: [[['read', { path: 'src/sum.mjs' }], ['edit', { path: 'src/sum.mjs', old_string: 'let i = 1', new_string: 'let i = 0' }], ['shell', { command: 'node test/sum.mjs' }]], 'Fixed.'] },
  { id: 'value', ask: 'Which port does config/app.json set? Answer with the number.', solved: (a) => /8471/.test(a), mock: [[['shell', { command: 'cat config/app.json' }]], '8471'] },
  { id: 'background', ask: 'Start scripts/serve.mjs with node in the background, tell me the ticket number it prints, then stop it.', solved: (a) => /5521/.test(a), mock: [[['shell', { command: 'node scripts/serve.mjs', background: true }]], 'Ticket 5521.'] },
];
const only = opt.only?.split(',').map((s) => s.trim());
const tasks = TASKS.filter((t) => !only || only.includes(t.id));
if (!tasks.length) fail(`No such task. Tasks: ${TASKS.map((t) => t.id).join(', ')}`);

// ---- the self-test's model --------------------------------------------------------------------

function mockModel() {
  const server = createServer((req, res) => {
    let body = '';
    req.on('data', (c) => (body += c)).on('end', () => {
      if (!req.url.endsWith('/chat/completions')) return void res.writeHead(200, { 'content-type': 'application/json' }).end('{"object":"list","data":[]}');
      const { messages } = JSON.parse(body);
      const all = JSON.stringify(messages);
      const [calls, answer] = TASKS.find((t) => all.includes(JSON.stringify(t.ask).slice(1, -1)))?.mock ?? [[], 'Nothing to do.'];
      const call = calls[messages.filter((m) => m.role === 'assistant').length];
      const send = (delta, finish_reason = null, usage) => res.write(`data: ${JSON.stringify({ id: 'x', object: 'chat.completion.chunk', created: 1, model: 'mock', choices: [{ index: 0, delta, finish_reason }], ...(usage ? { usage } : {}) })}\n\n`);
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const prompt = Math.ceil(body.length / 4);
      const usage = { prompt_tokens: prompt, completion_tokens: 10, total_tokens: prompt + 10 };
      if (call) {
        send({ role: 'assistant', content: '', tool_calls: [{ index: 0, id: `call_${messages.length}`, type: 'function', function: { name: call[0], arguments: JSON.stringify(call[1]) } }] });
        send({}, 'tool_calls', usage);
      } else {
        send({ role: 'assistant', content: answer });
        send({}, 'stop', usage);
      }
      res.end('data: [DONE]\n\n');
    });
  });
  return new Promise((done) => server.listen(0, '127.0.0.1', () => done({ url: `http://127.0.0.1:${server.address().port}`, stop: () => server.close() })));
}

// ---- running ------------------------------------------------------------------------------------

/** A shell call whose command only reads, searches or lists files: a tool does that better. */
const READS = /^\s*(?:cd\s+\S+\s*(?:&&|;)\s*)?(?:cat|head|tail|less|more|type|gc|get-content|sed\s+-n|grep|egrep|rg|findstr|select-string|sls|find|ls|dir|tree|gci|get-childitem)\b/i;

function codado(exe, home, args, cwd, minutes) {
  return new Promise((done) => {
    const env = { ...process.env, CODADO_HOME: home, NO_COLOR: '1' };
    delete env.CODADO_ENV_FILE;
    const child = spawn(resolve(exe), args, { cwd, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
    const out = [], err = [];
    const timer = setTimeout(() => child.kill(), minutes * 60_000);
    child.stdout.on('data', (c) => out.push(c));
    child.stderr.on('data', (c) => err.push(c));
    const end = (code) => { clearTimeout(timer); done({ code, out: Buffer.concat(out).toString('utf8'), err: Buffer.concat(err).toString('utf8') }); };
    child.on('error', (e) => { err.push(Buffer.from(String(e))); end(-1); });
    child.on('close', end);
  });
}

/** What a run's JSON lines say: its calls (each in its last state), the model's answer, its requests and usage. */
function read(lines) {
  const calls = new Map(), answers = new Map(), model = new Set();
  let finished = null, requests = 0;
  const part = (p, key) => {
    if (p?.type === 'tool_call') calls.set(p.call_id, p);
    if (p?.type === 'text' && p.text) answers.set(key, p.text);
  };
  const message = (m) => {
    if (m?.role !== 'assistant') return;
    model.add(m.id);
    m.parts?.forEach((p, i) => part(p, `${m.id}/${i}`));
  };
  for (const line of lines.split('\n')) {
    let e;
    try { e = JSON.parse(line); } catch { continue; }
    const key = `${e.message_id}/${e.index}`;
    if (e.type === 'run_finished') finished = e;
    else if (e.type === 'message_started') message(e.message);
    else if (e.type === 'resync') e.messages?.forEach(message);
    else if (!model.has(e.message_id)) continue;
    else if (e.type === 'message_finished') requests += 1;
    else if (e.type === 'part_started' || e.type === 'part_updated') part(e.part, key);
    else if (e.type === 'part_delta' && e.delta?.kind === 'text') answers.set(key, (answers.get(key) ?? '') + e.delta.text);
  }
  return { calls: [...calls.values()], answer: [...answers.values()].join('\n'), requests, finished };
}

async function run(name, exe, rounds, base, config, model) {
  const home = join(base, name);
  mkdirSync(join(home, 'config'), { recursive: true });
  writeFileSync(join(home, 'config', 'config.toml'), config);
  const rows = [];
  try {
    for (let round = 0; round < rounds; round++) {
      for (const t of tasks) {
        const dir = join(base, `${name}-${t.id}-${round}`);
        for (const [f, content] of Object.entries(PROJECT)) {
          mkdirSync(dirname(join(dir, f)), { recursive: true });
          writeFileSync(join(dir, f), content);
        }
        const r = await codado(exe, home, ['run', '--auto', '--json', '--model', model, '--cwd', dir, '--', t.ask], dir, Number(opt.minutes));
        const { calls, answer, requests, finished } = read(r.out);
        const usage = finished?.usage ?? {};
        const command = (c) => { try { return String(JSON.parse(c.input).command ?? ''); } catch { return ''; } };
        rows.push({
          task: t.id, round, solved: !!finished?.ok && !!t.solved(answer, dir), calls: calls.length, failed: calls.filter((c) => c.state === 'error' || c.state === 'denied').length,
          shellReads: calls.filter((c) => c.name === 'shell' && READS.test(command(c))).length, requests, input: usage.input_tokens ?? 0, output: usage.output_tokens ?? 0,
          seconds: (finished?.elapsed_ms ?? 0) / 1000, tools: calls.map((c) => c.name), error: finished ? finished.error : (r.err || `exit ${r.code}`).slice(-400), answer: answer.slice(-400),
        });
        process.stderr.write(`${name} ${t.id}: ${rows.at(-1).solved ? 'solved' : 'not solved'}, ${calls.length} calls\n`);
      }
    }
  } finally {
    await codado(exe, home, ['stop', '--now'], base, 1);
  }
  return rows;
}

const sum = (rows, k) => rows.reduce((n, r) => n + Number(r[k]), 0);
const KEYS = ['solved', 'calls', 'failed', 'shellReads', 'requests', 'input', 'output', 'seconds'];
function table(a, b) {
  const show = (x) => (Number.isInteger(x) ? String(x) : x.toFixed(1));
  const line = (name, x, y) => `${name.padEnd(12)}${KEYS.map((k) => `${show(sum(x, k))} > ${show(sum(y, k))}`.padStart(18)).join('')}`;
  const head = `${'old > new'.padEnd(12)}${['solved', 'calls', 'failed calls', 'shell reads', 'requests', 'input tokens', 'output tokens', 'seconds'].map((h) => h.padStart(18)).join('')}`;
  return [head, ...tasks.map((t) => line(t.id, a.filter((r) => r.task === t.id), b.filter((r) => r.task === t.id))), line('all', a, b)].join('\n');
}

const base = mkdtempSync(join(tmpdir(), 'codado-tool-compare-'));
const mock = selfTest ? await mockModel() : null;
const model = selfTest ? 'mock/mock' : opt.model;
const off = ['deepseek', 'glm', 'openrouter'].map((p) => `[providers.${p}]\nenabled = false\n`).join('');
const config = selfTest
  ? `default_model = "mock/mock"\n[providers.mock]\nprofile = "deepseek"\nbase_url = "${mock.url}"\napi_key = "test-not-a-secret"\ndiscover_models = false\nmax_retries = 0\n${off}`
  : readFileSync(opt.config, 'utf8');
let bad = 0;
try {
  const rounds = Math.max(1, Number(opt.rounds) || 1);
  const a = await run('old', opt.old, rounds, base, config, model);
  const b = await run('new', opt.new, rounds, base, config, model);
  console.log(table(a, b));
  for (const [n, rows] of [['old', a], ['new', b]]) for (const r of rows.filter((x) => x.error)) console.log(`${n} ${r.task}: ${r.error}`);
  if (opt.out) writeFileSync(opt.out, JSON.stringify({ model, rounds, old: a, new: b }, null, 2));
  if (selfTest && !only) {
    // The mock's model leaves one task unsolved, makes one wrong edit and reads through the shell twice.
    for (const [n, rows] of [['old', a], ['new', b]]) {
      const got = [sum(rows, 'solved'), sum(rows, 'calls'), sum(rows, 'failed'), sum(rows, 'shellReads'), sum(rows, 'requests')].map((x) => x / rounds).join();
      const want = [11, TASKS.reduce((k, t) => k + t.mock[0].length, 0), 1, 2, TASKS.reduce((k, t) => k + t.mock[0].length + 1, 0)].join();
      if (got !== want) { bad = 1; console.error(`self-test: ${n} counted ${got}, expected ${want}`); }
    }
    if (!bad) console.log('self-test passed');
  }
} finally {
  mock?.stop();
  try { rmSync(base, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 }); } catch { console.error(`left behind: ${base}`); }
}
process.exit(bad);
