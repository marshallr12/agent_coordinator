// Browser test of the Autonomy view's canary grid.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_canary_grid.mjs
//
// A fixture server stands in for the coordinator and serves `GET .../telemetry/canaries` for a frozen
// clock (2026-12-11 15:00 UTC), filtering by since_ms and paging three results at a time with `before`.
// The test requires one row per (host, harness); Missing, Failed (also when another run that day was ok,
// and "timed out" for a timeout) and Not yet cells; a pair seen only in `latest` as all Missing; days
// older than the oldest loaded result as Not loaded, never Missing, when the fetch stops with next_before
// still set; the since_ms / before / limit requests and the five-page cap; a text/symbol label and an
// accessible name on every cell; no horizontal scroll of the page at 375 px; HTML shown literally; and
// that polling and an unchanged Refresh mutate nothing. Only Node's standard library and Chrome are used.
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import net from 'node:net';

const root = resolve(import.meta.dirname, '..');
const assert = (condition, message) => { if (!condition) throw new Error(message); };
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const same = (actual, expected) => JSON.stringify(actual) === JSON.stringify(expected);

// ---- Fixture data ------------------------------------------------------------------------------
const NOW = Date.UTC(2026, 11, 11, 15, 0, 0);
const DAY = 86400000;
const TODAY_START = Math.floor(NOW / DAY) * DAY;
const SINCE = TODAY_START - 13 * DAY;
// Day index 0 is the oldest of the 14 columns (2026-11-28) and 13 is today (2026-12-11).
const DAYS = Array.from({ length: 14 }, (_, index) => new Date(SINCE + index * DAY).toISOString().slice(0, 10));
const at = (index, hour = 9) => new Date(SINCE + index * DAY + hour * 3600000).toISOString();
const actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const policy = { id: 'p1', name: 'Alpha', policy_revision: 3, review_mode: 'either', recovery_mode: 'agent', lease_seconds: 600, rules: '' };
const autonomy = { window_days: 14, finished: { count: 0, by_day: [] }, human_required: { count: 0, per_finished_task: null, by_day: [], integrator_reports: 0, parked_subjects: 0 }, parked: { count: 0, items: [] }, reviews: { submissions_reviewed: 0 }, caps: [] };
const digest = { window_hours: 24, last_read_at: null, hri: { items: [] }, proceeded_decisions: [], pending_reversible_decisions: [] };
const HTML_HOST = '<b>beta</b>', HTML_HARNESS = '<i>codex</i>', HTML_DETAIL = '<img src=x onerror="window.__xss = 1">';
let serial = 0;
const run = (host, harness, outcome, index, hour = 9, detail = '') => ({ id: `run-${String(++serial).padStart(3, '0')}`, project_id: 'p1', host, harness, outcome, duration_seconds: outcome === 'timeout' ? 600 : 42.4, detail, task_id: null, occurred_at: at(index, hour) });
const newestFirst = (items) => [...items].sort((a, b) => b.occurred_at.localeCompare(a.occurred_at) || b.id.localeCompare(a.id));
const newestPer = (items) => { const latest = new Map(); newestFirst(items).forEach((item) => { const key = `${item.host}\u0000${item.harness}`; if (!latest.has(key)) latest.set(key, item); }); return [...latest.values()]; };

// Scenario "grid": two hosts, three (host, harness) pairs. alpha/claude is ok every day but day 3 (missing),
// day 5 (ok then failed), day 7 (only a timeout) and today (no run yet). The HTML host reports on days 0, 1 and today.
const gridItems = [];
for (let index = 0; index <= 12; index++) {
  if (index === 3) continue;
  if (index === 5) { gridItems.push(run('alpha', 'claude', 'ok', 5, 8), run('alpha', 'claude', 'failed', 5, 20)); continue; }
  if (index === 7) { gridItems.push(run('alpha', 'claude', 'timeout', 7)); continue; }
  gridItems.push(run('alpha', 'claude', 'ok', index));
  if (index === 9) gridItems.push(run('alpha', 'claude', 'ok', 9, 18));
}
for (let index = 0; index <= 12; index++) gridItems.push(run('alpha', 'codex', index === 2 ? 'failed' : 'ok', index, 9, index === 2 ? HTML_DETAIL : ''));
gridItems.push(run(HTML_HOST, HTML_HARNESS, 'ok', 0), run(HTML_HOST, HTML_HARNESS, 'ok', 1), run(HTML_HOST, HTML_HARNESS, 'ok', 13, 6));
// Scenario "latest-only": a pair whose last run was before the window shows every day Missing.
const ghost = run('ghost', 'claude', 'ok', 0); ghost.occurred_at = '2026-11-10T00:00:00.000Z';
const latestOnlyItems = [run('alpha', 'claude', 'ok', 5), run('alpha', 'claude', 'ok', 6)];
// Scenario "capped": two runs a day for days 4-13 and 3 results to a page, so five pages stop with next_before set.
const cappedItems = [];
for (let index = 4; index <= 13; index++) cappedItems.push(run('alpha', 'claude', 'ok', index, 6), run('alpha', 'claude', 'ok', index, 18));
// Scenario "complete": seven results over three pages, which ends with no next_before.
const completeItems = [];
for (let index = 7; index <= 13; index++) completeItems.push(run('alpha', 'claude', 'ok', index));
const PAGE = 3;
// `page` is how many results the fixture returns at once: the first two scenarios fit one page.
const scenarios = {
  grid: { items: gridItems, extraLatest: [], page: 1000 },
  'latest-only': { items: latestOnlyItems, extraLatest: [ghost], page: 1000 },
  capped: { items: cappedItems, extraLatest: [ghost], page: PAGE },
  complete: { items: completeItems, extraLatest: [], page: PAGE },
};
let scenario = 'grid';
const canaryRequests = [];
const requests = [];

// ---- Fixture server ------------------------------------------------------------------------------
function json(response, data) {
  response.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ data }));
}
function canaries(url) {
  const since = Number(url.searchParams.get('since_ms')), before = url.searchParams.get('before');
  const { items, extraLatest, page: size } = scenarios[scenario];
  const inWindow = newestFirst(items).filter((item) => !Number.isFinite(since) || Date.parse(item.occurred_at) >= since);
  const start = before ? inWindow.findIndex((item) => item.id === before) + 1 : 0;
  const page = inWindow.slice(start, start + size);
  // As the service does, `next_before` is set whenever the page is full.
  return { project_id: 'p1', items: page, next_before: page.length === size ? page.at(-1).id : null, latest: newestPer([...items, ...extraLatest]).sort((a, b) => a.host.localeCompare(b.host) || a.harness.localeCompare(b.harness)) };
}
async function route(request, response) {
  const url = new URL(request.url, 'http://fixture.invalid');
  const path = url.pathname;
  requests.push(`${request.method} ${path}`);
  const files = { '/': ['web/index.html', 'text/html; charset=utf-8'], '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'], '/style.css': ['web/style.css', 'text/css; charset=utf-8'] };
  if (files[path]) {
    response.writeHead(200, { 'Content-Type': files[path][1], 'Cache-Control': 'no-store' });
    return response.end(await readFile(join(root, files[path][0])));
  }
  if (path === '/api/v1/me') return json(response, { actor, csrf_token: 'csrf' });
  if (path === '/api/v1/projects') return json(response, { items: projects });
  const project = path.match(/^\/api\/v1\/projects\/p1(\/.*)?$/);
  if (project) {
    const rest = project[1] || '';
    if (rest === '/orientation') return json(response, { project: policy, policy_revision: 3 });
    if (rest === '/telemetry/autonomy') return json(response, autonomy);
    if (rest === '/telemetry/cost') return json(response, { items: [], totals: { impl: {}, rev: {} }, truncated: false });
    if (rest === '/telemetry/canaries') {
      if (url.searchParams.get('limit') !== '1') canaryRequests.push(url.search);
      return json(response, canaries(url));
    }
    if (rest === '/digest') return json(response, digest);
    if (rest === '/tasks') return json(response, { items: [], next_cursor: null });
  }
  response.writeHead(404); response.end();
}

// ---- Chrome driver -------------------------------------------------------------------------------
async function unusedPort() {
  const probe = net.createServer();
  probe.listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const { port } = probe.address();
  await new Promise((done) => probe.close(done));
  return port;
}
async function waitFor(fetchUrl, predicate, description) {
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(fetchUrl);
      if (response.ok) { const value = await response.json(); if (predicate(value)) return value; }
    } catch (_) { /* Chrome is still starting. */ }
    await sleep(50);
  }
  throw new Error(`Timed out waiting for ${description}`);
}
// A frozen clock, a 5 s poll that only runs when the test calls __tick(), and a mutation recorder, as in test_ui_refresh.mjs.
const PAGE_SETUP = `
  (() => {
    const RealDate = Date, fixed = ${NOW};
    class FrozenDate extends RealDate {
      constructor(...args) { if (args.length) super(...args); else super(fixed); }
      static now() { return fixed; }
    }
    window.Date = FrozenDate;
    window.__errors = [];
    window.addEventListener('error', (event) => window.__errors.push(String(event.message)));
    window.addEventListener('unhandledrejection', (event) => window.__errors.push(String(event.reason)));
    const realSet = window.setInterval.bind(window), realClear = window.clearInterval.bind(window);
    let next = 1000000; window.__polls = new Map();
    window.setInterval = (callback, ms, ...args) => { if (ms === 5000) { const id = ++next; window.__polls.set(id, callback); return id; } return realSet(callback, ms, ...args); };
    window.clearInterval = (id) => { if (window.__polls.delete(id)) return; realClear(id); };
    window.__tick = () => { for (const callback of [...window.__polls.values()]) callback(); };
    window.__observe = (selector) => {
      const target = document.querySelector(selector);
      window.__observer?.disconnect();
      window.__records = [];
      window.__observer = new MutationObserver((list) => { window.__records.push(...list); });
      window.__observer.observe(target, { subtree: true, childList: true, attributes: true, characterData: true });
    };
    window.__drain = () => {
      window.__records.push(...window.__observer.takeRecords());
      const seen = window.__records.map((record) => record.type + ':' + (record.attributeName || '') + ' on ' + record.target.nodeName);
      window.__records = []; return seen;
    };
  })();
`;

async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-canary-grid-test-'));
  const executable = process.env.CHROME_BIN || 'chromium';
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, ['--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--window-size=1100,900', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra], { stdio: 'ignore' });
  let socket, launchError;
  chrome.on('error', (error) => { launchError = error; });
  try {
    const version = await waitFor(`http://127.0.0.1:${debugPort}/json/version`, (value) => Boolean(value.webSocketDebuggerUrl), 'headless Chrome');
    const connect = async (url) => {
      const connection = new WebSocket(url);
      await once(connection, 'open');
      let nextId = 1; const pending = new Map();
      connection.addEventListener('message', ({ data }) => { const message = JSON.parse(data); const callback = pending.get(message.id); if (callback) { pending.delete(message.id); callback(message); } });
      const send = (method, params = {}) => new Promise((resolveMessage, rejectMessage) => {
        const id = nextId++;
        const timer = setTimeout(() => { pending.delete(id); rejectMessage(new Error(`Timed out calling ${method}`)); }, 15000);
        pending.set(id, (message) => { clearTimeout(timer); message.error ? rejectMessage(new Error(message.error.message)) : resolveMessage(message.result); });
        connection.send(JSON.stringify({ id, method, params }));
      });
      return { connection, send };
    };
    let connection = await connect(version.webSocketDebuggerUrl);
    const target = await connection.send('Target.createTarget', { url: 'about:blank' });
    connection.connection.close();
    const list = await waitFor(`http://127.0.0.1:${debugPort}/json/list`, (items) => items.find((item) => item.id === target.targetId)?.webSocketDebuggerUrl, 'page target');
    connection = await connect(list.find((item) => item.id === target.targetId).webSocketDebuggerUrl);
    socket = connection.connection;
    const { send } = connection;
    const evaluate = async (expression) => {
      const result = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (result.exceptionDetails) throw new Error(`${result.exceptionDetails.exception?.description || result.exceptionDetails.text} IN: ${expression.slice(0, 300)}`);
      return result.result.value;
    };
    const waitPage = async (expression, label) => {
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline) { if (await evaluate(expression)) return; await sleep(30); }
      throw new Error(`Timed out waiting for ${label} (alert: ${await evaluate("document.querySelector('#global-alert')?.textContent || ''")}; errors: ${await evaluate('JSON.stringify(window.__errors)')}; body: ${(await evaluate('document.body.innerText')).slice(0, 300)})`);
    };
    await send('Page.enable');
    await send('Page.addScriptToEvaluateOnNewDocument', { source: PAGE_SETUP });
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    await waitPage("document.querySelector('.project-settings-button')", 'project list');

    // ---- Helpers over the page ---------------------------------------------------------------------
    const click = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
    const goTo = async (selector, view) => { await click(selector); await waitPage(`!document.querySelector('#${view}-view').hidden`, `${view} view`); };
    // The grid as [pair, summary, [[day, state text, aria-label, title], ...]] per row.
    const grid = () => evaluate(`(() => [...document.querySelectorAll('#autonomy-content .canary-grid tbody tr')].map((row) => [row.cells[0].textContent, row.cells[1].textContent, [...row.cells].slice(2).map((cell) => [cell.textContent.trim(), cell.getAttribute('aria-label'), cell.title])]))()`);
    const header = () => evaluate("[...document.querySelectorAll('#autonomy-content .canary-grid thead th')].map((cell) => [cell.textContent, cell.getAttribute('aria-label')])");
    const open = async (name) => {
      scenario = name; canaryRequests.length = 0;
      await click('#refresh-autonomy');
      await waitPage("document.querySelector('#autonomy-content .canary-grid')", 'canary grid');
      await sleep(400);
    };
    const states = (row) => row[2].map((cell) => cell[0].replace(/^\S+\s/, ''));
    const row = (rows, pair) => { const found = rows.find((item) => item[0] === pair); assert(found, `No row for ${pair}: ${JSON.stringify(rows.map((item) => item[0]))}`); return found; };
    const stateOf = (found, index) => states(found)[index];
    const repeat = (value, count) => Array(count).fill(value);

    await goTo('.project-settings-button', 'project');
    await goTo('#autonomy-button', 'autonomy');
    await waitPage("document.querySelector('#autonomy-content .canary-grid')", 'canary grid');
    await sleep(400);

    // ---- 1. Requests: the last 14 UTC days, newest first, 1000 to a page -----------------------------
    assert(canaryRequests[0] === `?since_ms=${SINCE}&limit=1000`, `The first read should be since_ms=<00:00Z thirteen days before today>&limit=1000: ${canaryRequests[0]}`);
    assert(new Date(SINCE).toISOString() === '2026-11-28T00:00:00.000Z', 'The fixture window should start 2026-11-28T00:00Z.');
    assert(canaryRequests.length === 1, `The grid fixture fits one page: ${JSON.stringify(canaryRequests)}`);

    // ---- 2. Two hosts over 14 days -------------------------------------------------------------------
    await open('grid');
    const head = await header();
    assert(same(head.slice(2).map((cell) => cell[0].replace(' today', '')), DAYS.map((day) => day.slice(5))), `One column per UTC day, oldest left: ${JSON.stringify(head)}`);
    assert(head.at(-1)[0].endsWith('today') && head.at(-1)[1] === '2026-12-11 UTC, today', `The last column is today: ${JSON.stringify(head.at(-1))}`);
    let rows = await grid();
    assert(rows.length === 3, `Exactly one row per (host, harness): ${JSON.stringify(rows.map((item) => item[0]))}`);
    const alphaClaude = row(rows, 'alpha · claude'), alphaCodex = row(rows, 'alpha · codex'), beta = row(rows, `${HTML_HOST} · ${HTML_HARNESS}`);
    assert(same(states(alphaClaude), ['OK', 'OK', 'OK', 'Missing', 'OK', 'Failed', 'OK', 'Failed (timed out)', 'OK', 'OK', 'OK', 'OK', 'OK', 'Not yet']), `alpha · claude: ${JSON.stringify(states(alphaClaude))}`);
    assert(same(states(alphaCodex), ['OK', 'OK', 'Failed', ...repeat('OK', 10), 'Not yet']), `alpha · codex: ${JSON.stringify(states(alphaCodex))}`);
    assert(same(states(beta), ['OK', 'OK', ...repeat('Missing', 11), 'OK']), `The HTML host: ${JSON.stringify(states(beta))}`);
    assert(stateOf(alphaClaude, 5) === 'Failed', 'A day with an ok run and a failed run is Failed.');
    assert(stateOf(alphaClaude, 13) === 'Not yet' && stateOf(beta, 13) === 'OK', 'Today is Not yet without a run, and shows its state with one.');
    assert(alphaClaude[1] === '1 missing · 2 failed' && alphaCodex[1] === '0 missing · 1 failed' && beta[1] === '11 missing · 0 failed', `Per-row summaries: ${JSON.stringify([alphaClaude[1], alphaCodex[1], beta[1]])}`);
    const summary = await evaluate("document.querySelector('#autonomy-content .canary-grid-summary').textContent");
    assert(summary.includes('3 hosts and harnesses') && summary.includes('12 missing days') && summary.includes('3 failed days') && !summary.includes('not loaded'), `The summary line: ${summary}`);
    // A timeout is named in the run list, and the title lists every run of the day.
    assert(alphaClaude[2][7][2].includes('timed out') && !alphaClaude[2][7][2].includes('timeout'), `A timeout reads "timed out": ${alphaClaude[2][7][2]}`);
    assert(alphaClaude[2][5][2].split('\n').length === 2 && alphaClaude[2][5][2].includes('ok') && alphaClaude[2][5][2].includes('failed'), `The title lists both runs of day 5: ${alphaClaude[2][5][2]}`);

    // ---- 3. Readable without colour ------------------------------------------------------------------
    for (const found of rows) found[2].forEach(([label, name], index) => {
      const state = label.replace(/^\S+\s/, '');
      assert(/^\S+ \S/.test(label), `Cell ${index} of ${found[0]} needs a symbol and a text label: "${label}"`);
      assert(name === `${found[0]}, ${DAYS[index]}: ${state}`, `Cell ${index} of ${found[0]} needs the accessible name "host · harness, day: state": "${name}"`);
    });
    assert(new Set(rows.flatMap((found) => found[2].map((cell) => cell[0].split(' ')[0]))).size === 4, 'OK, Failed, Missing and Not yet each need their own symbol.');
    const colourFree = await evaluate(`(() => { const cells = [...document.querySelectorAll('#autonomy-content .canary-cell')]; return cells.every((cell) => cell.innerText.trim().length > 1) && cells.some((cell) => getComputedStyle(cell).backgroundColor !== getComputedStyle(document.body).backgroundColor); })()`);
    assert(colourFree, 'Every cell carries text and the cells are coloured by state.');
    assert(await evaluate(`(() => { const region = document.querySelector('#autonomy-content .canary-grid-scroll'); region.focus(); return document.activeElement === region && region.getAttribute('role') === 'region' && Boolean(region.getAttribute('aria-label')); })()`), 'The scrolling grid must be focusable and named so the keyboard can scroll it.');
    assert(await evaluate("[...document.querySelectorAll('#autonomy-content .canary-grid tbody th')].every((cell) => cell.scope === 'row') && [...document.querySelectorAll('#autonomy-content .canary-grid thead th')].every((cell) => cell.scope === 'col')"), 'The grid needs row and column headers.');

    // ---- 4. HTML is literal ---------------------------------------------------------------------------
    const literal = await evaluate(`(() => { const content = document.querySelector('#autonomy-content'); return { injected: content.querySelectorAll('b, i, img, script').length, xss: window.__xss === undefined, text: content.innerText.includes(${JSON.stringify(HTML_HOST)}), detail: [...content.querySelectorAll('.canary-cell')].some((cell) => cell.title.includes(${JSON.stringify(HTML_DETAIL)})) }; })()`);
    assert(literal.injected === 0 && literal.xss && literal.text && literal.detail, `HTML in a host, harness or detail must show literally: ${JSON.stringify(literal)}`);
    assert(await evaluate("window.__errors.length") === 0, 'A script error occurred.');

    // ---- 5. No horizontal scroll at 375 px -------------------------------------------------------------
    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 800, deviceScaleFactor: 1, mobile: false });
    await sleep(300);
    const narrow = await evaluate("({ inner: window.innerWidth, doc: document.documentElement.scrollWidth, body: document.body.scrollWidth, region: document.querySelector('#autonomy-content .canary-grid-scroll').scrollWidth, shown: document.querySelector('#autonomy-content .canary-grid-scroll').clientWidth })");
    assert(narrow.inner === 375 && narrow.doc <= 375 && narrow.body <= 375, `The page must not scroll horizontally at 375 px: ${JSON.stringify(narrow)}`);
    assert(narrow.region > narrow.shown && narrow.shown <= 375, `The grid should scroll inside its own region: ${JSON.stringify(narrow)}`);
    await send('Emulation.clearDeviceMetricsOverride');

    // ---- 6. A pair seen only in `latest` ---------------------------------------------------------------
    await open('latest-only');
    rows = await grid();
    assert(rows.length === 2, `The latest-only pair adds a row: ${JSON.stringify(rows.map((item) => item[0]))}`);
    const ghostRow = row(rows, 'ghost · claude');
    assert(same(states(ghostRow), [...repeat('Missing', 13), 'Not yet']), `A pair that stopped before the window is Missing every day: ${JSON.stringify(states(ghostRow))}`);
    assert(ghostRow[1] === '13 missing · 0 failed', `ghost summary: ${ghostRow[1]}`);
    assert(canaryRequests.length === 1 && !canaryRequests[0].includes('before='), `Two results fit one page: ${JSON.stringify(canaryRequests)}`);
    assert(!(await evaluate("document.querySelector('#autonomy-state').textContent")).includes('No supervisor host'), 'Results in `latest` count as reported.');

    // ---- 7. The fetch stops with next_before still set -------------------------------------------------
    await open('capped');
    assert(canaryRequests.length === 5, `At most five pages are read: ${JSON.stringify(canaryRequests)}`);
    const firstPage = scenarios.capped.items.length && newestFirst(scenarios.capped.items);
    assert(canaryRequests[0] === `?since_ms=${SINCE}&limit=1000`, `The first page has no cursor: ${canaryRequests[0]}`);
    for (let page = 1; page < 5; page++) assert(canaryRequests[page] === `?since_ms=${SINCE}&limit=1000&before=${firstPage[page * PAGE - 1].id}`, `Page ${page + 1} follows next_before with before=: ${canaryRequests[page]}`);
    rows = await grid();
    // Fifteen results are loaded: days 13 down to 7 (two each) and one of day 6.
    const loaded = row(rows, 'alpha · claude'), ghostCapped = row(rows, 'ghost · claude');
    assert(same(states(loaded), [...repeat('Not loaded', 6), ...repeat('OK', 8)]), `Days older than the oldest loaded result read Not loaded: ${JSON.stringify(states(loaded))}`);
    assert(same(states(ghostCapped), [...repeat('Not loaded', 6), ...repeat('Missing', 7), 'Not yet']), `Not loaded is never Missing: ${JSON.stringify(states(ghostCapped))}`);
    assert(loaded[1] === '0 missing · 0 failed' && ghostCapped[1] === '7 missing · 0 failed', `Not loaded days are not counted as missing: ${JSON.stringify([loaded[1], ghostCapped[1]])}`);
    const cappedSummary = await evaluate("document.querySelector('#autonomy-content .canary-grid-summary').textContent");
    assert(cappedSummary.includes('not loaded'), `The summary says days are not loaded: ${cappedSummary}`);
    assert(loaded[2][0][0].split(' ')[0] === '?' && loaded[2][6][0].split(' ')[0] === '✓', `Not loaded has its own symbol: ${loaded[2][0][0]}`);
    assert(loaded[2][0][1] === 'alpha · claude, 2026-11-28: Not loaded', `A Not loaded cell is named: ${loaded[2][0][1]}`);
    const older = await evaluate("[...document.querySelectorAll('#autonomy-content .autonomy-card')].some((card) => card.innerText.includes('Older runs are available from the source.'))");
    assert(older, 'The Older runs note stays when pages are left.');
    const history = await evaluate("(() => { const heading = [...document.querySelectorAll('#autonomy-content h3')].find((node) => node.textContent === 'History, newest first'); return heading.nextElementSibling.querySelector('tbody').rows.length; })()");
    assert(history === 15, `The history table shows the first 20 fetched items (15 were loaded): ${history}`);

    // ---- 8. All pages read: older days are Missing, not Not loaded --------------------------------------
    await open('complete');
    assert(canaryRequests.length === 3 && canaryRequests[2].includes('before='), `Three pages cover seven results: ${JSON.stringify(canaryRequests)}`);
    rows = await grid();
    assert(same(states(rows[0]), [...repeat('Missing', 7), ...repeat('OK', 7)]), `With nothing left to load, earlier days are Missing: ${JSON.stringify(states(rows[0]))}`);
    assert(!(await evaluate("[...document.querySelectorAll('#autonomy-content .autonomy-card')].some((card) => card.innerText.includes('Older runs are available'))")), 'No Older runs note when every page was read.');

    // ---- 9. Polling and an unchanged Refresh mutate nothing ---------------------------------------------
    await open('grid');
    const quiet = async (label, trigger) => {
      await evaluate("window.__observe('#autonomy-view')");
      await trigger(); await sleep(500);
      const seen = await evaluate('window.__drain()');
      assert(seen.length === 0, `${label}: mutated the DOM: ${seen.slice(0, 6).join('; ')}`);
    };
    const reads = canaryRequests.length;
    await quiet('poll tick', async () => { await evaluate('window.__tick()'); });
    await quiet('unchanged Refresh', async () => { await click('#refresh-autonomy'); });
    assert(canaryRequests.length > reads, 'The refresh should read the canaries again.');
    assert(await evaluate("window.__errors.length") === 0, 'A script error occurred.');

    console.log('PASS: the canary grid has one row per (host, harness) over 14 UTC days, marks Missing, Failed (also beside an ok run, "timed out" for a timeout) and Not yet, shows a latest-only pair as all Missing and days before the oldest loaded result as Not loaded when next_before is left, pages with since_ms/limit/before up to five times, labels every cell with a symbol, text and accessible name, keeps the page from scrolling sideways at 375 px, shows HTML literally, and mutates nothing on a poll or an unchanged Refresh.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
