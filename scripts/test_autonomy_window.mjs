// Browser test of the Autonomy view's exact-window read.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_autonomy_window.mjs
//
// A fixture server stands in for the coordinator and serves `GET .../telemetry/autonomy/window` in two
// shapes: today's reply (schema autonomy-window-v1, no latency.ready_to_done) and one that adds
// latency.ready_to_done, created_to_done and first_claim_to_done, plus the window_not_closed and
// invalid_request errors. The test requires that the card renders each shape without a script error,
// that the request carries the exact start_ms and end_ms of the UTC inputs, that window.bounds is shown
// as returned, that an error reply shows its message while the rest of the view still renders, that
// polling and an unchanged Refresh issue no extra window request and mutate nothing, and that task
// titles containing HTML are shown literally. Only Node's standard library and Chrome are used.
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

// ---- Fixture data ------------------------------------------------------------------------------
const actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const policy = { id: 'p1', name: 'Alpha', policy_revision: 3, review_mode: 'either', recovery_mode: 'agent', lease_seconds: 600, rules: '' };
const HTML_TITLE = '<img src=x onerror="window.__xss = 1"><b>bold</b>';
const PARK_TITLE = '<script>window.__xss = 2</script>Parked';
const latencyBlock = (count, median, p90, max) => ({ count, median_seconds: median, p90_seconds: p90, max_seconds: max });
const sections = (extra = {}) => ({
  project_id: 'p1',
  window: { start_ms: 0, end_ms: 0, start: 'START-VERBATIM', end: 'END-VERBATIM', bounds: 'start inclusive, end exclusive', width_ms: 0 },
  value: {
    completed: { count: 4, by_origin: { human: 1, agent: 3 }, completed_externally: 1, by_day: [{ day: '2026-10-02', count: 3 }, { day: '2026-10-03', count: 1 }] },
    human_origin: { count: 1, per_day: 0.25, window_days: 4 },
    latency: {},
  },
  integrator_signals: { human_required_reports: 2, source: 'integrator_reports with requires_human=1 created in the window' },
  episodes: {
    stalls: { started_in_window: 1, items: [{ task_id: 'task-stall', title: HTML_TITLE, started_at: '2026-10-02T10:00:00Z', failed_attempts: 3, last_failure_at: '2026-10-02T10:00:00Z', next_attempt_at: null, resolved_at: null }], truncated: false, carried_in: 0, attempts_without_end_time: 0 },
    parks: { count: 1, items: [{ submission_id: 'sub-1', task_id: 'task-park', title: PARK_TITLE, reason_code: 'revise_limit', parked_at: '2026-10-03T09:00:00Z' }], truncated: false },
  },
  reserved_exclusions: { label: 'canary', canary_tasks: { completions: 5, attention_events: 6, human_required_reports: 0, parked_subjects: 0, stall_episodes: 7, event_attribution: 'text' } },
  hri: { status: 'partial', count: null, lower_bound: 9, outcome: 'unknown', components: {}, unavailable_sources: [{ source: 'audit_events', reason: 'the window begins before the earliest retained audit event' }], note: '' },
  ...extra,
});
// Today's reply: created -> Done only, in latency.all and latency.human_origin.
const v1 = () => {
  const reply = sections({ schema: 'autonomy-window-v1' });
  reply.value.latency = { basis: 'task created_at to completion', all: latencyBlock(4, 7200, 90000, 200000), human_origin: latencyBlock(1, 60, 60, 60) };
  delete reply.hri; reply.hri = { status: 'complete', count: 11, lower_bound: 11, outcome: 'recorded', unavailable_sources: [] };
  return reply;
};
// A reply that also reports the judged ready -> Done, created -> Done and first claim -> Done blocks.
const v2 = () => {
  const reply = sections({ schema: 'autonomy-window-v2' });
  reply.value.latency = {
    basis: 'task created_at to completion', all: latencyBlock(4, 7200, 90000, 200000), human_origin: latencyBlock(1, 60, 60, 60), judged: 'ready_to_done',
    ready_to_done: { basis: 'READY-BASIS', all: latencyBlock(3, 1800, 3600, 5400), human_origin: latencyBlock(1, 30, 30, 30), without_opened_at: 17 },
    created_to_done: { basis: 'CREATED-BASIS', all: latencyBlock(4, 7200, 90000, 200000), human_origin: latencyBlock(1, 60, 60, 60) },
    first_claim_to_done: { basis: 'CLAIM-BASIS', all: latencyBlock(2, 900, 1200, 1500), human_origin: latencyBlock(0, null, null, null), without_claim: 23 },
  };
  return reply;
};
let windowReply = v1;
let asOf = 0;
const windowRequests = [];
const requests = [];
const autonomy = { window_days: 14, finished: { count: 0, by_day: [] }, human_required: { count: 0, per_finished_task: null, by_day: [], integrator_reports: 0, parked_subjects: 0 }, parked: { count: 0, items: [] }, reviews: { submissions_reviewed: 0 }, caps: [] };
const digest = { window_hours: 24, last_read_at: null, hri: { items: [] }, proceeded_decisions: [], pending_reversible_decisions: [] };

// ---- Fixture server ------------------------------------------------------------------------------
function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify(status === 200 ? { data } : data));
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
    if (rest === '/telemetry/autonomy/window') {
      const start = Number(url.searchParams.get('start_ms')), end = Number(url.searchParams.get('end_ms'));
      windowRequests.push({ query: url.search, start, end });
      if (typeof windowReply === 'object') return json(response, windowReply, 400);
      const reply = windowReply();
      reply.window = { ...reply.window, start_ms: start, end_ms: end, width_ms: end - start };
      reply.current_state = { as_of: `2026-10-13T12:00:${String(asOf++ % 60).padStart(2, '0')}Z`, depends_on_query_time: true };
      return json(response, reply);
    }
    if (rest === '/telemetry/autonomy') return json(response, autonomy);
    if (rest === '/telemetry/cost') return json(response, { items: [], totals: { impl: {}, rev: {} }, truncated: false });
    if (rest === '/telemetry/canaries') return json(response, { items: [], latest: [], next_before: null });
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
    const RealDate = Date, fixed = new RealDate('2026-10-13T12:00:00Z').getTime();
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
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-autonomy-window-test-'));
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
    const setInputs = (start, end) => evaluate(`(() => { document.querySelector('#autonomy-exact-start').value = ${JSON.stringify(start)}; document.querySelector('#autonomy-exact-end').value = ${JSON.stringify(end)}; })()`);
    const cardText = () => evaluate("document.querySelector('#autonomy-content [data-window-card], #autonomy-content .autonomy-window-card')?.innerText || ''");
    const tableRows = () => evaluate("[...document.querySelectorAll('.autonomy-window-card table')].map((table) => [...table.rows].map((row) => [...row.cells].map((cell) => cell.textContent)))");
    const read = async (start, end) => {
      const seen = windowRequests.length;
      await setInputs(start, end);
      await click('#autonomy-exact-read');
      const deadline = Date.now() + 5000;
      while (windowRequests.length === seen && Date.now() < deadline) await sleep(30);
      assert(windowRequests.length === seen + 1, `Read window should issue exactly one request (saw ${windowRequests.length - seen}).`);
      await sleep(250);
    };
    const quiet = async (label, trigger) => {
      await evaluate("window.__observe('#autonomy-view')");
      await trigger(); await sleep(300);
      const seen = await evaluate('window.__drain()');
      assert(seen.length === 0, `${label}: mutated the DOM: ${seen.slice(0, 6).join('; ')}`);
    };

    // ---- 1. Controls, defaults and no request before the button ------------------------------------
    await goTo('.project-settings-button', 'project');
    await goTo('#autonomy-button', 'autonomy');
    await waitPage("document.querySelectorAll('#autonomy-content .autonomy-card').length === 7", 'autonomy cards');
    assert(windowRequests.length === 0, 'Opening the view must not read a window.');
    const controls = await evaluate(`(() => ['autonomy-exact-start', 'autonomy-exact-end'].map((id) => { const input = document.getElementById(id); const label = document.querySelector('label[for=' + id + ']'); return [input.type, label && label.textContent, input.value, input.offsetParent !== null]; }))()`);
    assert(controls[0][0] === 'datetime-local' && controls[1][0] === 'datetime-local', 'The window inputs must be datetime-local.');
    assert(controls[0][1].includes('UTC') && controls[1][1].includes('UTC') && controls[0][3] && controls[1][3], `The inputs need visible UTC labels: ${JSON.stringify(controls)}`);
    assert(controls[0][2] === '2026-10-06T00:00' && controls[1][2] === '2026-10-13T00:00', `The default is the last 7 full UTC days: ${JSON.stringify(controls)}`);
    assert(await evaluate("(() => { const button = document.querySelector('#autonomy-exact-read'); button.focus(); return button.textContent === 'Read window' && document.activeElement === button; })()"), 'The Read window button needs its label and keyboard focus.');
    assert(await evaluate("document.querySelector('#autonomy-window').value") === '14', 'The rolling-days select must be unchanged.');
    assert((await cardText()).includes('Read window'), 'Before a read the card should say how to read a window.');

    // ---- 2. Today's reply (v1) ---------------------------------------------------------------------
    windowReply = v1;
    const START = '2026-10-01T00:00', END = '2026-10-05T06:30';
    const startMs = Date.UTC(2026, 9, 1, 0, 0), endMs = Date.UTC(2026, 9, 5, 6, 30);
    await read(START, END);
    assert(windowRequests[0].start === startMs && windowRequests[0].end === endMs, `The request must carry the exact bounds: ${JSON.stringify(windowRequests[0])} vs ${startMs}/${endMs}`);
    assert(windowRequests[0].query === `?start_ms=${startMs}&end_ms=${endMs}`, `Unexpected query ${windowRequests[0].query}`);
    let text = await cardText();
    for (const expected of ['START-VERBATIM', 'END-VERBATIM', 'start inclusive, end exclusive', `start_ms=${startMs}`, `end_ms=${endMs}`, 'Completions4', 'human 1, agent 3', 'Completed externally1', '2026-10-02', 'Created → Done', 'Ready → Done is not reported', 'Human-required integrator reports2', 'HRI statuscomplete', 'HRI count11', 'HRI outcomerecorded', 'completions5', 'stall episodes7', '2 h', '1 d', '2.3 d', 'Parks (1)']) {
      assert(text.replace(/\s+/g, '').toLowerCase().includes(expected.replace(/\s+/g, '').toLowerCase()), `The v1 card should show "${expected}": ${text.slice(0, 1500)}`);
    }
    assert(!text.includes('Ready → Done (judged)') && !text.includes('without_opened_at'), 'The v1 card must not claim a ready -> Done figure.');
    let tables = await tableRows();
    const latencyV1 = tables.find((table) => table[0][0] === 'Measure');
    assert(latencyV1.length === 3 && latencyV1.every((row, index) => index === 0 || row[0] === 'Created → Done'), `v1 latency table: ${JSON.stringify(latencyV1)}`);
    assert(await evaluate("window.__errors.length") === 0, `A script error occurred: ${await evaluate('window.__errors.join(\'; \')')}`);
    const source = await evaluate("[...document.querySelectorAll('.autonomy-window-card .source-link')].map((link) => link.getAttribute('href'))");
    assert(source.length === 1 && source[0] === `/api/v1/projects/p1/telemetry/autonomy/window?start_ms=${startMs}&end_ms=${endMs}`, `The source line must name the exact request: ${JSON.stringify(source)}`);

    // ---- 3. HTML in titles is literal --------------------------------------------------------------
    const literal = await evaluate(`(() => { const card = document.querySelector('.autonomy-window-card'); return { titles: [...card.querySelectorAll('table button')].map((button) => button.textContent), injected: card.querySelectorAll('img, script, b').length, xss: window.__xss || 0 }; })()`);
    assert(literal.titles.includes(HTML_TITLE) && literal.titles.includes(PARK_TITLE), `Titles must be shown literally: ${JSON.stringify(literal.titles)}`);
    assert(literal.injected === 0 && literal.xss === 0, `A title injected markup: ${JSON.stringify(literal)}`);

    // ---- 4. A reply with the three latency blocks (v2) ---------------------------------------------
    windowReply = v2;
    await read(START, END);
    text = await cardText();
    for (const expected of ['Ready → Done (judged)', 'Created → Done', 'First claim → Done', 'READY-BASIS', 'CREATED-BASIS', 'CLAIM-BASIS', 'without_opened_at', 'without_claim', '17 completions', '23 completions', '30 min', '1.5 h']) {
      assert(text.replace(/\s+/g, '').toLowerCase().includes(expected.replace(/\s+/g, '').toLowerCase()), `The v2 card should show "${expected}": ${text.slice(0, 2000)}`);
    }
    assert(!text.includes('not reported'), 'A reply with ready_to_done must not say it is unreported.');
    tables = await tableRows();
    const latencyV2 = tables.find((table) => table[0][0] === 'Measure');
    assert(latencyV2.length === 7 && latencyV2[1][0] === 'Ready → Done (judged)' && latencyV2[3][0] === 'Created → Done' && latencyV2[5][0] === 'First claim → Done', `v2 latency table: ${JSON.stringify(latencyV2)}`);
    assert(await evaluate("window.__errors.length") === 0, 'A script error occurred reading the v2 reply.');

    // ---- 5. Polling and an unchanged Refresh -------------------------------------------------------
    const before = windowRequests.length;
    await quiet('poll tick', async () => { await evaluate('window.__tick()'); });
    assert(windowRequests.length === before, 'A poll must not read the window.');
    await quiet('unchanged Refresh', async () => {
      await click('#refresh-autonomy');
      const deadline = Date.now() + 5000;
      while (windowRequests.length === before && Date.now() < deadline) await sleep(30);
    });
    assert(windowRequests.length === before + 1, `Refresh must re-read the window once (saw ${windowRequests.length - before}).`);
    assert(windowRequests[before].start === startMs && windowRequests[before].end === endMs, 'Refresh must re-read the window already read, not the inputs.');
    // Changed inputs alone never read, and Refresh still re-reads the window that was read.
    await setInputs('2026-09-01T00:00', '2026-09-02T00:00');
    await click('#refresh-autonomy'); await sleep(300);
    assert(windowRequests.length === before + 2 && windowRequests[before + 1].start === startMs, 'Editing the inputs must not change what Refresh reads.');
    // Reading never rebuilds the inputs or drops focus from them.
    await evaluate("document.querySelector('#autonomy-exact-end').focus()");
    const focusKept = await evaluate("(async () => { const input = document.querySelector('#autonomy-exact-end'); const tag = input.__kept = 1; document.querySelector('#autonomy-exact-read').click(); await new Promise((done) => setTimeout(done, 400)); return document.querySelector('#autonomy-exact-end').__kept === 1; })()");
    assert(focusKept, 'Reading a window rebuilt the inputs.');

    // ---- 6. Error replies --------------------------------------------------------------------------
    windowReply = { error: { code: 'window_not_closed', message: 'end_ms is in the future; an exact window must already be closed.' } };
    await read('2026-10-12T00:00', '2026-10-20T00:00');
    text = await cardText();
    assert(text.includes('end_ms is in the future; an exact window must already be closed.'), `window_not_closed should show its message: ${text}`);
    assert(await evaluate("document.querySelectorAll('#autonomy-content .autonomy-card').length") === 7, 'The rest of the view must still render beside an error.');
    assert(await evaluate("document.querySelector('#autonomy-content h2') !== null && [...document.querySelectorAll('#autonomy-content h2')].some((heading) => heading.textContent.startsWith('Cost against'))"), 'The other cards disappeared after an error.');
    windowReply = { error: { code: 'invalid_request', message: 'start_ms must not be negative and end_ms must not precede start_ms.' } };
    await read('2026-10-05T00:00', '2026-10-01T00:00');
    assert((await cardText()).includes('end_ms must not precede start_ms'), 'invalid_request should show its message.');
    assert(windowRequests.at(-1).start === Date.UTC(2026, 9, 5) && windowRequests.at(-1).end === Date.UTC(2026, 9, 1), 'A reversed window is sent as chosen; the service rejects it.');
    assert(await evaluate("window.__errors.length") === 0, 'A script error occurred on an error reply.');

    // ---- 7. Leaving and returning keeps the read of the same project --------------------------------
    windowReply = v2;
    await read(START, END);
    await click('#autonomy-back'); await waitPage("!document.querySelector('#project-view').hidden", 'project view');
    await click('#autonomy-button'); await waitPage("!document.querySelector('#autonomy-view').hidden", 'autonomy view again');
    assert((await cardText()).includes('Ready → Done (judged)'), 'Leaving and returning to the same project keeps its read.');

    console.log('PASS: the Autonomy card renders today\'s reply and one with ready->Done, created->Done and first-claim->Done; the request carries the exact UTC bounds; window.bounds is shown as returned; window_not_closed and invalid_request show their messages beside the rest of the view; polling and an unchanged Refresh issue no extra window request and mutate nothing; HTML in task titles is shown literally.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
