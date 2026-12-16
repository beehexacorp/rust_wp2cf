// Screenshot helper for `wp2cf compare` — the one Node piece (no Rust browser driver). Usage: node shot.mjs jobs.json
// jobs.json = [{url, width, height, ua, out}]. Scrolls the page (lazy-loaded images), freezes animations, full-page PNG
// clipped to 5000px. Writes {out, ok, height} lines as JSON to stdout.
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { createRequire } from 'node:module';
import { execSync } from 'node:child_process';
const require = createRequire(import.meta.url);
const here = path.dirname(new URL(import.meta.url).pathname);
const tryPaths = [here, path.join(here, '..'), path.join(os.homedir(), '.claude/skills/wp2cf'), (() => { try { return execSync('npm root -g').toString().trim(); } catch { return null; } })()].filter(Boolean);
let chromium;
for (const p of tryPaths) { try { ({ chromium } = require(require.resolve('playwright', { paths: [p, path.join(p, 'node_modules')] }))); break; } catch {} }
if (!chromium) { console.error('playwright not found'); process.exit(3); }
const jobs = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
const browser = await chromium.launch();
const ctxs = new Map();
const res = [];
for (const j of jobs) {
  const key = `${j.width}|${j.ua || ''}`;
  if (!ctxs.has(key)) ctxs.set(key, await browser.newContext({ viewport: { width: j.width, height: 900 }, deviceScaleFactor: 1, userAgent: j.ua || undefined }));
  const page = await ctxs.get(key).newPage();
  try {
    await page.goto(j.url, { waitUntil: 'networkidle', timeout: 45000 }).catch(() => page.goto(j.url, { waitUntil: 'load', timeout: 45000 }));
    await page.evaluate(async () => { for (let y = 0; y < Math.min(document.body.scrollHeight, 5000); y += 600) { window.scrollTo(0, y); await new Promise((r) => setTimeout(r, 120)); } window.scrollTo(0, 0); });
    await page.addStyleTag({ content: '*,*::before,*::after{animation:none!important;transition:none!important;caret-color:transparent!important}' });
    await page.waitForTimeout(600);
    const h = await page.evaluate(() => document.documentElement.scrollHeight);
    const buf = await page.screenshot({ fullPage: true, clip: { x: 0, y: 0, width: j.width, height: Math.min(h, 5000) } });
    fs.writeFileSync(j.out, buf);
    res.push({ out: j.out, ok: true, height: Math.min(h, 5000) });
  } catch (e) { res.push({ out: j.out, ok: false, error: String(e.message).slice(0, 120) }); }
  finally { await page.close(); }
}
await browser.close();
console.log(JSON.stringify(res));
