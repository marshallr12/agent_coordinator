// Browser test of the Task queue's "Schedule openings" dialog.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_bulk_schedule.mjs
//
// A fixture server stands in for the coordinator, keeps every planned task's revision and schedule, and
// records each request in order with its body. The test requires that scheduling three tasks with a first
// opening and a spacing sends exactly one GET and one PATCH per task, strictly one task at a time, with
// the pattern's RFC 3339 times, the detail's revision and the detail's own definition (prerequisites
// included); that a task changed since listing is skipped without a PATCH, a refusal is shown with its
// message while the others succeed, and a network failure stops the batch and leaves the rest not
// attempted; that clearing sends null while unselected and unchanged rows and past times send nothing;
// that the button is absent for agents and when nothing is plannable; and that the dialog is keyboard
// operable, labelled and fits a phone. Only Node's standard library and Chrome are used.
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
const HOUR = 3600000;

// ---- Fixture data ------------------------------------------------------------------------------
let actor;
const projects = [{ id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', target_branch: 'main' }];
const farFuture = (days) => new Date(Date.UTC(2031, 0, days, 9, 0, 0)).toISOString();
// Detail records are the source of truth; list items omit depends_on and carry a short description.
let details;
// [id, priority, created day, not_before]; listed order under the default sort is s-2 s-3 s-4 s-1 s-5.
const planned = [['s-1', 2, 1, farFuture(1)], ['s-2', 0, 2, null], ['s-3', 1, 3, farFuture(3)], ['s-4', 1, 4, null], ['s-5', 3, 5, null]];
function resetFixture({ human = true, withPlanned = true } = {}) {
  actor = { id: 'op-1', name: 'Operator', role: 'admin', kind: human ? 'human' : 'agent', session_id: 'browser-1' };
  details = new Map();
  if (withPlanned) for (const [id, priority, day, notBefore] of planned) {
    details.set(id, {
      id, title: `Planned ${id}`, description: `Full description of ${id}.\nSecond line.`, kind: id === 's-4' ? 'general' : 'code', priority, lifecycle: 'planned', work_status: 'planned',
      revision: 3, created_at: `2026-10-0${day}T00:00:00Z`, ready_since: `2026-10-0${day}T00:00:00Z`, not_before: notBefore, current_attempt_id: null, activity_kind: null, archived_at: null,
      acceptance_criteria: [`First criterion of ${id}`, `Second criterion of ${id}`], depends_on: id === 's-3' ? ['dep-a', 'dep-b'] : [],
    });
  }
  details.set('r-1', { id: 'r-1', title: 'Ready task', description: 'ready', kind: 'code', priority: 0, lifecycle: 'open', work_status: 'ready', revision: 1, created_at: '2026-10-01T00:00:00Z', ready_since: '2026-10-01T00:00:00Z', not_before: null, current_attempt_id: null, activity_kind: null, archived_at: null, acceptance_criteria: [], depends_on: [] });
  if (withPlanned) details.set('o-1', { id: 'o-1', title: 'Owned planned', description: 'owned', kind: 'code', priority: 0, lifecycle: 'planned', work_status: 'planned', revision: 1, created_at: '2026-10-01T00:00:00Z', ready_since: '2026-10-01T00:00:00Z', not_before: null, current_attempt_id: 'attempt-1', activity_kind: null, archived_at: null, acceptance_criteria: [], depends_on: [] });
}
const listItem = (task) => { const { depends_on, ...rest } = task; return { ...rest, description: 'short' }; };

// ---- Fixture server ------------------------------------------------------------------------------
// The recorded calls to task detail and edit endpoints, in arrival order.
let calls = [], active = 0, maxActive = 0;
// Per-task scripted behavior: drift = another edit lands before the detail read; refuse = a status and message; drop = the connection dies after the response headers, which the page cannot read as an answer (a dead connection before them would be retried by Chrome itself).
let drift = new Set(), refuse = new Map(), drop = new Set();
function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify(status < 400 ? { data } : data));
}
const readBody = async (request) => { let text = ''; for await (const chunk of request) text += chunk; return text ? JSON.parse(text) : null; };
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
  if (path === '/api/v1/projects/p1/tasks') return json(response, { items: [...details.values()].map(listItem), next_cursor: null });
  if (path === '/api/v1/projects/p1/orientation') return json(response, { project: projects[0], policy_revision: 1 });
  const match = path.match(/^\/api\/v1\/projects\/p1\/tasks\/([^/]+)$/);
  if (match) {
    const id = decodeURIComponent(match[1]), task = details.get(id);
    active++; maxActive = Math.max(maxActive, active);
    try {
      await sleep(25);
      if (request.method === 'GET') {
        calls.push({ method: 'GET', id });
        if (!task) return json(response, { error: { code: 'not_found', message: 'No such task.' } }, 404);
        if (drift.has(id)) { task.revision += 1; drift.delete(id); }
        return json(response, task);
      }
      if (request.method === 'PATCH') {
        const body = await readBody(request);
        calls.push({ method: 'PATCH', id, body });
        if (drop.has(id)) { response.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': '500' }); response.write('{"data":'); await sleep(20); request.socket.destroy(); return; }
        if (refuse.has(id)) { const [status, message] = refuse.get(id); return json(response, { error: { code: status === 403 ? 'forbidden' : 'revision_conflict', message } }, status); }
        if (body.expected_revision !== task.revision) return json(response, { error: { code: 'revision_conflict', message: 'Read the latest task revision before editing.' } }, 409);
        task.revision += 1; if ('not_before' in body) task.not_before = body.not_before;
        return json(response, task);
      }
    } finally { active--; }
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
async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-bulk-test-'));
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
      await waitPage("document.querySelectorAll('#tasks-list .task-row').length > 0 || document.querySelector('#tasks-state:not([hidden])')", 'task queue');
      await sleep(100);
    };
    const buttonShown = () => evaluate("(() => { const button = document.querySelector('#schedule-openings-button'); return Boolean(button) && !button.hidden && button.offsetParent !== null; })()");
    const openDialog = async () => { await click('#schedule-openings-button'); await waitPage("document.querySelector('dialog.schedule-dialog[open] .schedule-row')", 'schedule dialog'); };
    const rowTitles = () => evaluate("[...document.querySelectorAll('dialog[open] .schedule-pick')].map((label) => label.textContent)");
    const check = (index) => evaluate(`document.querySelector('#schedule-pick-${index}').click()`);
    const setWhen = (index, value) => evaluate(`document.querySelector('#schedule-when-${index}').value = ${JSON.stringify(value)}`);
    const whenValues = () => evaluate("[...document.querySelectorAll('dialog[open] .schedule-row input[type=datetime-local]')].map((input) => input.value)");
    const save = () => click('dialog[open] .dialog-actions button[type=submit]');
    const results = () => evaluate("[...document.querySelectorAll('dialog[open] .schedule-result')].map((item) => item.textContent)");
    const finished = () => waitPage("[...document.querySelectorAll('dialog[open] .dialog-actions button')].some((button) => button.textContent === 'Close' && !button.disabled)", 'finished batch');
    const closeDialog = async () => { await evaluate("document.querySelector('dialog[open]')?.close()"); };
    // A local datetime-local string `hours` from now, on a whole minute, and its instant in RFC 3339.
    const localIn = (hours) => evaluate(`(() => { const date = new Date(Date.now() + ${hours} * 3600000); date.setSeconds(0, 0); const pad = (n) => String(n).padStart(2, '0'); return \`\${date.getFullYear()}-\${pad(date.getMonth() + 1)}-\${pad(date.getDate())}T\${pad(date.getHours())}:\${pad(date.getMinutes())}\`; })()`);
    const localOf = (iso) => evaluate('(() => { const date = new Date(' + JSON.stringify(iso) + '), pad = (n) => String(n).padStart(2, "0"); return date.getFullYear() + "-" + pad(date.getMonth() + 1) + "-" + pad(date.getDate()) + "T" + pad(date.getHours()) + ":" + pad(date.getMinutes()); })()');
    const instant = (local) => evaluate(`new Date(${JSON.stringify(local)}).toISOString()`);
    const fresh = async (options) => { resetFixture(options); calls = []; drift = new Set(); refuse = new Map(); drop = new Set(); maxActive = 0; await openQueue(); };
    const rfc3339 = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$/;

    // ---- 1. Button visibility ----------------------------------------------------------------------
    await fresh({ human: false });
    assert(!await buttonShown(), 'The button must be absent for a non-human actor.');
    await fresh({ withPlanned: false });
    assert(!await buttonShown(), 'The button must be absent when no planned task is listed.');
    await fresh();
    assert(await buttonShown(), 'The button must be shown to a human when planned tasks are listed.');
    assert(await evaluate("document.querySelector('#schedule-openings-button').dataset.mutation === 'true'"), 'The button must be a mutation control.');

    // ---- 2. The dialog: contents, labels, keyboard, phone width ------------------------------------
    await openDialog();
    const order = await rowTitles();
    assert(same(order, ['Planned s-2', 'Planned s-3', 'Planned s-4', 'Planned s-1', 'Planned s-5']), `The rows must be the editable planned tasks in the queue's sort order: ${JSON.stringify(order)}`);
    const unlabelled = await evaluate(`[...document.querySelectorAll('dialog[open] input, dialog[open] select')].filter((control) => !control.labels || ![...control.labels].some((label) => label.textContent.trim())).map((control) => control.id)`);
    assert(unlabelled.length === 0, `Every control needs a visible label: ${unlabelled.join(', ')}`);
    assert(await evaluate("[...document.querySelectorAll('dialog[open] .schedule-row')].every((row) => row.querySelector('.schedule-current').textContent.length > 0)"), 'Each row must show its current opening.');
    assert(await evaluate("document.querySelector('#schedule-pick-3').closest('.schedule-row').querySelector('.schedule-current').textContent.startsWith('Opens ')"), 'A scheduled task must show its opening.');
    await evaluate("document.querySelector('#schedule-pick-0').focus()");
    await send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    await send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32 });
    assert(await evaluate("document.querySelector('#schedule-pick-0').checked"), 'Space must toggle a row from the keyboard.');
    await check(0);
    const focusable = await evaluate("[...document.querySelectorAll('dialog[open] input, dialog[open] select, dialog[open] button')].every((control) => control.tabIndex >= 0 && !control.disabled)");
    assert(focusable, 'Every dialog control must be reachable by keyboard.');
    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 740, deviceScaleFactor: 1, mobile: true });
    await sleep(150);
    const fit = await evaluate(`(() => { const dialog = document.querySelector('dialog[open]'), box = dialog.getBoundingClientRect(); const form = dialog.querySelector('form'); const outside = [...dialog.querySelectorAll('input, select, button, label')].filter((node) => { const rect = node.getBoundingClientRect(); return rect.width > 0 && (rect.right > box.right + 1 || rect.left < box.left - 1); }).map((node) => node.id || node.textContent); return { fits: box.left >= 0 && box.right <= innerWidth + 1, overflow: form.scrollWidth > form.clientWidth + 1, outside }; })()`);
    assert(fit.fits && !fit.overflow && fit.outside.length === 0, `The dialog must fit a 375px screen: ${JSON.stringify(fit)}`);
    await send('Emulation.clearDeviceMetricsOverride');
    await closeDialog();

    // ---- 3. Pattern: three tasks, first opening T, spacing 2 hours ---------------------------------
    await fresh();
    const first = await localIn(48), firstMs = Date.parse(await instant(first));
    await openDialog();
    for (const index of [0, 1, 2]) await check(index);
    await evaluate(`(() => { document.querySelector('#schedule-first').value = ${JSON.stringify(first)}; const spacing = document.querySelector('#schedule-spacing'); spacing.value = '2'; document.querySelector('#schedule-unit').value = '3600'; })()`);
    await click('.schedule-pattern .button');
    const filled = await whenValues();
    assert(filled[0] === first && Date.parse(await instant(filled[1])) === firstMs + 2 * HOUR && Date.parse(await instant(filled[2])) === firstMs + 4 * HOUR, `The pattern must fill the checked rows in listed order: ${JSON.stringify(filled)}`);
    assert(filled[3] === await localOf(farFuture(1)) && filled[4] === '', `Unchecked rows must keep their times: ${JSON.stringify(filled)}`);
    await save(); await finished();
    const sent = calls;
    assert(same(sent.map((call) => `${call.method} ${call.id}`), ['GET s-2', 'PATCH s-2', 'GET s-3', 'PATCH s-3', 'GET s-4', 'PATCH s-4']), `Expected one detail read then one PATCH per task, in order: ${sent.map((call) => `${call.method} ${call.id}`).join(', ')}`);
    assert(maxActive === 1, `Requests must be sequential, but ${maxActive} overlapped.`);
    const expectTimes = [firstMs, firstMs + 2 * HOUR, firstMs + 4 * HOUR].map((ms) => new Date(ms).toISOString());
    const patches = sent.filter((call) => call.method === 'PATCH');
    patches.forEach((patch, index) => {
      const id = patch.id, task = details.get(id), original = planned.find(([name]) => name === id);
      assert(rfc3339.test(patch.body.not_before) && patch.body.not_before === expectTimes[index], `${id}: not_before ${patch.body.not_before} should be ${expectTimes[index]}.`);
      const expected = { expected_revision: 3, kind: task.kind, title: task.title, description: task.description, acceptance_criteria: task.acceptance_criteria, priority: task.priority, depends_on: task.depends_on, planned: true, not_before: expectTimes[index] };
      assert(same(Object.keys(patch.body).sort(), Object.keys(expected).sort()), `${id}: unexpected body keys ${Object.keys(patch.body)}`);
      for (const key of Object.keys(expected)) assert(same(patch.body[key], expected[key]), `${id}: ${key} was ${JSON.stringify(patch.body[key])}, expected ${JSON.stringify(expected[key])}.`);
      assert(original, 'fixture');
    });
    assert(same(patches[1].body.depends_on, ['dep-a', 'dep-b']), 'A task with prerequisites must keep them.');
    assert(patches[2].body.kind === 'general', 'The kind must come from the detail.');
    const shown = await results();
    assert(shown.length === 3 && shown.every((line) => line.includes('Scheduled')), `Each task should be reported Scheduled: ${JSON.stringify(shown)}`);
    await closeDialog();
    await waitPage("document.querySelector('#tasks-list .task-row')", 'queue after batch');

    // ---- 4. Drift, refusals ------------------------------------------------------------------------
    await fresh();
    await openDialog();
    const later = await localIn(72);
    drift.add('s-3'); refuse.set('s-4', [409, 'Only unowned open or planned tasks can be edited.']); refuse.set('s-1', [403, 'You may not schedule this task.']);
    for (const index of [0, 1, 2, 3, 4]) { await check(index); await setWhen(index, await localIn(72 + index)); }
    await save(); await finished();
    const kinds = calls.map((call) => `${call.method} ${call.id}`);
    assert(same(kinds, ['GET s-2', 'PATCH s-2', 'GET s-3', 'GET s-4', 'PATCH s-4', 'GET s-1', 'PATCH s-1', 'GET s-5', 'PATCH s-5']), `A changed task must be skipped without a PATCH, and a refusal must not stop the batch: ${kinds.join(', ')}`);
    const outcome = await results();
    assert(outcome[0].includes('Scheduled') && outcome[1].includes('Skipped') && outcome[1].includes('Changed since listed'), `Drifted task: ${outcome[1]}`);
    assert(outcome[2].includes('Refused') && outcome[2].includes('Only unowned open or planned tasks can be edited.'), `Refusal needs its message: ${outcome[2]}`);
    assert(outcome[3].includes('Refused') && outcome[3].includes('You may not schedule this task.'), `Refusal needs its message: ${outcome[3]}`);
    assert(outcome[4].includes('Scheduled'), `The batch must continue after refusals: ${outcome[4]}`);
    assert(later.length > 0, 'fixture');
    await closeDialog();

    // ---- 5. Clearing, unselected rows, unchanged rows, past times ----------------------------------
    await fresh();
    await openDialog();
    // Listed: s-2 (none), s-3 (scheduled), s-4 (none), s-1 (scheduled), s-5 (none).
    await check(1); await check(0); await check(3);
    await setWhen(2, await localIn(100));
    await click('.schedule-pattern .button:nth-of-type(2)');
    assert(same((await whenValues()).map((value) => value === ''), [true, true, false, true, true]), 'Clear checked rows must empty only the checked rows.');
    await save(); await finished();
    assert(same(calls.map((call) => `${call.method} ${call.id}`), ['GET s-3', 'PATCH s-3', 'GET s-1', 'PATCH s-1']), `Only rows that change send anything; unselected and unchanged rows send nothing: ${calls.map((call) => `${call.method} ${call.id}`).join(', ')}`);
    assert(calls.filter((call) => call.method === 'PATCH').every((call) => call.body.not_before === null && call.body.planned === true), 'Clearing must send not_before null.');
    assert((await results()).every((line) => line.includes('Cleared')), 'Cleared rows must be reported.');
    await closeDialog();

    await fresh();
    await openDialog();
    await check(0); await check(1);
    await setWhen(0, await localIn(30)); await setWhen(1, await localIn(-2));
    await save();
    await waitPage("document.querySelector('dialog[open] .inline-alert.error:not([hidden])')", 'past-time refusal');
    assert(calls.length === 0, `A past time must be refused before any request: ${JSON.stringify(calls)}`);
    assert((await evaluate("document.querySelector('dialog[open] .inline-alert.error').textContent")).includes('Planned s-3'), 'The refusal must name the task.');
    await check(1); await check(0);
    await save();
    assert(calls.length === 0, 'Nothing checked and nothing changed must send nothing.');
    await closeDialog();

    // ---- 6. An uncertain failure stops the batch ---------------------------------------------------
    await fresh();
    await openDialog();
    drop.add('s-3');
    for (const index of [0, 1, 2, 3]) { await check(index); await setWhen(index, await localIn(200 + index)); }
    await save(); await finished();
    const stopped = calls.map((call) => `${call.method} ${call.id}`);
    assert(same(stopped, ['GET s-2', 'PATCH s-2', 'GET s-3', 'PATCH s-3']), `An uncertain failure must stop the batch: ${stopped.join(', ')}`);
    const last = await results();
    assert(last[0].includes('Scheduled') && last[1].includes('Uncertain') && last[2].includes('Not attempted') && last[3].includes('Not attempted'), `The rest must be listed as not attempted: ${JSON.stringify(last)}`);
    assert(await evaluate("Boolean(document.querySelector('#global-alert:not([hidden]) button'))"), 'The retained request must offer Retry request.');

    console.log('PASS: the button follows actor and plannable tasks; the dialog is labelled, keyboard operable and fits a phone; a pattern sends one detail read and one PATCH per task, in order and one at a time, with RFC 3339 times, the detail revision and the detail definition including prerequisites; changed tasks are skipped, refusals are shown with their messages, an uncertain failure stops the batch; clearing sends null while unselected, unchanged and past rows send nothing.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => { server.closeAllConnections?.(); server.close(done); });
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
