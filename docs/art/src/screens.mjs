// Takes the README's screenshots and its demo recording from the desktop app in demo mode (the mock
// daemon: no key, no network), so both can be refreshed whenever the design changes.
//
//   npm --prefix apps/desktop run build
//   node docs/art/src/screens.mjs [shots|demo]     # both by default
//
// Writes docs/art/screenshots/*.png and docs/art/demo.webp (that one needs Python with Pillow).
// CODADO_ART_BROWSER names a Chromium-based browser, else Playwright's own is used.
import { execFileSync } from 'node:child_process';
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '../../..');
const dist = process.env.CODADO_ART_DIST ?? join(root, 'apps/desktop/dist');
const { chromium } = createRequire(join(root, 'apps/desktop/package.json'))('playwright-core');
const { version } = JSON.parse(readFileSync(join(root, 'apps/desktop/package.json'), 'utf8'));
const what = process.argv[2] ?? 'all';

// ---------------------------------------------------------------------------------------------
// The built page, with demo data that fits a README: this version, every provider working, a local
// one as well, and an edit that belongs to the demo's request.
const REPLACE = [
  [/0\.4\.2-mock/g, version],
  [/(provider|id):([`"'])glm\2,profile:([`"'])glm\3([^}]*?)rate_limited_until:[^,]+,last_error:\{[^}]*\}/g, '$1:"glm",profile:"glm"$4rate_limited_until:null,last_error:null'],
  [/profile:([`"'])openrouter\1,has_api_key:!0,connected:!1,latency_ms:null,rate_limited_until:null,last_error:\{[^}]*\}/g, 'profile:"openrouter",has_api_key:!0,connected:!0,latency_ms:310,rate_limited_until:null,last_error:null'],
  [/const EMPTY = \[\];/g, 'const FLUSH = "every token";'],
  [/const EMPTY: readonly string\[\] = Object\.freeze\(\[\]\);/g, 'const FLUSH = "every frame";'],
  [/export const VERSION = 2;/g, 'const MAX_PENDING = 4096;'],
  // Projects on another computer are not a feature yet.
  [/ssh:\/\/build-01\/srv\/ledger-api/g, 'C:/Users/alice/work/ledger-api'],
  [/Tool card states \(fixture\)/g, 'Paste images on Linux'],
];
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2', '.svg': 'image/svg+xml', '.png': 'image/png' };
const hits = new Map();
const server = createServer((req, res) => {
  const wanted = join(dist, decodeURIComponent(new URL(req.url, 'http://x').pathname));
  const file = existsSync(wanted) && statSync(wanted).isFile() ? wanted : join(dist, 'index.html');
  res.setHeader('content-type', TYPES[extname(file)] ?? 'application/octet-stream');
  if (extname(file) !== '.js') return createReadStream(file).pipe(res);
  let text = readFileSync(file, 'utf8');
  for (const [from, to] of REPLACE) text = text.replace(from, (...m) => (hits.set(from, true), m[0].replace(new RegExp(from.source), to)));
  res.end(text);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${server.address().port}`;
const exe = process.env.CODADO_ART_BROWSER;
const browser = await chromium.launch(exe ? { executablePath: exe } : {});

async function open({ scenario = 'main', theme = 'dark', query = '&stream=0', width = 1440, height = 900, scale = 2 }) {
  const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: scale, colorScheme: theme });
  await page.goto(`${base}/?mock=1&platform=win32&theme=${theme}&scenario=${scenario}${query}`);
  await page.getByRole('navigation', { name: 'Session list' }).waitFor();
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(500);
  // The project's MCP notice is not what these pictures are about.
  await page.getByRole('button', { name: 'Not now' }).first().click({ timeout: 500 }).catch(() => {});
  await page.waitForTimeout(200);
  return page;
}

async function shots() {
  const out = join(here, '..', 'screenshots');
  const shot = async (name, options, act) => {
    const page = await open(options);
    if (act) await act(page);
    await page.mouse.move(5, 5);
    await page.waitForTimeout(350);
    await page.screenshot({ path: join(out, `${name}.png`) });
    console.log('wrote', name);
    await page.close();
  };
  const picker = async (page) => {
    await page.keyboard.press('Control+m');
    await page.waitForTimeout(400);
  };
  for (const theme of ['dark', 'light']) {
    const tail = theme === 'light' ? '-light' : '';
    await shot(`session${tail}`, { scenario: 'permission', theme });
    await shot(`models${tail}`, { scenario: 'empty', theme }, picker);
  }
}

async function demo() {
  const page = await open({ scenario: 'empty', query: '&speed=0.32', width: 1280, height: 800, scale: 1 });
  // A pointer, so the clicks can be followed.
  await page.evaluate(() => {
    const el = document.createElement('div');
    el.id = 'pointer';
    el.style.cssText = 'position:fixed;z-index:99999;left:0;top:0;width:26px;height:26px;pointer-events:none;transition:transform .55s cubic-bezier(.3,.7,.2,1);transform:translate(900px,640px);filter:drop-shadow(0 2px 3px rgba(0,0,0,.5))';
    el.innerHTML = '<svg viewBox="0 0 24 24" width="26" height="26"><path d="M5 2.5 19 13l-6.3.9L9.4 20z" fill="#fff" stroke="#191816" stroke-width="1.4" stroke-linejoin="round"/></svg>';
    document.body.append(el);
  });
  const click = async (target) => {
    const box = await target.boundingBox();
    const [x, y] = [box.x + box.width * 0.5, box.y + box.height * 0.6];
    await page.evaluate(([px, py]) => (document.getElementById('pointer').style.transform = `translate(${px - 5}px,${py - 3}px)`), [x, y]);
    await page.waitForTimeout(700);
    await page.mouse.click(x, y);
  };
  const frames = [];
  const cdp = await page.context().newCDPSession(page);
  cdp.on('Page.screencastFrame', ({ data, metadata, sessionId }) => {
    frames.push([metadata.timestamp, data]);
    void cdp.send('Page.screencastFrameAck', { sessionId }).catch(() => {});
  });
  await cdp.send('Page.startScreencast', { format: 'png', everyNthFrame: 1 });

  const box = page.getByRole('textbox', { name: 'Message', exact: true }).first();
  await click(box);
  await page.keyboard.type('Stop re-rendering the whole app on every token', { delay: 34 });
  await page.waitForTimeout(350);
  await click(page.getByRole('button', { name: /^Model: / }).first());
  await page.waitForTimeout(900);
  await page.keyboard.type('flash', { delay: 90 });
  await page.waitForTimeout(900);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(500);
  await box.focus();
  await page.keyboard.press('Enter');
  const allow = page.getByRole('button', { name: /^Allow once/ }).first();
  await allow.waitFor({ timeout: 60_000 });
  await page.waitForTimeout(1100);
  await click(allow);
  await page.getByText('Done. The change is in place.').waitFor({ timeout: 30_000 });
  await page.waitForTimeout(2200);
  await cdp.send('Page.stopScreencast');
  await page.close();

  const dir = mkdtempSync(join(tmpdir(), 'codado-demo-'));
  mkdirSync(dir, { recursive: true });
  frames.forEach(([, data], i) => writeFileSync(join(dir, `${String(i).padStart(5, '0')}.png`), Buffer.from(data, 'base64')));
  writeFileSync(join(dir, 'times.json'), JSON.stringify(frames.map(([t]) => t)));
  try {
    console.log(execFileSync('python', [join(here, 'demo.py'), dir, join(here, '..', 'demo.webp')], { encoding: 'utf8' }).trim(), `(from ${readdirSync(dir).length - 1} frames)`);
  } finally {
    if (process.env.CODADO_ART_KEEP) console.log('frames kept in', dir);
    else rmSync(dir, { recursive: true, force: true });
  }
}

try {
  if (what !== 'demo') await shots();
  if (what !== 'shots') await demo();
  for (const [from] of REPLACE) if (!hits.has(from)) console.warn('demo data not found in the build (changed?):', from);
} finally {
  await browser.close();
  server.close();
}
