// Browser test of planned tasks' scheduled openings: the rows in the task list, the "Next scheduled
// opening" sort, the "N planned tasks open in the next 7 days" line and the Autonomy view's
// Scheduled openings card.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_upcoming_openings.mjs
//
// A fixture server stands in for the coordinator. Times are relative to the moment the test starts, so
// "in 2 days" stays in the next 7 days and "in 10 days" stays outside it. The test requires that planned
// scheduled rows say when they open (or that the weekly budget holds them) and other rows do not; that
// the sort puts scheduled planned tasks soonest first, unscheduled ones last with an id tie-break, and
// persists; that the 7-day line counts, and its button applies the Planned filter and the sort; and that
// the Autonomy card lists the next 7 days with task links, says when nothing is scheduled, and renders
// when the reply has no scheduled_openings section. Only Node's standard library and Chrome are used.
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
const HOUR = 3600000, DAY = 24 * HOUR, start = Date.now();
const iso = (offset) => new Date(start + offset).toISOString();
const actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
// [id, lifecycle, not_before offset or null, held]; the two "later" tasks share a time to exercise the id tie-break.
const rows = [
  ['p-soon-b', 'planned', 3 * DAY, false], ['p-later-b', 'planned', 10 * DAY, false], ['p-held', 'planned', -HOUR, true],
  ['p-soon-a', 'planned', 2 * DAY, false], ['p-later-a', 'planned', 10 * DAY, false], ['p-unscheduled', 'planned', null, false],
  ['r-ready', 'open', null, false], ['r-open-with-time', 'open', 2 * DAY, false],
];
const makeTask = ([id, lifecycle, offset, held], index) => ({
  id, title: `Task ${id}`, description: `Description ${id}`, revision: 1, kind: 'code', priority: 1, lifecycle,
  work_status: lifecycle === 'planned' ? 'planned' : 'ready', created_at: iso(-(index + 1) * DAY), ready_since: iso(-(index + 1) * DAY), last_progress_at: null,
  not_before: offset === null ? null : iso(offset), not_before_by: offset === null ? null : 'op-1', held_by_budget: held, held_by_limit: held ? 'supervisor_eligible' : null, acceptance_criteria: [],
});
let tasks = rows.map(makeTask).reverse();
const scheduled = () => tasks.filter((task) => task.lifecycle === 'planned' && task.not_before).sort((a, b) => Date.parse(a.not_before) - Date.parse(b.not_before) || (a.id < b.id ? -1 : 1));
const openingsSection = () => {
  const list = scheduled(), now = Date.now();
  return {
    count: list.length, within_7_days: list.filter((t) => Date.parse(t.not_before) > now && Date.parse(t.not_before) <= now + 7 * DAY).length,
    overdue: list.filter((t) => Date.parse(t.not_before) <= now).length, truncated: false,
    items: list.map((t) => ({ task_id: t.id, title: t.title, origin: 'human', not_before: t.not_before, not_before_by: 'op-1', held_by_budget: t.held_by_budget, held_by_limit: t.held_by_limit })),
  };
};
let autonomyMode = 'section';
const autonomy = () => {
  const reply = { window_days: 14, finished: { count: 0, by_day: [] }, human_required: { count: 0, per_finished_task: null, by_day: [], integrator_reports: 0, parked_subjects: 0 }, parked: { count: 0, items: [] }, reviews: { submissions_reviewed: 0, decisions: 0, approved_first_pass: 0, revised: 0, disagreements: 0 }, caps: [] };
  if (autonomyMode === 'section') reply.scheduled_openings = openingsSection();
  if (autonomyMode === 'empty') reply.scheduled_openings = { count: 0, within_7_days: 0, overdue: 0, truncated: false, items: [] };
  return reply;
};
const SORT_KEY = 'agent-coordinator.task-sort';

// ---- Fixture server ------------------------------------------------------------------------------
const requests = [];
function json(response, data) {
  response.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ data }));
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
  if (path === '/api/v1/projects/p1/tasks') return json(response, { items: tasks, next_cursor: null });
  const detail = path.match(/^\/api\/v1\/projects\/p1\/tasks\/([^/]+)$/);
  if (detail) { const task = tasks.find((item) => item.id === detail[1]); if (task) return json(response, task); }
  if (path === '/api/v1/projects/p1/orientation') return json(response, { project: projects[0], policy_revision: 1 });
  if (path === '/api/v1/projects/p1/telemetry/autonomy') return json(response, autonomy());
  if (path === '/api/v1/projects/p1/telemetry/cost') return json(response, { items: [], next_cursor: null });
  if (path === '/api/v1/projects/p1/telemetry/canaries') return json(response, { items: [], latest: [], next_before: null });
  if (path === '/api/v1/projects/p1/digest') return json(response, { window_hours: 24, hri: { items: [] }, held_agent_tasks: [] });
  response.writeHead(404, { 'Content-Type': 'application/json' }); response.end(JSON.stringify({ error: { code: 'not_found', message: 'No fixture.' } }));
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

async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-openings-test-'));
  const executable = process.env.CHROME_BIN || 'chromium';
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, ['--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--window-size=1100,700', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra], { stdio: 'ignore' });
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
      throw new Error(`Timed out waiting for ${label}`);
    };
    await send('Page.enable');

    // ---- Helpers over the page ---------------------------------------------------------------------
    const click = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
    const openQueue = async () => {
      await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
      await waitPage("document.querySelector('.project-open')", 'project list');
      await click('.project-open');
      await waitPage("document.querySelectorAll('#tasks-list .task-row').length > 0", 'task queue');
    };
    const rowIds = () => evaluate("[...document.querySelectorAll('#tasks-list .task-row .task-title')].map((node) => node.textContent.replace('Task ', ''))");
    const waitOrder = async (expected, label) => {
      await waitPage(`JSON.stringify([...document.querySelectorAll('#tasks-list .task-row .task-title')].map((node) => node.textContent.replace('Task ', ''))) === ${JSON.stringify(JSON.stringify(expected))}`, label).catch(async () => { throw new Error(`${label}: expected ${expected.join(' ')} but saw ${(await rowIds()).join(' ')}`); });
    };
    const line = () => evaluate("(() => { const node = document.querySelector('#upcoming-openings'); return node.hidden ? null : node.querySelector('#upcoming-openings-text').textContent; })()");
    const everything = ['p-held', 'p-soon-a', 'p-soon-b', 'p-later-a', 'p-later-b', 'p-unscheduled', 'r-open-with-time', 'r-ready'];
    const setSelect = (selector, value) => evaluate(`(() => { const select = document.querySelector(${JSON.stringify(selector)}); select.value = ${JSON.stringify(value)}; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);

    // ---- 1. Rows ------------------------------------------------------------------------------------
    await openQueue();
    const opening = await evaluate("Object.fromEntries([...document.querySelectorAll('#tasks-list .task-row')].map((row) => [row.querySelector('.task-title').textContent.replace('Task ', ''), row.querySelector('.task-opening') ? [row.querySelector('.task-opening').textContent, row.querySelector('.task-opening').dateTime || '', row.querySelector('.task-opening').tagName] : null]))");
    for (const id of ['p-soon-a', 'p-soon-b', 'p-later-a', 'p-later-b']) {
      const task = tasks.find((item) => item.id === id);
      assert(opening[id] && opening[id][0].startsWith('Opens ') && opening[id][1] === new Date(task.not_before).toISOString() && opening[id][2] === 'TIME', `${id} should show when it opens: ${JSON.stringify(opening[id])}`);
    }
    assert(opening['p-held'] && opening['p-held'][0] === 'Scheduled, held by the weekly supervisor-eligible agent-task limit', `The held task should say so: ${JSON.stringify(opening['p-held'])}`);
    for (const id of ['p-unscheduled', 'r-ready', 'r-open-with-time']) assert(opening[id] === null, `${id} must not show an opening: ${JSON.stringify(opening[id])}`);

    // ---- 2. The 7-day line and its button ------------------------------------------------------------
    assert(await line() === '2 planned tasks open in the next 7 days', `Unexpected 7-day line: ${await line()}`);
    const control = await evaluate("(() => { const select = document.querySelector('#tasks-sort'); const last = select.options[select.options.length - 1]; return [last.value + '|' + last.textContent, select.value]; })()");
    assert(same(control, ['next-opening|Next scheduled opening', 'priority']), `The sort option is missing: ${JSON.stringify(control)}`);
    const button = await evaluate("(() => { const b = document.querySelector('#show-upcoming-openings'); b.focus(); return [document.activeElement === b, b.offsetParent !== null]; })()");
    assert(button[0] && button[1], 'The 7-day button must be visible and focusable.');
    await click('#show-upcoming-openings');
    await waitOrder(['p-held', 'p-soon-a', 'p-soon-b', 'p-later-a', 'p-later-b', 'p-unscheduled'], 'the 7-day button');
    assert(await evaluate("document.querySelector('#status-filter').value") === 'planned' && await evaluate("document.querySelector('#tasks-sort').value") === 'next-opening', 'The button should set Status to Planned and the sort to next-opening.');
    assert(await evaluate(`localStorage.getItem(${JSON.stringify(SORT_KEY)})`) === 'next-opening', 'The sort was not stored.');
    assert(await line() === '2 planned tasks open in the next 7 days', 'The line counts the loaded queue, whatever the filters.');

    // ---- 3. The sort over every status ------------------------------------------------------------------
    await setSelect('#status-filter', 'all');
    await waitOrder(everything, 'the sort over every status');
    await setSelect('#tasks-sort', 'priority');
    await waitPage("document.querySelector('#tasks-sort').value === 'priority'", 'priority sort');
    await setSelect('#tasks-sort', 'next-opening');
    await waitOrder(everything, 'the sort chosen again');

    // ---- 4. Persistence ------------------------------------------------------------------------------
    await send('Page.reload'); await waitPage("document.querySelector('.project-open')", 'project list'); await click('.project-open');
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length > 0", 'task queue');
    assert(await evaluate("document.querySelector('#tasks-sort').value") === 'next-opening', 'The next-opening sort did not survive a reload.');
    await waitOrder(everything, 'the sort after a reload');

    // ---- 5. The line follows the data ------------------------------------------------------------------
    tasks = tasks.filter((task) => task.id !== 'p-soon-b');
    await click('#refresh-tasks');
    await waitPage("document.querySelector('#upcoming-openings-text').textContent === '1 planned task opens in the next 7 days'", 'a singular line');
    tasks = tasks.filter((task) => task.id !== 'p-soon-a');
    await click('#refresh-tasks');
    await waitPage("document.querySelector('#upcoming-openings').hidden", 'a hidden line');
    await click('#completed-tasks-tab');
    await waitPage("document.querySelector('#tasks-state') !== null", 'completed view');
    assert(await line() === null, 'The completed view has no line.');
    tasks = rows.map(makeTask).reverse();

    // ---- 6. The Autonomy card --------------------------------------------------------------------------
    const card = "[...document.querySelectorAll('#autonomy-content .autonomy-card')].find((node) => node.querySelector('h2').textContent === 'Scheduled openings')";
    const openAutonomy = async () => {
      await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
      await waitPage("document.querySelector('.autonomy-open')", 'project card');
      await click('.autonomy-open');
      await waitPage(card, 'the Scheduled openings card');
    };
    await openAutonomy();
    const read = await evaluate(`(() => { const card = ${card}; return { headings: [...card.querySelectorAll('h3')].map((node) => node.textContent), buttons: [...card.querySelectorAll('button.text-button')].map((node) => node.textContent), text: card.textContent }; })()`);
    assert(read.text.includes('2 tasks open in the next 7 days.'), `The card should count the next 7 days: ${read.text}`);
    assert(same(read.buttons, ['Task p-held', 'Task p-soon-a', 'Task p-soon-b']), `The card should link the held task and the next 7 days in order: ${JSON.stringify(read.buttons)}`);
    assert(read.headings.length === 3 && read.headings[0] === 'Due now or held (1)' && read.headings[1] !== read.headings[2], `The card groups by day: ${JSON.stringify(read.headings)}`);
    assert(read.text.includes('Held by the weekly supervisor-eligible agent-task limit') && read.text.includes('2 more tasks open later than 7 days from now.'), `The card should explain the held task and count later ones: ${read.text}`);
    assert(!read.text.includes('p-later') && !read.text.includes('p-unscheduled') && !read.text.includes('r-open'), 'Later, unscheduled and open tasks are not listed.');
    await evaluate(`${card}.querySelectorAll('button.text-button')[1].click()`);
    await waitPage("!document.querySelector('#task-detail-view').hidden", 'task detail');
    assert(requests.includes('GET /api/v1/projects/p1/tasks/p-soon-a'), 'The task link should open that task.');

    // Nothing scheduled, and a reply without the section: both render the card without an error.
    for (const [mode, expected] of [['empty', 'No planned task is scheduled to open.'], ['missing', 'This service does not report scheduled openings.']]) {
      autonomyMode = mode;
      await openAutonomy();
      const text = await evaluate(`${card}.textContent`);
      assert(text.includes(expected), `${mode}: expected "${expected}" but the card says "${text}"`);
      assert(await evaluate("document.querySelectorAll('#autonomy-content .autonomy-card').length") >= 6, `${mode}: the other cards should still render.`);
    }

    // ---- 7. Mobile width ---------------------------------------------------------------------------------
    autonomyMode = 'section';
    await send('Emulation.setDeviceMetricsOverride', { width: 390, height: 800, deviceScaleFactor: 1, mobile: true });
    await openQueue();
    await waitPage("!document.querySelector('#upcoming-openings').hidden", 'the line at mobile width');
    assert(await evaluate("(() => { const box = document.querySelector('#upcoming-openings').getBoundingClientRect(); return box.right <= window.innerWidth && document.documentElement.scrollWidth <= window.innerWidth + 1; })()"), 'The 7-day line must fit a 390 px wide screen without horizontal scrolling.');

    console.log('PASS: planned rows show their scheduled opening or the held wording and other rows do not; the next-opening sort orders soonest first with unscheduled last and an id tie-break and persists; the 7-day line counts and its button sets the Planned filter and the sort; the Autonomy card lists the next 7 days with task links, says when nothing is scheduled, and renders without the section; the line fits a mobile width.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
