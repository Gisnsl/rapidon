// H6: Playwright connectOverCDP against RAPIDON's CDP endpoint.
// Usage: node tests/round5_f_playwright_test.mjs <driver-binary>
// Playwright is resolved from PLAYWRIGHT_PATH or the workspace
// tools install; absence is reported, not faked.
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';

const driverBin = process.argv[2];
if (!driverBin) { console.error('usage: driver binary required'); process.exit(2); }

let chromium;
try {
  const require = createRequire(import.meta.url);
  const candidates = [
    process.env.PLAYWRIGHT_PATH,
    '/home/hatch/workspace/tools/npm-global/lib/node_modules/playwright',
    'playwright',
    'playwright-core',
  ].filter(Boolean);
  let lastError;
  for (const candidate of candidates) {
    try { ({ chromium } = require(candidate)); break; }
    catch (e) { lastError = e; }
  }
  if (!chromium) throw lastError;
} catch (e) {
  console.log(`PLAYWRIGHT-UNAVAILABLE ${e.message}`);
  process.exit(3);
}

const origin = createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'text/html' });
  res.end('<!doctype html><title>pw</title><h1 id=h>playwright</h1>');
});
await new Promise(r => origin.listen(0, '127.0.0.1', r));
const originPort = origin.address().port;

const driverPort = 19000 + Math.floor(Math.random() * 2000);
const driver = spawn(driverBin,
  ['--port', String(driverPort), '--allow-private-network'],
  { stdio: ['ignore', 'pipe', 'pipe'] });
let driverLog = '';
driver.stdout.on('data', d => { driverLog += d; });
driver.stderr.on('data', d => { driverLog += d; });

async function waitStatus() {
  for (let i = 0; i < 200; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${driverPort}/status`);
      if (r.ok) return;
    } catch {}
    await new Promise(r => setTimeout(r, 50));
  }
  throw new Error('driver did not start: ' + driverLog);
}

let exitCode = 0;
try {
  await waitStatus();
  // Create a WebDriver session, then attach Playwright over CDP
  // to the SAME session (H1).
  const created = await (await fetch(
    `http://127.0.0.1:${driverPort}/session`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ capabilities: { alwaysMatch: {} } }),
    })).json();
  const sessionId = created.value.sessionId;
  const cdpUrl = created.value.capabilities['rapidon:cdpUrl'];
  console.log('session', sessionId, 'cdp', cdpUrl);
  const browser = await chromium.connectOverCDP(
    `http://127.0.0.1:${driverPort}`);
  console.log('PLAYWRIGHT-CONNECTED contexts=',
    browser.contexts().length);
  const context = browser.contexts()[0] || await browser.newContext();
  const page = context.pages()[0] || await context.newPage();
  await page.goto(`http://127.0.0.1:${originPort}/`);
  const title = await page.title();
  const text = await page.textContent('#h');
  console.log('PLAYWRIGHT-PAGE title=', title, 'h1=', text);
  if (title !== 'pw' || text !== 'playwright') {
    console.log('PLAYWRIGHT-FAIL page content mismatch');
    exitCode = 1;
  } else {
    console.log('PLAYWRIGHT-OK');
  }
  await browser.close().catch(() => {});
  await fetch(`http://127.0.0.1:${driverPort}/session/${sessionId}`,
    { method: 'DELETE' }).catch(() => {});
} catch (e) {
  console.log('PLAYWRIGHT-FAIL', e.message);
  console.log(driverLog.slice(-2000));
  exitCode = 1;
} finally {
  driver.kill('SIGTERM');
  origin.close();
}
process.exit(exitCode);
