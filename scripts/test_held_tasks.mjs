// Browser test of tasks the weekly agent-task budget holds: the held-by-budget badge, the digest list and Release.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_held_tasks.mjs
//
// A fixture server stands in for the coordinator and keeps mutable tasks. The test checks the badge in the
// queue and on task detail, the digest section (title, id, held time, retry note), that Release sends one
// detail GET and then one PATCH with the unchanged definition and planned:false (no not_before), that the
// task then shows as open, that a 409 conflict reloads the page and shows the current state, and that an
// agent sees no Release button. It also saves a project's weekly limits from the project settings. Only Node's standard library and Chrome are used.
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
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// ---- Fixture data ------------------------------------------------------------------------------
const actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const makeTask = (id, title, extra = {}) => ({
  id, title, description: `Description of ${title}`, revision: 3, kind: 'code', origin: 'agent', human_delivered: false, priority: 2,
  lifecycle: 'planned', work_status: 'planned', held_by_budget: false, not_before: null, created_at: '2026-10-01T00:00:00Z',
  acceptance_criteria: [`${title} works`], depends_on: [], ...extra,
});
const tasks = new Map([
  ['h1', makeTask('h1', 'Held plain', { held_by_budget: true, held_by_limit: 'human_delivered', human_delivered: true, budget_held_at: '2026-12-01T10:00:00Z', depends_on: ['n1'] })],
  ['h2', makeTask('h2', 'Held and scheduled', { held_by_budget: true, held_by_limit: 'supervisor_eligible', budget_held_at: '2026-12-02T10:00:00Z', not_before: '2026-12-01T09:00:00Z' })],
  ['h3', makeTask('h3', 'Held for the agent check', { held_by_budget: true, held_by_limit: 'supervisor_eligible', budget_held_at: '2026-12-03T10:00:00Z' })],
  ['n1', makeTask('n1', 'Ordinary open task', { lifecycle: 'open', work_status: 'ready' })],
]);
const calls = [];
const limits = { puts: [], overrides: { human_delivered: 3, supervisor_eligible: null } };
const hits = new Map();
const hitCount = (needle) => [...hits].filter(([key]) => key.includes(needle)).reduce((sum, [, count]) => sum + count, 0);
// A task the next PATCH finds already changed by someone else (a conflict, after which it is open).
const conflicting = new Set();

const readBody = async (request) => { let body = ''; for await (const chunk of request) body += chunk; return body ? JSON.parse(body) : null; };
function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify(status < 400 ? { data } : data));
}
const held = () => [...tasks.values()].filter((task) => task.held_by_budget && task.lifecycle === 'planned');
const digest = () => ({
  window_hours: 24, last_read_at: null, hri: { items: [] }, proceeded_decisions: [], pending_reversible_decisions: [],
  held_agent_tasks: held().map((task) => ({ task_id: task.id, title: task.title, priority: task.priority, held_at: task.budget_held_at, held_by_limit: task.held_by_limit, human_delivered: task.human_delivered, not_before: task.not_before })),
  agent_task_weekly_budget: { week_start: '2026-11-30T00:00:00Z', human_delivered: { limit: 14, admitted_this_week: 14 }, supervisor_eligible: { limit: 100, admitted_this_week: 100 } },
});

async function route(request, response) {
  const url = new URL(request.url, 'http://fixture.invalid');
  const path = url.pathname;
  hits.set(`${request.method} ${path}`, (hits.get(`${request.method} ${path}`) || 0) + 1);
  const files = { '/': ['web/index.html', 'text/html; charset=utf-8'], '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'], '/style.css': ['web/style.css', 'text/css; charset=utf-8'] };
  if (files[path]) {
    response.writeHead(200, { 'Content-Type': files[path][1], 'Cache-Control': 'no-store' });
    return response.end(await readFile(join(root, files[path][0])));
  }
  if (path === '/api/v1/me') return json(response, { actor, csrf_token: 'csrf' });
  if (path === '/api/v1/projects') return json(response, { items: projects });
  const project = path.match(/^\/api\/v1\/projects\/p1(\/.*)?$/);
  if (!project) { response.writeHead(404); return response.end(); }
  const rest = project[1] || '';
  if (rest === '/orientation') return json(response, { project: projects[0], policy_revision: 1 });
  if (rest === '/tasks') return json(response, { items: [...tasks.values()].map(({ depends_on, ...row }) => row), next_cursor: null });
  if (rest === '/digest') return json(response, digest());
  if (rest === '/digest/read') return json(response, {});
  if (rest === '/admission-budget') {
    if (request.method === 'PUT') { const body = await readBody(request); limits.puts.push(body); limits.overrides = body; }
    const use = (kind, service) => ({ limit: limits.overrides[kind] ?? service, override: limits.overrides[kind], service_limit: service, admitted_this_week: 2 });
    return json(response, { week_start: '2026-11-30T00:00:00Z', human_delivered: use('human_delivered', 14), supervisor_eligible: use('supervisor_eligible', 100) });
  }
  const match = rest.match(/^\/tasks\/([^/]+)$/);
  if (match) {
    const id = decodeURIComponent(match[1]), task = tasks.get(id);
    if (!task) return json(response, { error: { code: 'not_found', message: 'No such task.' } }, 404);
    if (request.method === 'GET') { calls.push(`GET ${id}`); return json(response, task); }
    if (request.method === 'PATCH') {
      const body = await readBody(request);
      calls.push(`PATCH ${id}`); calls.body = body;
      if (conflicting.delete(id)) {
        Object.assign(task, { lifecycle: 'open', work_status: 'ready', held_by_budget: false, revision: task.revision + 1 });
        return json(response, { error: { code: 'revision_conflict', message: 'The task changed. Read the latest task revision before editing.' } }, 409);
      }
      if (body.expected_revision !== task.revision) return json(response, { error: { code: 'revision_conflict', message: 'The task changed.' } }, 409);
      Object.assign(task, { lifecycle: body.planned ? 'planned' : 'open', work_status: body.planned ? 'planned' : 'ready', held_by_budget: false, not_before: null, revision: task.revision + 1 });
      return json(response, task);
    }
  }
  return json(response, { items: [], next_cursor: null });
}

// ---- Chrome driver -----------------------------------------------------------------------------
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
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-held-test-'));
  const executable = process.env.CHROME_BIN || 'chromium';
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, ['--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--window-size=1100,800', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra], { stdio: 'ignore' });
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
    const alertText = () => evaluate("document.querySelector('#global-alert')?.textContent || ''");
    const waitPage = async (expression, label) => {
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline) { if (await evaluate(expression)) return; await sleep(30); }
      throw new Error(`Timed out waiting for ${label} (alert: ${await alertText()})`);
    };
    const click = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
    const openPage = async (hash) => {
      await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
      await waitPage("document.querySelector('.project-card')", 'project list');
      await click('.project-open');
      await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 4", 'task queue');
    };
    const rowPills = (id) => evaluate(`(() => { const row = [...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes(${JSON.stringify(id)})); return row ? [...row.querySelectorAll('.task-attribute')].map((pill) => pill.textContent).join('/') : null; })()`);
    const openDigest = async (count) => {
      await click('#digest-button');
      await waitPage(`document.querySelector('#digest-content .digest-held h2')?.textContent === 'Held by the weekly budget (${count})'`, `digest with ${count} held tasks`);
    };
    const releaseButtons = (scope) => evaluate(`[...document.querySelectorAll(${JSON.stringify(scope)})].filter((button) => button.textContent === 'Release').length`);

    await send('Page.enable');
    await openPage();

    // ---- Queue rows -------------------------------------------------------------------------------
    assert(await rowPills('Held plain') === 'code/agent/human-delivered/held: human-delivered limit', `Held row pills were ${await rowPills('Held plain')}.`);
    assert(await rowPills('Held and scheduled') === 'code/agent/held: supervisor-eligible limit', 'A scheduled held task lost its badge.');
    assert(await rowPills('Ordinary open task') === 'code/agent', `An ordinary task showed ${await rowPills('Ordinary open task')}.`);

    // ---- Task detail ------------------------------------------------------------------------------
    await evaluate("[...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes('Held plain')).click()");
    await waitPage("document.querySelector('#task-detail-heading').textContent === 'Held plain'", 'held task detail');
    await waitPage("[...document.querySelectorAll('#task-operator-actions button')].some((button) => button.textContent === 'Release')", 'detail Release button');
    assert(await evaluate("document.querySelector('#detail-held-by-budget').hidden === false"), 'The held-by-budget badge was hidden on task detail.');
    await click('#back-to-projects');
    await openPage();
    await evaluate("[...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes('Ordinary open task')).click()");
    await waitPage("document.querySelector('#task-detail-heading').textContent === 'Ordinary open task'", 'ordinary task detail');
    assert(await evaluate("document.querySelector('#detail-held-by-budget').hidden === true"), 'An ordinary task showed the held badge.');
    assert(await releaseButtons('#task-operator-actions button') === 0, 'An ordinary task offered Release.');

    // ---- Digest list ------------------------------------------------------------------------------
    await openPage();
    await openDigest(3);
    const lines = await evaluate("[...document.querySelectorAll('#digest-content .digest-held-task')].map((line) => line.textContent.replace(/\\s+/g, ' ').trim())");
    assert(lines.length === 3, `The digest listed ${lines.length} held tasks.`);
    assert(lines[0].startsWith('Held plain (task h1), held by the weekly human-delivered agent-task limit at ') && lines[0].includes('a human must release it'), `Human-delivered line was "${lines[0]}".`);
    assert(lines[2].includes('held by the weekly supervisor-eligible agent-task limit at ') && lines[2].includes('new ISO week') && !lines[2].includes('a human must release it'), `Unscheduled supervisor-eligible line was "${lines[2]}".`);
    assert(lines[1].startsWith('Held and scheduled (task h2), held by the weekly supervisor-eligible agent-task limit at ') && lines[1].includes('tries it again after each ISO week starts') && !lines[1].includes('a human must release it'), `Scheduled line was "${lines[1]}".`);
    assert(await evaluate("document.querySelectorAll('#digest-content .digest-held-task time').length") === 3 + 1, 'The held times and the retry time are not <time> elements.');
    assert(await releaseButtons('#digest-content .digest-held-task button') === 3, 'A human did not get a Release button per held task.');

    // ---- Release: one GET, one PATCH with the unchanged definition and planned:false ----------------
    calls.length = 0;
    await evaluate("document.querySelector('#digest-content .digest-held-task button').click()");
    await waitPage("document.querySelector('dialog[open] h2')?.textContent === 'Release held task'", 'the confirmation dialog');
    assert(same(calls, ['GET h1']), `Release read ${JSON.stringify(calls)} before the confirmation.`);
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('Held plain')"), 'The confirmation did not name the task.');
    await evaluate("document.querySelector('dialog[open] button[type=submit]').click()");
    await waitPage("document.querySelector('#digest-content .digest-held h2')?.textContent === 'Held by the weekly budget (2)'", 'the digest after Release');
    assert(same(calls.slice(0, 2), ['GET h1', 'PATCH h1']), `Release sent ${JSON.stringify(calls)}.`);
    assert(calls.filter((call) => call.startsWith('PATCH')).length === 1, 'Release sent more than one PATCH.');
    assert(same(calls.body, { expected_revision: 3, kind: 'code', title: 'Held plain', description: 'Description of Held plain', acceptance_criteria: ['Held plain works'], priority: 2, depends_on: ['n1'], planned: false }), `The PATCH body was ${JSON.stringify(calls.body)}.`);
    assert(tasks.get('h1').lifecycle === 'open', 'The fixture task did not open.');
    await click('#digest-back');
    await openPage();
    assert(await rowPills('Held plain') === 'code/agent/human-delivered', 'The released task still showed the badge.');
    const status = await evaluate("[...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes('Held plain')).querySelector('.status-badge').textContent");
    assert(/ready|open/i.test(status), `The released task showed status "${status}".`);

    // ---- Release from task detail -----------------------------------------------------------------
    await evaluate("[...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes('Held and scheduled')).click()");
    await waitPage("[...document.querySelectorAll('#task-operator-actions button')].some((button) => button.textContent === 'Release')", 'detail Release for the scheduled task');

    // ---- A 409 conflict reloads ------------------------------------------------------------------------
    conflicting.add('h2');
    calls.length = 0;
    const detailReads = hitCount('GET /api/v1/projects/p1/tasks/h2');
    await evaluate("[...document.querySelectorAll('#task-operator-actions button')].find((button) => button.textContent === 'Release').click()");
    await waitPage("document.querySelector('dialog[open] h2')?.textContent === 'Release held task'", 'the dialog for the conflict');
    await evaluate("document.querySelector('dialog[open] button[type=submit]').click()");
    await waitPage("document.querySelector('#detail-held-by-budget').hidden === true && ![...document.querySelectorAll('#task-operator-actions button')].some((button) => button.textContent === 'Release')", 'the reload after the conflict');
    assert(same(calls.slice(0, 2), ['GET h2', 'PATCH h2']), `The conflicting release sent ${JSON.stringify(calls)}.`);
    assert(hitCount('GET /api/v1/projects/p1/tasks/h2') >= detailReads + 2, 'A 409 did not reload the task.');
    assert((await alertText()).includes('changed'), `The conflict was not shown: "${await alertText()}".`);
    assert(await evaluate("document.querySelector('#detail-status').textContent.length > 0"), 'The reloaded task showed no status.');

    // ---- A human's per-project limits: an empty field is the service setting -------------------------------
    await openPage();
    await click('#admission-budget-button');
    await waitPage("document.querySelector('dialog[open] h2')?.textContent === 'Weekly agent-task limits'", 'the limits dialog');
    const fields = () => evaluate("['human_delivered', 'supervisor_eligible'].map((name) => document.querySelector('dialog[open] [name=' + name + ']').value)");
    assert(same(await fields(), ['3', '']), `The dialog showed ${JSON.stringify(await fields())}.`);
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('service setting 100')"), 'The dialog did not show the service setting.');
    await evaluate("(() => { const dialog = document.querySelector('dialog[open]'); dialog.querySelector('[name=human_delivered]').value = ''; dialog.querySelector('[name=supervisor_eligible]').value = '250'; dialog.querySelector('button[type=submit]').click(); })()");
    await waitPage("document.querySelector('#global-alert').textContent.includes('Weekly limits saved')", 'the saved limits');
    assert(same(limits.puts, [{ human_delivered: null, supervisor_eligible: 250 }]), `The limits sent were ${JSON.stringify(limits.puts)}.`);

    // ---- An agent sees no Release -----------------------------------------------------------------------
    actor.kind = 'agent'; actor.role = 'agent';
    await openPage();
    await openDigest(1);
    assert(await releaseButtons('#digest-content button') === 0, 'An agent saw a Release button in the digest.');
    assert(await evaluate("document.querySelectorAll('#digest-content .digest-held-task').length") === 1, 'An agent did not see the held task list.');
    await click('#digest-back');
    await openPage();
    await evaluate("[...document.querySelectorAll('#tasks-list .task-row')].find((item) => item.textContent.includes('Held for the agent check')).click()");
    await waitPage("document.querySelector('#task-detail-heading').textContent === 'Held for the agent check'", 'held task detail for the agent');
    await sleep(200);
    assert(await evaluate("document.querySelector('#detail-held-by-budget').hidden === false"), 'An agent did not see the badge.');
    assert(await releaseButtons('#task-operator-actions button') === 0, 'An agent saw a Release button on task detail.');
    console.log('ok: held tasks');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
