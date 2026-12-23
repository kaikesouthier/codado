// Renders the README artwork in docs/art/src/*.html to PNGs in docs/art/ at 2x: a dark and a light
// version of each, except the hero, which is one picture (hero.png) and the social preview.
//
//   node docs/art/src/render.mjs [name...]        # all pages, or only the named ones
//
// Needs `npm ci` in apps/desktop (playwright-core and the fonts come from there) and a Chromium-based
// browser: CODADO_ART_BROWSER=<path to chrome/msedge>, else the Chromium Playwright installed.
// Each page sizes itself: the element `.canvas` is what gets captured.
import { createRequire } from 'node:module';
import { readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(resolve(here, '../../../apps/desktop/package.json'));
const { chromium } = require('playwright-core');

const wanted = process.argv.slice(2);
const pages = readdirSync(here).filter((f) => f.endsWith('.html') && (!wanted.length || wanted.includes(f.replace(/\.html$/, ''))));
const exe = process.env.CODADO_ART_BROWSER;
const browser = await chromium.launch(exe ? { executablePath: exe } : {});
for (const file of pages) {
  const name = file.replace(/\.html$/, '');
  const versions =
    name === 'hero'
      ? [['hero', '', 2], ['social-preview', '?size=social', 1]]
      : ['dark', 'light'].map((theme) => [`${name}-${theme}`, `?theme=${theme}`, 2]);
  for (const [target, query, scale] of versions) {
    const page = await browser.newPage({ viewport: { width: 1400, height: 1000 }, deviceScaleFactor: scale });
    await page.goto(pathToFileURL(join(here, file)).href + query);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(300);
    const out = resolve(here, '..', `${target}.png`);
    await page.locator('.canvas').screenshot({ path: out, omitBackground: true });
    console.log('wrote', out);
    await page.close();
  }
}
await browser.close();
