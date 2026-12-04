// Browser test of the Markdown import preview card.
//
//   CHROME_BIN=/path/to/chrome [CHROME_ARGS="--no-sandbox"] node scripts/test_import_preview.mjs
//
// A fixture server stands in for the coordinator and answers the import preview request with one item
// that carries a kind, a description and acceptance criteria (all containing HTML) and one plain item.
// The test fills in the import dialog, then checks that the preview card shows the kind, description
// and criteria as literal text (no element is created from the HTML), that the plain item shows none of
// them, and that applying sends the preview's digest and event revision. Only Node's standard library
// and Chrome are used.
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
const project = { id: 'p1', name: 'Alpha', repository_url: 'https://example.invalid/alpha.git', policy_revision: 3, review_mode: 'either', recovery_mode: 'agent', lease_seconds: 600, rules: 'Be careful.', agent_rule_editing: false, automatic_integration: false, allow_subagent_reviews: false, integration_owner: 'integrator' };
const applies = [];
const previews = [];
const HTML_DESCRIPTION = 'Line one <img src=x onerror="window.__pwned=1">\n<b>bold</b> & more';
const HTML_CRITERION = '<script>window.__pwned = 1</script> stays text';
const preview = {
  id: 'pv1', digest: 'd'.repeat(64), project_id: 'p1', project_event_revision: 7,
  source: { context: 'repo', git_revision: 'a'.repeat(40), observed_at: '2026-09-09T20:00:00Z', branch: 'main', environment: '' },
  items: [
    { stable_identity: 's1', source_path: 'TASKS.md', section_identity: 'Work', title: 'Detailed item', record_kind: 'task', disposition: 'planned', source_line: 2, evidence: '', prior_record_revision: null,
      kind: 'code', description: HTML_DESCRIPTION, acceptance_criteria: [HTML_CRITERION, 'Second criterion'] },
    { stable_identity: 's2', source_path: 'TASKS.md', section_identity: 'Work', title: 'Plain item', record_kind: 'task', disposition: 'planned', source_line: 9, evidence: '', prior_record_revision: null },
  ],
  conflicts: [], unresolved_links: [], created_at: '2026-09-09T20:00:00Z', applied_at: null,
};

function json(response, data, status = 200) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify(status === 200 ? { data } : data));
}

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
  if (path === '/api/v1/projects/p1/orientation') return json(response, { project, policy_revision: project.policy_revision });
  if (path === '/api/v1/projects/p1/imports/preview' && request.method === 'POST') {
    let raw = ''; for await (const chunk of request) raw += chunk;
    previews.push(JSON.parse(raw));
    return json(response, preview);
  }
  if (path === '/api/v1/projects/p1/imports/pv1/apply' && request.method === 'POST') {
    let raw = ''; for await (const chunk of request) raw += chunk;
    applies.push(JSON.parse(raw));
    return json(response, { preview_id: 'pv1', created: 2, updated: 0, preserved_service_tasks: 0, closed: 0 });
  }
  if (path === '/api/v1/projects/p1/tasks' || path === '/api/v1/projects/p1/tasks/archived') return json(response, { items: [], next_cursor: null });
  if (path.startsWith('/api/v1/')) return json(response, { items: [], next_cursor: null });
  response.writeHead(404); response.end();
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

// Runs before the page's own scripts: a mutation observer the test can aim at a view.
const PAGE_SETUP = `
  window.__observe = (selector) => {
    const target = document.querySelector(selector);
    window.__observer?.disconnect();
    window.__records = [];
    window.__observer = new MutationObserver((list) => { window.__records.push(...list); });
    window.__observer.observe(target, { subtree: true, childList: true, attributes: true, characterData: true });
  };
  window.__drain = () => {
    window.__records.push(...window.__observer.takeRecords());
    const seen = window.__records.map((record) => record.type + ':' + (record.attributeName || '') + ' on ' + record.target.nodeName.toLowerCase() + (record.target.id ? '#' + record.target.id : ''));
    window.__records = []; return seen;
  };
`;

async function main() {
  const server = createServer((request, response) => route(request, response).catch((error) => { response.writeHead(500); response.end(String(error)); }));
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-import-test-'));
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
      throw new Error(`Timed out waiting for ${label} (alert: ${await evaluate("document.querySelector('#global-alert')?.textContent || ''")})`);
    };
    await send('Page.enable');
    await send('Page.addScriptToEvaluateOnNewDocument', { source: PAGE_SETUP });
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    await waitPage("document.querySelector('.project-card')", 'project list');

    // ---- Helpers over the page -------------------------------------------------------------------
    const click = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
    const setValue = (selector, value) => evaluate(`(() => { const node = document.querySelector(${JSON.stringify(selector)}); node.value = ${JSON.stringify(value)}; node.dispatchEvent(new Event('input', { bubbles: true })); })()`);

    await click('.project-open');
    await waitPage("document.querySelector('#project-select')?.value === 'p1'", 'project selected');
    await click('.nav-item[data-view=shared]');
    await waitPage("document.querySelector('#import-markdown') && document.querySelector('#import-markdown').offsetParent !== null", 'import button');

    // ---- Preview an import and read the card ---------------------------------------------------------
    await click('#import-markdown');
    await waitPage("document.querySelector('dialog[open] #workflow-markdown')", 'import dialog');
    await setValue('dialog[open] #workflow-context', 'repo');
    await setValue('dialog[open] #workflow-git_revision', 'a'.repeat(40));
    await setValue('dialog[open] #workflow-markdown', '- [ ] Detailed item\n```coordinator-task\nkind: code\n```\n- [ ] Plain item\n');
    await evaluate("document.querySelector('dialog[open] form').requestSubmit()");
    await waitPage("document.querySelectorAll('dialog[open] .shared-card').length === 2", 'preview cards');
    assert(previews.length === 1, `Expected one preview request, saw ${previews.length}.`);
    const cards = await evaluate(`[...document.querySelectorAll('dialog[open] .shared-card')].map((card) => ({
      text: card.textContent,
      kind: card.querySelector('.import-kind')?.textContent ?? null,
      description: card.querySelector('.import-description')?.textContent ?? null,
      criteria: [...card.querySelectorAll('.import-criteria li')].map((item) => item.textContent),
      elements: [...card.querySelectorAll('img, script, b')].length,
    }))`);
    assert(cards[0].kind === 'Task kind: code', `Kind was ${JSON.stringify(cards[0].kind)}.`);
    assert(cards[0].description === HTML_DESCRIPTION, `Description was ${JSON.stringify(cards[0].description)}.`);
    assert(JSON.stringify(cards[0].criteria) === JSON.stringify([HTML_CRITERION, 'Second criterion']), `Criteria were ${JSON.stringify(cards[0].criteria)}.`);
    assert(cards[0].elements === 0, 'HTML in the details was turned into elements.');
    assert(await evaluate('window.__pwned === undefined'), 'HTML in the details ran script.');
    assert(cards[1].kind === null && cards[1].description === null && cards[1].criteria.length === 0, `The plain item showed details: ${JSON.stringify(cards[1])}.`);

    // ---- Applying names exactly this preview ------------------------------------------------------------
    await evaluate("document.querySelector('dialog[open] form').requestSubmit()");
    await waitPage('true', 'apply');
    for (let tries = 0; tries < 100 && !applies.length; tries++) await sleep(30);
    assert(applies.length === 1 && applies[0].preview_digest === preview.digest && applies[0].expected_project_event_revision === 7, `Apply sent ${JSON.stringify(applies)}.`);
    console.log('ok: import preview');
  } finally {
    socket?.close();
    if (chrome.pid && chrome.exitCode === null) { const exited = once(chrome, 'exit'); chrome.kill('SIGTERM'); await exited; }
    await new Promise((done) => server.close(done));
    await rm(profile, { recursive: true, force: true }).catch(() => {});
    if (launchError) throw launchError;
  }
}

main().catch((error) => { console.error(`FAIL: ${error.message}`); process.exitCode = 1; });
