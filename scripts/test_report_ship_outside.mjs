// Browser test of the integrator reports page for a result that changes a required check's own workflow
// file (a `fix_target` report with verdict `roster_workflow_changed`): its card is labelled distinctly from a
// privilege gate, names the changed workflow files, and its resolve dialog explains the scripts/ship.py route
// and offers no allow/deny decision, while a privilege gate's dialog still does. The task page's integration
// block names the same finding.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_report_ship_outside.mjs
//
// A fixture server stands in for the coordinator. Only Node's standard library and Chrome are used.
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

const actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const policy = { id: 'p1', name: 'Alpha', policy_revision: 3, review_mode: 'either', recovery_mode: 'agent', lease_seconds: 600, rules: '', agent_rule_editing: false, automatic_integration: true };
const WORKFLOW = '.github/workflows/ci.yml';
// Newest first, as the service lists them: the ship-outside report, then a privilege gate.
const reports = [
  { id: 'report-ship', project_id: 'p1', kind: 'fix_target', task_id: 't1', submission_id: 's1', result_id: 'res1', requires_human: true, created_at: '2026-11-29T10:00:00Z', resolved_at: null,
    details: { verdict: 'roster_workflow_changed', r: '5'.repeat(40), t0: '7'.repeat(40), roster_workflows: [WORKFLOW], blocks_subject: true, reason: 'land it outside the integrator with scripts/ship.py' } },
  { id: 'report-gate', project_id: 'p1', kind: 'privilege_gate', task_id: 't2', submission_id: 's2', result_id: 'res2', requires_human: true, created_at: '2026-11-29T09:00:00Z', resolved_at: null,
    details: { r: '6'.repeat(40), t0: '7'.repeat(40), workflows: [{ path: '.github/workflows/deploy.yml', reasons: ['new_file'] }] } },
];

// A task waiting in integration whose integration is blocked by the ship-outside report.
const blockedTask = {
  id: 't1', title: 'Roster workflow task', description: 'Edits ci.yml.', revision: 2, kind: 'code', lifecycle: 'open', work_status: 'waiting_integration', created_at: '2026-11-29T08:00:00Z', acceptance_criteria: [],
  attempts: [], checkpoints: [], lifecycle_events: [], replaces: [], job_evidence: { jobs: [], reservations: [], job_total: 0 },
  workflow: { phase: 'integration', blockers: [], activities: [], next_actions: ['Integration is blocked: land the change with scripts/ship.py.'],
    submission: { id: 's1', task_id: 't1', kind: 'code', summary: 'Candidate', candidate_revision: '8'.repeat(40), candidate_tree: '9'.repeat(40), candidate_ref: 'refs/fixture', task_revision: 2, project_policy_revision: 3, acceptance_evidence: [] },
    integration_blocked: { report_id: 'report-ship', kind: 'fix_target', verdict: 'roster_workflow_changed', result_revision: '5'.repeat(40), requires_human: true, fix_task: null } },
};

function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ data }));
}
// Serves the dashboard's files and the few API reads the reports page makes.
async function route(request, response) {
  const url = new URL(request.url, 'http://fixture.invalid');
  const path = url.pathname;
  const files = { '/': ['web/index.html', 'text/html; charset=utf-8'], '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'], '/style.css': ['web/style.css', 'text/css; charset=utf-8'] };
  if (files[path]) {
    response.writeHead(200, { 'Content-Type': files[path][1], 'Cache-Control': 'no-store' });
    return response.end(await readFile(join(root, files[path][0])));
  }
  if (path === '/api/v1/me') return json(response, { actor, csrf_token: 'csrf' });
  if (path === '/api/v1/projects') return json(response, { items: projects });
  if (path === '/api/v1/projects/p1/orientation') return json(response, { project: policy, policy_revision: policy.policy_revision });
  if (path === '/api/v1/projects/p1/integrator/reports') return json(response, { items: reports, next_before: null });
  if (path === '/api/v1/projects/p1/tasks/t1') return json(response, blockedTask);
  json(response, { items: [], next_cursor: null });
}

// A free loopback port for Chrome's debugger.
async function unusedPort() {
  const probe = net.createServer();
  probe.listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const { port } = probe.address();
  await new Promise((done) => probe.close(done));
  return port;
}
// Polls a JSON endpoint until `predicate` accepts its value.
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
// Opens a DevTools protocol connection with a promise-returning send().
async function connect(url) {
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
}
// Opens a page target in Chrome and returns its connection plus evaluate/waitPage helpers.
async function openPage(debugPort) {
  const version = await waitFor(`http://127.0.0.1:${debugPort}/json/version`, (value) => Boolean(value.webSocketDebuggerUrl), 'headless Chrome');
  const browser = await connect(version.webSocketDebuggerUrl);
  const target = await browser.send('Target.createTarget', { url: 'about:blank' });
  browser.connection.close();
  const list = await waitFor(`http://127.0.0.1:${debugPort}/json/list`, (items) => items.find((item) => item.id === target.targetId)?.webSocketDebuggerUrl, 'page target');
  const page = await connect(list.find((item) => item.id === target.targetId).webSocketDebuggerUrl);
  const evaluate = async (expression) => {
    const result = await page.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(`${result.exceptionDetails.exception?.description || result.exceptionDetails.text} IN: ${expression.slice(0, 300)}`);
    return result.result.value;
  };
  const waitPage = async (expression, label) => {
    const deadline = Date.now() + 10000;
    while (Date.now() < deadline) { if (await evaluate(expression)) return; await sleep(30); }
    throw new Error(`Timed out waiting for ${label}`);
  };
  return { ...page, evaluate, waitPage };
}

// Reads one report card: heading, badge, facts and whether it offers Resolve.
const cardOf = (id) => `(() => { const card = document.querySelector('[data-report-id="${id}"]'); return card && {
  heading: card.querySelector('h2').textContent, badge: card.querySelector('.status-badge').textContent,
  facts: Object.fromEntries([...card.querySelectorAll('dt')].map((dt) => [dt.textContent, dt.nextElementSibling.textContent])),
  resolve: [...card.querySelectorAll('button')].some((button) => button.textContent === 'Resolve report') }; })()`;
// Opens a card's resolve dialog and reads its title, description and whether it asks for allow/deny.
const dialogOf = (id) => `(() => { [...document.querySelector('[data-report-id="${id}"]').querySelectorAll('button')].find((button) => button.textContent === 'Resolve report').click();
  const dialog = [...document.querySelectorAll('dialog[open]')].pop();
  const read = { title: dialog.querySelector('h2').textContent, description: dialog.querySelector('p.muted').textContent, decision: Boolean(dialog.querySelector('[name=report_decision]')) };
  dialog.close(); dialog.remove(); return read; })()`;

// Checks the two cards and their resolve dialogs.
async function checkReports({ evaluate }) {
  const ship = await evaluate(cardOf('report-ship'));
  assert(ship.heading === 'Must ship outside the integrator', `The ship-outside report needs its own label, saw "${ship.heading}".`);
  assert(ship.badge === 'Needs a person' && ship.resolve, `The ship-outside report needs a person and a Resolve action: ${JSON.stringify(ship)}`);
  assert(ship.facts['Required-check workflow files changed'] === WORKFLOW, `The card must name the changed workflow file: ${JSON.stringify(ship.facts)}`);
  const gate = await evaluate(cardOf('report-gate'));
  assert(gate.heading === 'Privilege gate', `A privilege gate keeps its label, saw "${gate.heading}".`);
  const shipDialog = await evaluate(dialogOf('report-ship'));
  assert(!shipDialog.decision, 'Resolving a ship-outside report must not offer allow or deny.');
  assert(['scripts/ship.py', 'completes the task on its own', 'only after that', 'delivered externally'].every((part) => shipDialog.description.includes(part)), `The dialog must explain the ship route and its fallback: ${shipDialog.description}`);
  const gateDialog = await evaluate(dialogOf('report-gate'));
  assert(gateDialog.decision, 'A privilege gate still asks for allow or deny.');
}

async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-ship-outside-test-'));
  const executable = process.env.CHROME_BIN || 'chromium';
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, ['--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--window-size=1200,800', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra], { stdio: 'ignore' });
  let socket, launchError;
  chrome.on('error', (error) => { launchError = error; });
  try {
    const page = await openPage(debugPort);
    socket = page.connection;
    await page.send('Page.enable');
    await page.send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/#/projects/p1/reports` });
    await page.waitPage("!document.querySelector('#reports-view').hidden && document.querySelectorAll('#reports-list .report-card').length === 2", 'reports page');
    await checkReports(page);
    await page.send('Page.navigate', { url: 'about:blank' });
    await page.send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/#/projects/p1/task/t1` });
    await page.waitPage("document.querySelector('#task-detail-heading')?.textContent === 'Roster workflow task' && [...document.querySelectorAll('#workflow-content strong')].some((node) => node.textContent === 'Integration blocked')", 'task page');
    const block = await page.evaluate("[...document.querySelectorAll('#workflow-content .inline-alert')].find((node) => node.querySelector('strong')?.textContent === 'Integration blocked').textContent");
    assert(block.includes('Report Must ship outside the integrator') && block.includes('report-ship'), `The task page must name the ship-outside finding: ${block}`);
    console.log('PASS: a roster_workflow_changed report is labelled apart from a privilege gate on the reports page and the task page, names the changed workflow file, and its resolve dialog explains the scripts/ship.py route without an allow/deny decision.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
