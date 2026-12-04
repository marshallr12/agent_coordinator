import { createServer } from 'node:http';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import net from 'node:net';

// Drives the decision Re-confirm action in headless Chrome against a fixture service. Run with CHROME_BIN [and CHROME_ARGS="--no-sandbox"].
// Covers who is offered the action (a human, on decisions the service reports as reconfirmable), the literal text of the previous
// answer and revision changes, and the exact request body.
const root = resolve(import.meta.dirname, '..');
const humanActor = { id: 'fixture-operator', name: 'Fixture operator', role: 'admin', kind: 'human', session_id: 'fixture-browser' };
const agentActor = { id: 'fixture-agent', name: 'Fixture agent', role: 'member', kind: 'agent', session_id: 'fixture-agent-session' };
let actor = humanActor;
// Hostile-looking text must show as text and never become markup.
const HOSTILE = '<img src=x onerror="window.pwned=1"> Proceed';
const decision = (id, extra) => ({
  id, project_id: 'fixture-project', question: `Question ${id}`, options: [HOSTILE, 'Wait'], rationale: 'Because.', required_actor: 'human', generation: 3,
  status: 'allowed', work_allowed: true, reconfirmable: false, policy_revision: 4, environment: 'staging <b>env</b>', conditions: 'Operator verified <i>scope</i>', expires_at: null,
  recommendation: null, reversible: false, created_by: 'fixture-operator', created_at: '2026-10-01T00:00:00Z',
  affected_tasks: [{ task_id: 'task-a', task_revision: 5, current_revision: 6 }, { task_id: 'task-b', task_revision: 2, current_revision: 2 }],
  answer: { disposition: 'allow', answer: HOSTILE, rationale: 'Earlier reason <script>window.pwned=2</script>', conditions_confirmed: true, actor_id: 'earlier-operator', actor_session_id: null, relayed: false, timed_out: false, relay: null, created_at: '2026-10-02T00:00:00Z' },
  ...extra,
});
const decisions = [
  decision('d-stale-allow', { question: 'Stale allow' }),
  decision('d-current', { question: 'Current pins', reconfirmable: false }),
  decision('d-deferred', { question: 'Stale deferral', status: 'deferred', work_allowed: false, answer: { disposition: 'defer', answer: 'Wait', rationale: 'Not yet', conditions_confirmed: false, actor_id: 'earlier-operator', actor_session_id: null, relayed: false, timed_out: false, relay: null, created_at: '2026-10-02T00:00:00Z' } }),
];
decisions[0].reconfirmable = true;
decisions[2].reconfirmable = true;
const reconfirmPosts = [];
const requests = [];

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

async function unusedPort() {
  const probe = net.createServer();
  probe.listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const { port } = probe.address();
  await new Promise((resolveClose) => probe.close(resolveClose));
  return port;
}

function json(response, data) {
  response.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ data }));
}

async function readJson(request) {
  let body = '';
  for await (const chunk of request) body += chunk;
  return JSON.parse(body);
}

async function fixtureServer() {
  const files = {
    '/': ['web/index.html', 'text/html; charset=utf-8'],
    '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'],
    '/style.css': ['web/style.css', 'text/css; charset=utf-8'],
  };
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, 'http://fixture.invalid');
    requests.push(`${request.method} ${url.pathname}`);
    if (url.pathname === '/api/v1/me') return json(response, { actor, csrf_token: 'fixture-csrf' });
    if (url.pathname === '/api/v1/projects') return json(response, { items: [{ id: 'fixture-project', name: 'Fixture project', target_branch: 'main' }] });
    if (url.pathname === '/api/v1/projects/fixture-project/orientation') return json(response, { project: { id: 'fixture-project', name: 'Fixture project', policy_revision: 9 }, policy_revision: 9 });
    if (url.pathname === '/api/v1/projects/fixture-project/decisions') return json(response, { items: decisions, next_cursor: null });
    const detail = url.pathname.match(/^\/api\/v1\/projects\/fixture-project\/decisions\/([^/]+)$/);
    if (detail) return json(response, { ...decisions.find((item) => item.id === detail[1]), history: [], history_next_cursor: null });
    const reconfirm = url.pathname.match(/^\/api\/v1\/projects\/fixture-project\/decisions\/([^/]+)\/reconfirm$/);
    if (reconfirm && request.method === 'POST') {
      assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'Re-confirm omitted the browser CSRF token.');
      assert(Boolean(request.headers['idempotency-key']), 'Re-confirm omitted its idempotency key.');
      reconfirmPosts.push({ id: decodeURIComponent(reconfirm[1]), body: await readJson(request) });
      const target = decisions.find((item) => item.id === decodeURIComponent(reconfirm[1]));
      Object.assign(target, { generation: target.generation + 1, reconfirmable: false });
      return json(response, target);
    }
    if (url.pathname.startsWith('/api/v1/')) return json(response, { items: [], next_cursor: null });
    const file = files[url.pathname];
    if (!file) { response.writeHead(404); response.end(); return; }
    response.writeHead(200, { 'Content-Type': file[1], 'Cache-Control': 'no-store' });
    response.end(await readFile(join(root, file[0])));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return server;
}

async function waitFor(fetchUrl, predicate, description) {
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(fetchUrl);
      if (response.ok) {
        const value = await response.json();
        if (predicate(value)) return value;
      }
    } catch (_) { /* Chrome is still starting. */ }
    await new Promise((resolveDelay) => setTimeout(resolveDelay, 50));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

async function removeProfile(profile) {
  for (let attempt = 0; attempt < 3; attempt += 1) {
    try { await rm(profile, { recursive: true, force: true }); return; }
    catch (error) {
      if (attempt === 2 || error.code !== 'ENOTEMPTY') throw error;
      await new Promise((resolveDelay) => setTimeout(resolveDelay, 100));
    }
  }
}

async function main() {
  const server = await fixtureServer();
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-reconfirm-test-'));
  const executable = process.env.CHROME_BIN || (process.platform === 'win32' ? 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe' : 'chromium');
  const extra = (process.env.CHROME_ARGS || '').split(/\s+/).filter(Boolean);
  const chrome = spawn(executable, [
    '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
    '--disable-background-networking', `--remote-debugging-port=${debugPort}`, `--user-data-dir=${profile}`, ...extra,
  ], { stdio: 'ignore', windowsHide: true });
  let socket;
  let launchError;
  chrome.on('error', (error) => { launchError = error; });
  try {
    const version = await waitFor(`http://127.0.0.1:${debugPort}/json/version`, (value) => Boolean(value.webSocketDebuggerUrl), 'headless Chrome');
    const connect = async (url) => {
      const connection = new WebSocket(url);
      await once(connection, 'open');
      let nextId = 1;
      const pending = new Map();
      connection.addEventListener('message', ({ data }) => {
        const message = JSON.parse(data);
        const callback = pending.get(message.id);
        if (callback) { pending.delete(message.id); callback(message); }
      });
      const send = (method, params = {}) => new Promise((resolveMessage, rejectMessage) => {
        const id = nextId++;
        const timer = setTimeout(() => { pending.delete(id); rejectMessage(new Error(`Timed out calling ${method}`)); }, 10000);
        pending.set(id, (message) => { clearTimeout(timer); message.error ? rejectMessage(new Error(message.error.message)) : resolveMessage(message.result); });
        connection.send(JSON.stringify({ id, method, params }));
      });
      return { connection, send };
    };
    let connection = await connect(version.webSocketDebuggerUrl);
    const target = await connection.send('Target.createTarget', { url: 'about:blank' });
    connection.connection.close();
    const page = await waitFor(`http://127.0.0.1:${debugPort}/json/list`, (items) => items.find((item) => item.id === target.targetId)?.webSocketDebuggerUrl, 'headless Chrome page target');
    connection = await connect(page.find((item) => item.id === target.targetId).webSocketDebuggerUrl);
    socket = connection.connection;
    const { send } = connection;
    const evaluate = async (expression) => {
      const result = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (result.exceptionDetails) throw new Error(`${result.exceptionDetails.exception?.description || result.exceptionDetails.text} IN: ${expression.slice(0, 300)}`);
      return result.result.value;
    };
    const waitPage = async (expression, label) => {
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline) {
        if (await evaluate(expression)) return;
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 30));
      }
      throw new Error(`Timed out waiting for ${label} (alert: ${await evaluate("document.querySelector('#global-alert')?.textContent || ''")})`);
    };
    await send('Page.enable');
    const open = async () => {
      await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
      await waitPage("document.querySelector('.project-open')", 'project list');
      await evaluate("document.querySelector('.project-open').click()");
      await evaluate("document.querySelector('.nav-item[data-view=shared]').click()");
      await waitPage("!document.querySelector('#shared-view').hidden", 'knowledge view');
      await evaluate("(() => { const select = document.querySelector('#shared-project'); select.value = 'fixture-project'; select.dispatchEvent(new Event('change', { bubbles: true })); })()");
      await evaluate("(() => { const select = document.querySelector('#shared-kind'); select.value = 'decisions'; select.dispatchEvent(new Event('change', { bubbles: true })); })()");
      await waitPage("document.querySelectorAll('#shared-list article').length === 3", 'decision list');
    };
    // The labels of the action buttons on the card of this question.
    const card = (question) => `[...document.querySelectorAll('#shared-list article')].find((node) => node.querySelector('h2').textContent === ${JSON.stringify(question)})`;
    const actions = (question) => evaluate(`[...${card(question)}.querySelectorAll('.record-actions button')].map((node) => node.getAttribute('aria-label'))`);
    const RECONFIRM = 'Re-confirm this decision with its previous answer at the current revisions';
    const press = (question) => evaluate(`[...${card(question)}.querySelectorAll('.record-actions button')].find((node) => node.getAttribute('aria-label') === ${JSON.stringify(RECONFIRM)}).click()`);

    // An agent never sees the action, even on a reconfirmable decision.
    actor = agentActor;
    await open();
    for (const question of ['Stale allow', 'Current pins', 'Stale deferral']) assert(!(await actions(question)).includes(RECONFIRM), `An agent was offered Re-confirm on "${question}".`);

    // A human sees it exactly on the reconfirmable decisions, beside Reopen.
    actor = humanActor;
    await open();
    assert((await actions('Stale allow')).includes(RECONFIRM) && (await actions('Stale allow')).includes('Reopen this decision with the current scope'), 'A human was not offered Re-confirm beside Reopen on a reconfirmable decision.');
    assert(!(await actions('Current pins')).includes(RECONFIRM), 'Re-confirm was offered where the pins are already current.');
    assert((await actions('Stale deferral')).includes(RECONFIRM), 'Re-confirm was not offered on a reconfirmable deferral.');

    // The dialog renders the previous answer and each revision change as literal text.
    await press('Stale allow');
    await waitPage("document.querySelector('dialog[open] #workflow-rationale')", 're-confirm dialog');
    const dialogText = await evaluate("document.querySelector('dialog[open]').textContent");
    assert(dialogText.includes(`Previous answer: ${HOSTILE} (allow), recorded by earlier-operator.`), `The previous answer was not shown literally: ${dialogText}`);
    assert(dialogText.includes('Reason given: Earlier reason <script>window.pwned=2</script>'), 'The previous rationale was not shown literally.');
    assert(dialogText.includes('Task task-a: revision 5 → 6') && dialogText.includes('Task task-b: revision 2 → 2'), 'The dialog did not show each task revision change.');
    assert(dialogText.includes('Project policy: revision 4 → 9'), 'The dialog did not show the policy revision change.');
    assert(dialogText.includes('Environment: staging <b>env</b>. Conditions: Operator verified <i>scope</i>.'), 'The recorded environment and conditions were not shown literally.');
    assert(await evaluate("document.querySelector('dialog[open] img, dialog[open] script, dialog[open] b, dialog[open] i') === null && window.pwned === undefined"), 'Recorded text became markup.');

    // An allow needs the conditions confirmation and a rationale before anything is sent.
    await evaluate("document.querySelector('dialog[open] form').requestSubmit()");
    assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-rationale').validity.valueMissing"), 'The dialog submitted without a rationale.');
    await evaluate("document.querySelector('#workflow-rationale').value = 'Still correct'; document.querySelector('dialog[open] form').requestSubmit()");
    assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-conditions_confirmed').validity.valueMissing"), 'An allow was re-confirmed without confirming the conditions.');
    assert(reconfirmPosts.length === 0, 'An incomplete re-confirmation was sent.');
    await evaluate("document.querySelector('#workflow-conditions_confirmed').checked = true; document.querySelector('dialog[open] form').requestSubmit()");
    const deadline = Date.now() + 5000;
    while (!reconfirmPosts.length && Date.now() < deadline) await new Promise((resolveDelay) => setTimeout(resolveDelay, 30));
    assert(reconfirmPosts.length === 1, 'The re-confirmation was not sent.');
    assert(JSON.stringify(reconfirmPosts[0]) === JSON.stringify({ id: 'd-stale-allow', body: { expected_generation: 3, rationale: 'Still correct', conditions_confirmed: true } }), `The request was ${JSON.stringify(reconfirmPosts[0])}`);
    await waitPage(`!${card('Stale allow')}.querySelector('.record-actions button[aria-label^="Re-confirm"]')`, 'action withdrawn after the re-confirmation');

    // A deferral needs no conditions confirmation, and the body says so exactly.
    await press('Stale deferral');
    await waitPage("document.querySelector('dialog[open] #workflow-rationale')", 'deferral dialog');
    assert(await evaluate("document.querySelector('#workflow-conditions_confirmed').hidden && !document.querySelector('#workflow-conditions_confirmed').required"), 'A deferral asked for a conditions confirmation.');
    await evaluate("document.querySelector('#workflow-rationale').value = 'Still waiting'; document.querySelector('dialog[open] form').requestSubmit()");
    const second = Date.now() + 5000;
    while (reconfirmPosts.length < 2 && Date.now() < second) await new Promise((resolveDelay) => setTimeout(resolveDelay, 30));
    assert(JSON.stringify(reconfirmPosts[1]) === JSON.stringify({ id: 'd-deferred', body: { expected_generation: 3, rationale: 'Still waiting', conditions_confirmed: false } }), `The deferral request was ${JSON.stringify(reconfirmPosts[1])}`);
    console.log('PASS: headless Chrome verified that Re-confirm is offered only to a human on reconfirmable decisions, that the previous answer, reason, environment, conditions and each task and policy revision change render as literal text, that an allow needs a rationale and the conditions confirmation before any request, and that the request body is exactly expected_generation, rationale and conditions_confirmed.');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null && process.platform === 'win32') {
      const taskkill = spawn('taskkill', ['/PID', String(chrome.pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true });
      await once(taskkill, 'exit');
      await once(chrome, 'exit');
    }
    if (chrome.pid && chrome.exitCode === null) {
      const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited;
    }
    await new Promise((resolveClose) => server.close(resolveClose));
    await removeProfile(profile);
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
