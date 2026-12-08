// Browser test of the task page's "Close job" control (book/src/docs/job-evidence-contract.md).
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_job_close.mjs
//
// A fixture server stands in for the coordinator. The task has four jobs: one whose reporter is gone, one
// whose reporter is still active, one with a terminal result and one already closed. The test checks which
// of them offer the button, that the dialog requires both fields before it sends anything, what request it
// sends, and how the job renders after the close. It then signs in as an agent and checks that no job offers
// the button. Only Node's standard library and Chrome are used.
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

let actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const task = { id: 'task-1', title: 'Fixture task', description: 'Has four jobs.', revision: 1, kind: 'code', lifecycle: 'open', work_status: 'in_progress', created_at: '2026-10-01T00:00:00Z', acceptance_criteria: [] };
const job = (id, label, extra = {}, active = false) => ({ id, label, producer_id: `producer-${id}`, state: 'running', terminal: false, observation_freshness: active ? 'fresh' : 'stale', last_observed_at: '2026-10-01T01:00:00Z', exit_code: null, reconciled_at: null, reporter: { id: `reporter-${id}`, expires_at: '2026-10-08T00:00:00Z', renew_until: '2026-10-08T00:00:00Z', active }, ...extra });
const jobs = [
  job('job-gone', 'Gone reporter'),
  job('job-live', 'Live reporter', {}, true),
  job('job-done', 'Finished job', { state: 'succeeded', terminal: true, exit_code: 0 }),
  job('job-closed', 'Closed job', { reconciled_at: '2026-10-01T02:00:00Z', reconciliation_reason: 'Closed earlier', reconciliation_evidence: 'Earlier evidence' }),
];
const detail = () => ({ ...task, attempts: [], checkpoints: [], workflow: { phase: 'open', blockers: [], next_actions: [], submission: null, activities: [] }, job_evidence: { jobs, reservations: [] }, lifecycle_events: [], replaces: [] });
const closeRequests = [];

const files = { '/': ['web/index.html', 'text/html; charset=utf-8'], '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'], '/style.css': ['web/style.css', 'text/css; charset=utf-8'] };
async function route(request, response) {
  const url = new URL(request.url, 'http://fixture.invalid');
  const path = url.pathname;
  const json = (data) => { response.writeHead(200, { 'Content-Type': 'application/json' }); response.end(JSON.stringify({ data })); };
  if (files[path]) { response.writeHead(200, { 'Content-Type': files[path][1], 'Cache-Control': 'no-store' }); return response.end(await readFile(join(root, files[path][0]))); }
  if (path === '/api/v1/me') return json({ actor, csrf_token: 'csrf' });
  if (path === '/api/v1/projects') return json({ items: projects });
  const closing = path.match(/^\/api\/v1\/projects\/p1\/jobs\/([^/]+)\/close$/);
  if (closing && request.method === 'POST') {
    let body = ''; for await (const chunk of request) body += chunk;
    const parsed = JSON.parse(body);
    closeRequests.push({ job: closing[1], body: parsed, key: request.headers['idempotency-key'] });
    const target = jobs.find((item) => item.id === closing[1]);
    Object.assign(target, { reconciled_at: '2026-10-01T03:00:00Z', reconciliation_reason: parsed.reason, reconciliation_evidence: parsed.evidence, reporter: { ...target.reporter, active: false } });
    return json(target);
  }
  const rest = path.match(/^\/api\/v1\/projects\/p1(\/.*)?$/)?.[1];
  if (rest === '/tasks') return json({ items: [task], next_cursor: null });
  if (rest === '/tasks/archived') return json({ items: [], next_cursor: null });
  if (rest === `/tasks/${task.id}`) return json(detail());
  if (rest === `/tasks/${task.id}/history`) return json({ items: [], next_cursor: null });
  if (rest?.endsWith('/orientation')) return json({ project: projects[0], policy_revision: 1 });
  if (path.startsWith('/api/v1/')) return json({ items: [], next_cursor: null });
  response.writeHead(404); response.end();
}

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
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-job-close-'));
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
    const waitPage = async (expression, label) => {
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline) { if (await evaluate(expression)) return; await sleep(30); }
      throw new Error(`Timed out waiting for ${label}`);
    };

    await send('Page.enable');
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/#/projects/p1/task/${task.id}` });
    await waitPage("document.querySelectorAll('#job-evidence-content .evidence-entry').length === 4", 'task detail with four jobs');

    const entry = (label) => `[...document.querySelectorAll('#job-evidence-content .evidence-entry')].find((node) => node.querySelector('h3').textContent === ${JSON.stringify(label)})`;
    const closeButton = (label) => evaluate(`!!${entry(label)}.querySelector('button[aria-label^="Close job"]')`);

    // Visibility: only a live, unreconciled job whose reporter is not active, and only for a human.
    assert(await closeButton('Gone reporter'), 'A live job with a gone reporter should offer Close job.');
    assert(!(await closeButton('Live reporter')), 'A job with an active reporter must not offer Close job.');
    assert(!(await closeButton('Finished job')), 'A terminal job must not offer Close job.');
    assert(!(await closeButton('Closed job')), 'An already closed job must not offer Close job.');
    assert(await evaluate(`${entry('Gone reporter')}.querySelector('button').textContent === 'View observations'`), 'View observations should stay first.');
    assert(await evaluate(`${entry('Closed job')}.textContent.includes('Operator reconciliation: Closed earlier')`), 'A closed job should show its reconciliation.');

    // The dialog needs both fields before it sends anything.
    const openDialog = () => evaluate(`${entry('Gone reporter')}.querySelector('button[aria-label^="Close job"]').click()`);
    const fill = (id, value) => evaluate(`(() => { const field = document.querySelector('dialog[open] #${id}'); field.value = ${JSON.stringify(value)}; field.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    const submit = () => evaluate("document.querySelector('dialog[open] button[type=submit]').click()");
    await openDialog();
    await waitPage("document.querySelector('dialog[open] #job-close-reason')", 'close dialog');
    assert(await evaluate("[...document.querySelectorAll('dialog[open] label')].every((label) => label.textContent.trim() && label.control?.required)"), 'Each field needs a visible label and to be required.');
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('job-gone')"), 'The dialog should name the job.');
    await submit(); await sleep(200);
    assert(closeRequests.length === 0 && await evaluate("!!document.querySelector('dialog[open]')"), 'An empty form must not send a request or close.');
    await fill('job-close-reason', 'Runner decommissioned'); await submit(); await sleep(200);
    assert(closeRequests.length === 0 && await evaluate("!!document.querySelector('dialog[open]')"), 'A form without evidence must not send a request.');
    await evaluate("document.querySelector('dialog[open] button:not([type=submit])').click()");
    await waitPage("!document.querySelector('dialog[open]')", 'cancelled dialog');
    assert(closeRequests.length === 0 && await closeButton('Gone reporter'), 'Cancel must change nothing.');

    // Submitting sends one request for this job and reloads the task with the job closed.
    await openDialog();
    await waitPage("document.querySelector('dialog[open] #job-close-reason')", 'reopened dialog');
    await fill('job-close-reason', 'Runner decommissioned'); await fill('job-close-evidence', 'Operator confirmed the host is gone');
    await submit();
    await waitPage(`${entry('Gone reporter')}.textContent.includes('Operator reconciliation: Runner decommissioned')`, 'closed job rendering');
    assert(closeRequests.length === 1 && closeRequests[0].job === 'job-gone' && closeRequests[0].body.reason === 'Runner decommissioned' && closeRequests[0].body.evidence === 'Operator confirmed the host is gone' && Object.keys(closeRequests[0].body).length === 2 && closeRequests[0].key, `Unexpected close request ${JSON.stringify(closeRequests)}`);
    assert(await evaluate(`${entry('Gone reporter')}.textContent.includes('Operator confirmed the host is gone')`), 'The evidence should render on the closed job.');
    assert(!(await closeButton('Gone reporter')), 'A closed job must lose its Close job button.');
    assert(await evaluate("document.querySelectorAll('#job-evidence-content .evidence-entry').length === 4 && !document.querySelector('dialog[open]')"), 'The other jobs and the page should be unchanged.');
    assert(await evaluate("document.querySelector('#job-evidence-content').textContent.includes('Operator reconciliation: Closed earlier')"), 'The earlier closed job should still render.');

    // An agent never sees the button.
    actor = { id: 'agent-1', name: 'Agent', role: 'agent', kind: 'agent', session_id: 'agent-session' };
    jobs[0] = job('job-gone', 'Gone reporter');
    await send('Page.reload');
    await waitPage("document.querySelectorAll('#job-evidence-content .evidence-entry').length === 4", 'task detail as agent');
    assert(await evaluate("!document.querySelector('#job-evidence-content button[aria-label^=\"Close job\"]')"), 'An agent must not see Close job.');
    console.log('PASS: Close job appears only for a human on a live job whose reporter is not active, its dialog requires a reason and evidence, one request closes only that job, the closed job renders its reconciliation without the button, and an agent never sees it.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
