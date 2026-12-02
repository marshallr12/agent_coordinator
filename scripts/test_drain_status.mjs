// Browser test of the administration page's "Deploy drain" card (book/src/deploy/README.md).
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_drain_status.mjs
//
// A fixture server stands in for the coordinator and answers GET /api/v1/admin/drain-status from one of
// four scripted states: drained, blocking rows beside a parked row, a refused read, and a drained
// answer with a hostile principal name and ids. The test requires the verdict, the per-category counts,
// the holder and age text of each row, that parked rows are labelled as not blocking, that a failed
// refresh replaces a stale "drained" with the error, that markup in service data is shown as text and
// never parsed, and that a refresh of unchanged data changes nothing in the card. Only Node's standard
// library and Chrome are used.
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
const NAMES = ['attempts', 'jobs', 'reservations', 'held_integrations', 'active_integrations', 'recovery_required', 'publication_intents'];
const DESCRIPTIONS = {
  attempts: "another task's current attempt, whatever its state", jobs: 'an unreconciled job whose state is not succeeded, failed or not_started', reservations: 'a held reservation',
  held_integrations: 'a held integration target', active_integrations: 'an active integration activity', recovery_required: 'a parked recovery-required activity; reported, does not block',
  publication_intents: 'a publication intent with no reconciliation whose result is missing or uncertain',
};
const LABELS = { attempts: ['attempt', 'task'], jobs: ['job', 'attempt'], reservations: ['reservation', 'attempt'], held_integrations: ['hold', 'activity'], active_integrations: ['activity', 'subject_task'], recovery_required: ['activity', 'subject_task'], publication_intents: ['activity', 'submission'] };
const row = (category, first, second, state, extra = {}) => ({
  category, id: first, ids: { [LABELS[category][0]]: first, [LABELS[category][1]]: second }, state, project_id: 'project-1',
  holder: { principal_name: 'builder', workstation_id: 'ws-laptop', session_id: 'session-1' }, started_at: '2026-10-13T11:00:00.000Z', age_seconds: 5400, ...extra,
});
const report = (rows, generated_at = '2026-10-13T12:30:00.000Z') => {
  const blocking = Object.entries(rows).filter(([name]) => name !== 'recovery_required').reduce((sum, [, list]) => sum + list.length, 0);
  return {
    generated_at, drained: blocking === 0, blocking_count: blocking, parked_count: (rows.recovery_required || []).length,
    categories: NAMES.map((name) => ({ name, description: DESCRIPTIONS[name], parked: name === 'recovery_required', count: (rows[name] || []).length, rows: rows[name] || [] })),
  };
};
const HOSTILE = '<img src=x onerror="window.__drainXss=1">';
const states = {
  drained: report({}),
  // Two blocking categories and a parked one; the reservation's attempt has no recorded session.
  blocking: report({
    attempts: [row('attempts', 'attempt-1', 'task-1', 'active')],
    jobs: [row('jobs', 'job-1', 'attempt-1', 'running', { age_seconds: 20, started_at: '2026-10-13T12:29:40.000Z' })],
    reservations: [row('reservations', 'reservation-1', 'attempt-9', 'held', { holder: null, project_id: 'project-2' })],
    recovery_required: [row('recovery_required', 'activity-1', 'task-2', 'recovery_required')],
  }),
  hostile: report({ jobs: [row('jobs', `<b>job</b>${HOSTILE}`, 'attempt-1', 'running', { project_id: '<script>window.__drainXss=2</script>', holder: { principal_name: HOSTILE, workstation_id: '<i>ws</i>', session_id: 'session-1' } })] }),
};
let mode = 'drained';
let drainRequests = 0;
// One-shot: serve the next read as the same data with only the service clock and ages moved.
let advanceClock = false;

const files = { '/': ['web/index.html', 'text/html; charset=utf-8'], '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'], '/style.css': ['web/style.css', 'text/css; charset=utf-8'] };
async function route(request, response) {
  const url = new URL(request.url, 'http://fixture.invalid');
  const path = url.pathname;
  const json = (data, status = 200) => { response.writeHead(status, { 'Content-Type': 'application/json' }); response.end(JSON.stringify(status === 200 ? { data } : data)); };
  if (files[path]) { response.writeHead(200, { 'Content-Type': files[path][1], 'Cache-Control': 'no-store' }); return response.end(await readFile(join(root, files[path][0]))); }
  if (path === '/api/v1/me') return json({ actor, csrf_token: 'csrf' });
  if (path === '/api/v1/admin/drain-status') {
    drainRequests += 1;
    if (mode === 'error') return json({ error: { code: 'internal_error', message: 'The drain snapshot failed.' } }, 500);
    const data = structuredClone(states[mode]);
    if (advanceClock) { data.generated_at = '2026-10-13T12:30:03.000Z'; data.categories.forEach((category) => category.rows.forEach((item) => { if (item.age_seconds >= 60) item.age_seconds += 3; })); }
    return json(data);
  }
  if (path === '/api/v1/admin/clock') return json({ clock_state: { status: 'ready' } });
  if (path === '/api/v1/admin/restore') return json({ items: [], next_cursor: null });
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
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-drain-status-'));
  const executable = process.env.CHROME_BIN || (process.platform === 'win32' ? 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe' : 'chromium');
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
      throw new Error(`Timed out waiting for ${label}`);
    };
    await send('Page.enable');
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    // The page binds its navigation once it has loaded the actor, so click until the view opens.
    await waitPage("(document.querySelector('.nav-item[data-view=admin]')?.click(), document.querySelector('#admin-view') && !document.querySelector('#admin-view').hidden && document.querySelector('#drain-status')?.children.length)", 'the first drain status');

    const card = (expression) => evaluate(`(() => { const card = document.querySelector('#drain-status'); return ${expression}; })()`);
    // Refreshes through the card's own button and waits for the read it triggers to be drawn.
    const refresh = async (state, ready) => {
      mode = state;
      const before = drainRequests;
      await evaluate("document.querySelector('#refresh-drain').click()");
      await waitPage(ready, `the ${state} drain status`);
      assert(drainRequests > before, `${state}: the refresh button must read the endpoint`);
    };
    const summary = () => card("card.querySelector('.inline-alert')?.textContent");
    const categoryText = (name) => card(`card.querySelector('[data-category=${name}]')?.textContent`);

    // Drained: a success verdict, all seven categories with zero counts and no rows, and the advisory note.
    assert((await card("card.querySelectorAll('[data-category]').length")) === 7, 'drained: every category must be listed');
    assert((await summary()) === 'Drained: nothing would block a deploy.', `drained: unexpected verdict ${await summary()}`);
    assert(await card("card.querySelector('.inline-alert').classList.contains('success') && card.querySelectorAll('.drain-row').length === 0"), 'drained: no rows and a success style');
    assert((await card('card.textContent')).includes('scripts/drain_check.py remains the deploy gate'), 'drained: the card must say the script remains the gate');
    for (const name of NAMES) assert((await categoryText(name)).includes(`${name.replace(/_/g, ' ')}: 0`), `drained: ${name} must show a zero count`);

    // Blocking rows beside a parked row.
    await refresh('blocking', "document.querySelectorAll('#drain-status .drain-row').length === 4");
    assert((await summary()) === 'Not drained: 3 blocking rows. 1 parked row does not block.', `blocking: unexpected verdict ${await summary()}`);
    assert(await card("card.querySelector('.inline-alert').classList.contains('warning')"), 'blocking: the verdict must be a warning');
    const attempts = await categoryText('attempts');
    assert(attempts.includes('attempts: 1') && attempts.includes('attempt attempt-1 · task task-1') && attempts.includes('active') && attempts.includes('project project-1'), `blocking: attempts row ${attempts}`);
    assert(attempts.includes('Holder: builder on ws-laptop (session session-1)'), `blocking: holder text ${attempts}`);
    assert(attempts.includes('(90 min ago)'), `blocking: the age of 5400 s must read 90 min ago: ${attempts}`);
    assert((await categoryText('jobs')).includes('(under a minute ago)'), `blocking: a 20 s age must read under a minute: ${await categoryText('jobs')}`);
    const reservations = await categoryText('reservations');
    assert(reservations.includes('Holder: no recorded holder') && reservations.includes('project project-2'), `blocking: a holder-less row must say so: ${reservations}`);
    const parked = await categoryText('recovery_required');
    assert(parked.includes('recovery required: 1') && parked.includes('parked, does not block') && parked.includes('activity activity-1 · subject_task task-2'), `blocking: parked row ${parked}`);
    assert(await card("card.querySelector('[data-category=recovery_required] .status-badge.report-resolved') && !card.querySelector('[data-category=jobs] .drain-category-head .status-badge')"), 'blocking: only the parked category carries the parked badge');
    assert((await card("card.querySelector('[data-category=held_integrations]').textContent")).includes('held integrations: 0'), 'blocking: empty categories stay listed with their count');

    // A refresh whose data only moved the service clock and the ages must not touch the card.
    await evaluate("window.__drainMutations = 0; window.__drainObserver = new MutationObserver((records) => { window.__drainMutations += records.length; }); window.__drainObserver.observe(document.querySelector('#drain-status'), { subtree: true, childList: true, characterData: true, attributes: true });");
    advanceClock = true;
    const before = drainRequests;
    await evaluate("document.querySelector('#refresh-drain').click()");
    for (let waited = 0; drainRequests === before && waited < 100; waited += 1) await sleep(30);
    await sleep(300);
    advanceClock = false;
    assert(drainRequests > before, 'unchanged: the refresh must read the endpoint');
    assert((await evaluate('window.__drainObserver.takeRecords().length + window.__drainMutations')) === 0, 'unchanged: a refresh of unchanged data must record no DOM mutation in the card');
    await evaluate('window.__drainObserver.disconnect()');

    // Markup in service data is shown as text and never parsed.
    await refresh('hostile', "document.querySelector('#drain-status .drain-row')");
    assert(await card("card.querySelectorAll('img, b, i, script').length === 0 && window.__drainXss === undefined"), 'hostile: markup from the service must not be parsed');
    const hostile = await categoryText('jobs');
    assert(hostile.includes('<b>job</b>') && hostile.includes(HOSTILE) && hostile.includes('<script>window.__drainXss=2</script>') && hostile.includes('<i>ws</i>'), `hostile: the raw text must be visible: ${hostile}`);

    // A refused read replaces the verdict with the error, never a stale "drained" or "not drained".
    await refresh('drained', "document.querySelector('#drain-status .inline-alert.success')");
    await refresh('error', "document.querySelector('#drain-status .inline-alert.error')");
    assert((await card('card.children.length')) === 1, 'error: the card must show the error alone');
    assert((await card("card.querySelector('.inline-alert.error').textContent")) === 'Deploy drain status could not be read: The drain snapshot failed.', `error: ${await card('card.textContent')}`);
    assert(await card("card.querySelector('.inline-alert.error').getAttribute('role') === 'alert' && !card.textContent.includes('Drained')"), 'error: the error must be announced and no verdict shown');
    // And the next good read recovers.
    await refresh('blocking', "document.querySelectorAll('#drain-status .drain-row').length === 4");
    assert(!(await card("card.querySelector('.inline-alert.error')")), 'recovery: the error must clear after a good read');

    // Narrow window: nothing overflows.
    await send('Emulation.setDeviceMetricsOverride', { width: 360, height: 800, deviceScaleFactor: 1, mobile: true });
    await sleep(200);
    assert(await card("card.scrollWidth <= card.clientWidth + 1 && document.documentElement.scrollWidth <= innerWidth + 1"), 'the card overflows a 360px window');
    console.log('PASS: the deploy drain card shows the verdict, counts, parked rows, holders and ages, escapes service text, reports a failed read instead of a stale verdict, and refreshes unchanged data without mutation.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
