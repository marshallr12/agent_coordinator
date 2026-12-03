// Browser test of bulk report resolution on the integrator reports page: checkboxes appear only on reports
// the service marks `bulk_resolvable` and only for a human, "Resolve selected" posts the exact body (the
// selected report ids in list order, and one note), and a 409 names every refused report id.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_report_housekeeping.mjs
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

const human = { id: 'op-1', name: 'Operator', role: 'admin', kind: 'human', session_id: 'browser-1' };
const agent = { id: 'agent-1', name: 'Agent', role: 'agent', kind: 'agent', session_id: 'agent-session' };
let actor = human;
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const policy = { id: 'p1', name: 'Alpha', policy_revision: 3, review_mode: 'either', recovery_mode: 'agent', lease_seconds: 600, rules: '', agent_rule_editing: false, automatic_integration: true };
const report = (id, kind, extra = {}) => ({ id, project_id: 'p1', kind, task_id: null, submission_id: null, result_id: null, dedupe_key: id, details: { check_name: `check ${id}` },
  requires_human: false, bulk_resolvable: false, created_at: '2026-11-29T10:00:00Z', resolved_at: null, resolved_by: null, resolution_note: null, resolution_kind: null, decision: null, allowed: false, ...extra });
// In the order the page shows them: three the service allows in bulk, then four it does not.
const reports = [
  report('report-a', 'flaky', { bulk_resolvable: true }),
  report('report-b', 'flaky', { bulk_resolvable: true }),
  report('report-c', 'flaky', { bulk_resolvable: true }),
  report('report-gate', 'privilege_gate', { requires_human: true, result_id: 'res1' }),
  report('report-fix', 'fix_target', { requires_human: false, details: { verdict: 'target_failing', check_name: 'Tests' } }),
  report('report-human', 'target_rewritten', { requires_human: true }),
  report('report-done', 'flaky', { resolved_at: '2026-11-30T10:00:00Z', resolved_by: 'op-1', resolution_kind: 'human', resolution_note: 'Done.' }),
];
const BULK_IDS = ['report-a', 'report-b', 'report-c'];
// Every bulk-resolve request the fixture received, and the refusal to answer the next one with.
const bulkPosts = [];
let refuseNext = null;

function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ data }));
}
async function readBody(request) {
  let body = '';
  for await (const chunk of request) body += chunk;
  return body;
}
// Serves the dashboard's files and the few API calls the reports page makes.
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
  if (path === '/api/v1/projects/p1/integrator/reports/bulk-resolve' && request.method === 'POST') {
    const raw = await readBody(request);
    bulkPosts.push({ raw, body: JSON.parse(raw) });
    if (refuseNext) {
      const refusal = refuseNext; refuseNext = null;
      response.writeHead(409, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
      return response.end(JSON.stringify({ error: { code: 'reports_not_bulk_resolvable', message: 'Some of these reports cannot be resolved in bulk. Nothing was changed.', details: { reports: refusal } } }));
    }
    const { report_ids: ids, note } = JSON.parse(raw);
    const resolved = reports.filter((item) => ids.includes(item.id));
    resolved.forEach((item) => Object.assign(item, { bulk_resolvable: false, resolved_at: '2026-12-01T10:00:00Z', resolved_by: human.id, resolution_kind: 'human', resolution_note: note }));
    return json(response, { project_id: 'p1', resolved });
  }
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

// The ids of the report cards that carry a selection checkbox, and the toolbar's visibility.
const BOXES = `[...document.querySelectorAll('#reports-list .report-card')].filter((card) => card.querySelector('input[data-report-select]')).map((card) => card.dataset.reportId)`;
const TOOLBAR_SHOWN = "!document.querySelector('#reports-bulk').hidden";
const ALERT = "document.querySelector('#global-alert').textContent";

async function loadPage(page, serverPort) {
  await page.send('Page.navigate', { url: 'about:blank' });
  await page.send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/#/projects/p1/reports` });
  await page.waitPage(`document.querySelector('#reports-view')?.hidden === false && document.querySelectorAll('#reports-list .report-card').length === ${reports.length}`, 'reports page');
}

// Checkboxes appear only on bulk_resolvable reports, and only for a human.
async function checkBoxes(page, serverPort) {
  assert(JSON.stringify(await page.evaluate(BOXES)) === JSON.stringify(BULK_IDS), `A human must see checkboxes on exactly the bulk_resolvable reports, saw ${JSON.stringify(await page.evaluate(BOXES))}.`);
  assert(await page.evaluate(TOOLBAR_SHOWN), 'The Resolve selected button must show for a human when a report is bulk_resolvable.');
  actor = agent;
  await loadPage(page, serverPort);
  assert((await page.evaluate(BOXES)).length === 0 && !(await page.evaluate(TOOLBAR_SHOWN)), 'An agent must see no checkboxes and no Resolve selected button, even on bulk_resolvable reports.');
  actor = human;
  await loadPage(page, serverPort);
}

// Selects two reports and resolves them: the request body is exact and the page shows the result.
async function checkResolve(page) {
  await page.evaluate(`document.querySelector('[data-report-id="report-c"] input[data-report-select]').click(); document.querySelector('[data-report-id="report-a"] input[data-report-select]').click()`);
  await page.waitPage("document.querySelector('#reports-selected-count').textContent === '2 selected'", 'selection count');
  await page.evaluate("document.querySelector('#resolve-selected-reports').click()");
  await page.waitPage("document.querySelector('dialog[open] #workflow-resolution_note')", 'bulk resolve dialog');
  await page.evaluate("document.querySelector('dialog[open] #workflow-resolution_note').value = 'Known flake, tracked elsewhere.'; document.querySelector('dialog[open] button[type=submit]').click()");
  const deadline = Date.now() + 10000;
  while (bulkPosts.length < 1 && Date.now() < deadline) await sleep(30);
  assert(bulkPosts.length === 1, `Expected one bulk-resolve request, saw ${bulkPosts.length}.`);
  const expected = JSON.stringify({ report_ids: ['report-a', 'report-c'], note: 'Known flake, tracked elsewhere.' });
  assert(bulkPosts[0].raw === expected, `The request body must be exactly ${expected}, saw ${bulkPosts[0].raw}.`);
  await page.waitPage(`${ALERT}.includes('2 reports resolved')`, 'success message');
  await page.waitPage("document.querySelector('[data-report-id=report-a] .status-badge').textContent === 'Resolved by a person'", 'resolved card');
  assert(JSON.stringify(await page.evaluate(BOXES)) === JSON.stringify(['report-b']), 'Resolved reports must lose their checkboxes.');
  assert(await page.evaluate("document.querySelector('#reports-selected-count').textContent === '0 selected'"), 'The selection must clear after the resolution.');
}

// A refused bulk call names every refused id and the page keeps its reports.
async function checkRefusal(page) {
  await page.evaluate("document.querySelector('[data-report-id=report-b] input[data-report-select]').click()");
  refuseNext = [{ report_id: 'report-b', reason: 'already_resolved' }, { report_id: 'report-zzz', reason: 'unknown' }];
  await page.evaluate("document.querySelector('#resolve-selected-reports').click()");
  await page.waitPage("document.querySelector('dialog[open] #workflow-resolution_note')", 'second dialog');
  await page.evaluate("document.querySelector('dialog[open] #workflow-resolution_note').value = 'Again.'; document.querySelector('dialog[open] button[type=submit]').click()");
  await page.waitPage(`${ALERT}.includes('Nothing was resolved')`, 'refusal message');
  const message = await page.evaluate(ALERT);
  assert(message.includes('report-b (already resolved)') && message.includes('report-zzz (not found)'), `The refusal must list each refused id with its reason: ${message}`);
  assert(bulkPosts.length === 2 && bulkPosts[1].raw === JSON.stringify({ report_ids: ['report-b'], note: 'Again.' }), `The refused request body was not exact: ${bulkPosts[1]?.raw}`);
  assert(await page.evaluate("document.querySelector('[data-report-id=report-b] .status-badge').textContent === 'Open'"), 'A refused bulk call must leave the report open.');
}

async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-report-housekeeping-test-'));
  const executable = process.env.CHROME_BIN || 'chromium';
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, ['--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--window-size=1200,800', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra], { stdio: 'ignore' });
  let socket, launchError;
  chrome.on('error', (error) => { launchError = error; });
  try {
    const page = await openPage(debugPort);
    socket = page.connection;
    await page.send('Page.enable');
    await loadPage(page, serverPort);
    await checkBoxes(page, serverPort);
    await checkResolve(page);
    await checkRefusal(page);
    console.log('PASS: checkboxes appear only on bulk_resolvable reports and only for a human, Resolve selected posts the exact request body, and a 409 lists every refused report id.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
