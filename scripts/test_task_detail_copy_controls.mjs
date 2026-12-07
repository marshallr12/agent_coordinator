import { createServer } from 'node:http';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { createHash } from 'node:crypto';
import net from 'node:net';

const root = resolve(import.meta.dirname, '..');
const task = {
  id: 'task-copy-id-123',
  title: 'Copy this task name exactly',
  description: 'Synthetic browser-fixture task.',
  revision: 7,
  kind: 'code',
  priority: 2,
  lifecycle: 'open',
  work_status: 'ready',
  acceptance_criteria: [],
  attempts: [],
  checkpoints: [],
  workflow: { activities: [] },
  job_evidence: { jobs: [], reservations: [] },
};
const tasks = Array.from({ length: 30 }, (_, index) => ({
  ...task,
  id: index ? `task-copy-id-${index}` : task.id,
  title: index ? `Fixture task ${index + 1}` : task.title,
  // The default queue sort orders by ready_since, so these keep the queue in fixture order.
  ready_since: new Date(Date.UTC(2026, 9, 1) + index * 60000).toISOString(),
}));
const kindPatches = [];
const uploadedAttachments = new Map();
// Workflow activity POSTs (claim/review), so the review test can prove a dismissed form claims nothing.
const workflowPosts = [];
// When true, the next review POST is refused once, to exercise the form's failure path.
let failNextReview = false;
// One-shot scripted answers to workflow POSTs: {action, status, code, message} refuses that action's next request; {action, generation} changes the generation its next claim returns.
const workflowScript = [];
// Milliseconds to hold task-detail reads, to widen the gap between a review claim and its decision.
let detailDelay = 0;
const attachmentReservations = new Map();
const attachmentBytes = new Map();
let failFirstAttachmentPut = true;
const attachmentUploadKeys = [];
// Extra task details served by id, beside the main fixture task.
const fixtureTasks = new Map();
const archivedTask = { ...task, id: 'archived-fixture-task', title: 'Archived fixture task', lifecycle: 'canceled', archived_at: '2026-09-23T00:00:00Z' };
const otherArchivedTask = { ...archivedTask, id: 'archived-other-task', title: 'Older retired item' };
const fixtureActor = { id: 'fixture-operator', name: 'Fixture operator', role: 'admin', kind: 'human', session_id: 'fixture-browser' };
const policyProject = {
  id: 'fixture-project', name: 'Fixture project', target_branch: 'main', policy_revision: 7, review_mode: 'either', recovery_mode: 'agent',
  lease_seconds: 3600, rules: 'Run the gate.', agent_rule_editing: true, automatic_integration: true, allow_subagent_reviews: true, integration_owner: 'integrator',
};
const policyPatches = [];
let integrationHeld = true;
const fixtureReport = (id, kind, extra = {}) => ({
  id, project_id: 'fixture-project', kind, task_id: task.id, submission_id: 'fixture-submission', result_id: `result-${id}`, dedupe_key: id,
  details: { reason: `Synthetic ${kind}` }, requires_human: false, created_at: '2026-10-06T00:00:00Z', resolved_at: null, resolved_by: null,
  resolution_note: null, decision: null, allowed: false, ...extra,
});
// Stored oldest first, like rowid order; the list route serves newest first.
const reports = [
  ...Array.from({ length: 50 }, (_, index) => fixtureReport(`old-report-${index}`, 'fix_target', { resolved_at: '2026-10-01T00:00:00Z', resolved_by: 'fixture-operator', resolution_note: 'Fixed earlier.' })),
  fixtureReport('flaky-report', 'flaky'),
  fixtureReport('privilege-report', 'privilege_gate', { requires_human: true, details: { paths: ['.github/workflows/ci.yml'] } }),
];
const reportQueries = [];
// The project's check roster, and the complete-external POSTs with one-shot scripted refusals.
const checkRoster = [{ identity: 'Coordination checks', version: '1', environment: 'ci' }, { identity: 'Documentation checks', version: '1', environment: 'ci' }];
const externalPosts = [];
const externalRefusals = [];
let failNextReportPage = false;
// While set, the project list waits on this promise (a slow load after a reload).
let projectsGate = null;
const reportResolutions = [];
// Recovery resolutions the dashboard posted for the fixture's recovery attempt.
const recoveryPosts = [];
const RECORDED_SHA = '0123456789abcdef0123456789abcdef01234567';
const recoveryAttempt = { id: 'fixture-recovery', task_id: task.id, generation: 2, mode: 'recovery', state: 'active', owner_id: 'fixture-operator', session_id: 'fixture-browser', expires_at: '2026-10-06T23:00:00Z' };
const expiredAttempt = { id: 'fixture-expired', task_id: task.id, generation: 1, mode: 'work', state: 'expired', owner_id: 'p-worker', session_id: 'launch-1' };
// Serves the recovery attempt's evidence and records its resolution.
async function recoveryRoute(pathname, request, response) {
  if (pathname.endsWith('/recovery-resolution') && request.method === 'POST') {
    recoveryPosts.push(await readJson(request));
    return json(response, { attempt: { ...recoveryAttempt, mode: 'work' }, disposition: 'resume', evidence: 'service_verified' });
  }
  return json(response, { attempt: recoveryAttempt, authority_valid: true });
}
// Connected agent sessions: a subagent reviewer, a plain CLI worker and an idle session.
const reviewerCommit = '0123456789abcdef0123456789abcdef01234567', workerCommit = 'fedcba9876543210fedcba9876543210fedcba98';
// The integrator and supervisor hosts report their own builds; one host reported none.
const componentBuilds = {
  integrator: { last_seen_at: '2026-10-05T10:04:00Z', client_build_status: 'matches', client_build_status_informational: true, build: { component: 'agentc-integrator', version: '0.1.2', commit: reviewerCommit, repository: 'https://example.test/agent-coordinator.git', dirty: false, target: 'linux-x86_64' } },
  supervisor_hosts: [
    { host: 'host-a', reported_at: '2026-10-05T10:03:00Z', client_build_status: 'differs', client_build_status_informational: true, build: { component: 'agentc-supervisor', version: '0.1.2', commit: 'unknown', repository: 'unknown', dirty: true, target: 'linux-x86_64' } },
    { host: 'host-b', reported_at: '2026-10-05T10:02:00Z', client_build_status: 'unknown', client_build_status_informational: true, build: null },
  ],
};
const agentSessions = [
  { session_id: 'session-reviewer', principal: { id: 'p-builder', name: 'builder-agent', kind: 'agent' }, harness: 'claude-code', workstation_id: 'ws-laptop', capabilities: [], subagent: { name: 'reviewer-1', parent_session_id: 'session-parent' }, client_build_status: 'matches', credential_id: 'cred-1', started_at: '2026-10-05T08:00:00Z', last_activity_at: '2026-10-05T10:00:00Z',
    client_build: { component: 'agent-coordinator', version: '0.1.2', commit: reviewerCommit, repository: 'https://example.test/agent-coordinator.git', dirty: false, target: 'linux-x86_64', reported_at: '2026-10-05T09:59:00Z' },
    held_attempts: [{ attempt_id: 'attempt-review', task_id: 'review-task-id', task_title: 'Review the fixture change', generation: 1, mode: 'work', activity_kind: 'agent_review', subject_task_id: task.id, expires_at: '2026-10-05T11:00:00Z', last_heartbeat_at: '2026-10-05T10:00:00Z', lease_expired: false }] },
  { session_id: 'session-worker', principal: { id: 'p-cli', name: 'cli-agent', kind: 'agent' }, harness: 'agent-coordinator-cli', workstation_id: 'ws-build-server-with-a-very-long-identifier-that-must-wrap', capabilities: [], subagent: null, client_build_status: 'differs', credential_id: 'cred-2', started_at: '2026-10-05T07:00:00Z', last_activity_at: '2026-10-05T09:30:00Z',
    client_build: { component: 'agent-coordinator', version: '0.1.2', commit: workerCommit, repository: 'https://example.test/agent-coordinator.git', dirty: true, target: 'linux-aarch64', reported_at: '2026-10-05T09:29:00Z' },
    held_attempts: [{ attempt_id: 'attempt-work', task_id: task.id, task_title: task.title, generation: 2, mode: 'work', activity_kind: null, subject_task_id: null, expires_at: '2026-10-05T10:30:00Z', last_heartbeat_at: '2026-10-05T09:30:00Z', lease_expired: true }] },
  { session_id: 'session-idle', principal: { id: 'p-idle', name: 'idle-agent', kind: 'agent' }, harness: 'agent-coordinator-cli', workstation_id: 'ws-idle', capabilities: [], subagent: null, client_build_status: 'unknown', credential_id: 'cred-3', started_at: '2026-10-04T07:00:00Z', last_activity_at: '2026-10-04T08:00:00Z', client_build: null, held_attempts: [] },
];
const agentSessionQueries = [];
let agentSessionsMode = 'normal';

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

function refuse(response, status, code, message) {
  response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
  response.end(JSON.stringify({ error: { code, message } }));
}

async function readJson(request) {
  let body = '';
  for await (const chunk of request) body += chunk;
  return JSON.parse(body);
}

// Serves the project policy routes: the first PATCH meets a held integration.
async function policyRoute(request, response) {
  assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'Policy change omitted the browser CSRF token.');
  const body = await readJson(request);
  policyPatches.push(body);
  if (integrationHeld) { integrationHeld = false; return refuse(response, 409, 'policy_hold_conflict', 'Finish or reconcile the held integration before changing its policy.'); }
  if (body.expected_revision !== policyProject.policy_revision) return refuse(response, 409, 'revision_conflict', 'Read the current project policy before editing it.');
  Object.assign(policyProject, { integration_owner: body.integration_owner ?? policyProject.integration_owner, policy_revision: policyProject.policy_revision + 1 });
  return json(response, policyProject);
}

// Lists reports newest first after the `before` cursor, like the service.
function reportListRoute(url, response) {
  reportQueries.push(Object.fromEntries(url.searchParams));
  if (failNextReportPage && url.searchParams.has('before')) { failNextReportPage = false; return refuse(response, 503, 'unavailable', 'Reports are temporarily unavailable.'); }
  const open = url.searchParams.get('open') === 'true', limit = Number(url.searchParams.get('limit') || 200);
  const newest = [...reports].reverse(), before = url.searchParams.get('before');
  const start = before ? newest.findIndex((report) => report.id === before) + 1 : 0;
  const matches = (report) => (!open || !report.resolved_at)
    && (!url.searchParams.has('kind') || report.kind === url.searchParams.get('kind'))
    && (!url.searchParams.has('task_id') || report.task_id === url.searchParams.get('task_id'))
    && ['check_name', 'repository_url', 'target_branch'].every((name) => !url.searchParams.has(name) || report.details[name] === url.searchParams.get(name));
  const items = newest.slice(start).filter(matches).slice(0, limit);
  return json(response, { project_id: 'fixture-project', items, next_before: items.length === limit ? items.at(-1).id : null });
}

// Lists connected sessions: the idle one only in the all-sessions window; or empty, or a failure, on demand.
function agentSessionsRoute(url, response) {
  agentSessionQueries.push(Object.fromEntries(url.searchParams));
  if (agentSessionsMode === 'fail') return refuse(response, 503, 'unavailable', 'Sessions are temporarily unavailable.');
  const hours = url.searchParams.get('active_within_hours');
  const items = agentSessionsMode === 'empty' ? [] : agentSessions.filter((session) => hours === '0' || session.held_attempts.length);
  return json(response, { project_id: 'fixture-project', active_within_hours: Number(hours), generated_at: '2026-10-05T10:05:00Z', items, truncated: false, service_build: { version: '0.1.2', source_commit: reviewerCommit, source_repository: 'https://example.test/agent-coordinator.git', target_os: 'linux', target_arch: 'x86_64', dirty: false }, differing_sessions: items.filter((session) => session.client_build_status === 'differs').length, ...componentBuilds });
}

// Resolves one open report; a resolved one is refused as the service does.
async function reportResolveRoute(id, request, response) {
  assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'Report resolution omitted the browser CSRF token.');
  const body = await readJson(request), report = reports.find((item) => item.id === id);
  reportResolutions.push({ id, body });
  if (!report) return refuse(response, 404, 'not_found', 'Not found.');
  if (report.resolved_at) return refuse(response, 409, 'report_already_resolved', 'This report was already resolved.');
  Object.assign(report, { resolved_at: '2026-10-06T01:00:00Z', resolved_by: fixtureActor.id, resolution_note: body.note, decision: body.decision ?? null, allowed: body.decision === 'allow' });
  return json(response, report);
}

async function fixtureServer() {
  const files = {
    '/': ['web/index.html', 'text/html; charset=utf-8'],
    '/index.html': ['web/index.html', 'text/html; charset=utf-8'],
    '/app.js': ['web/app.js', 'text/javascript; charset=utf-8'],
    '/style.css': ['web/style.css', 'text/css; charset=utf-8'],
  };
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, 'http://fixture.invalid');
    if (url.pathname === '/api/v1/me') return json(response, { actor: fixtureActor, csrf_token: 'fixture-csrf' });
    if (url.pathname === '/api/v1/projects' && projectsGate) await projectsGate;
    if (url.pathname === '/api/v1/projects') return json(response, { items: [{ id: 'fixture-project', name: 'Fixture project', target_branch: 'main' }] });
    if (url.pathname === '/api/v1/projects/fixture-project/orientation') return json(response, { project: policyProject, policy_revision: policyProject.policy_revision });
    if (url.pathname === '/api/v1/projects/fixture-project/policy' && request.method === 'PATCH') return policyRoute(request, response);
    if (url.pathname === '/api/v1/projects/fixture-project/integrator/reports') return reportListRoute(url, response);
    if (url.pathname === '/api/v1/projects/fixture-project/sessions') return agentSessionsRoute(url, response);
    if (url.pathname === '/api/v1/projects/fixture-project/workflow-policy') return json(response, { revision: 3, canonical_repository_key: 'fixture/repo', required_checks: checkRoster });
    if (url.pathname === `/api/v1/projects/fixture-project/tasks/${task.id}/complete-external` && request.method === 'POST') {
      assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'External completion omitted the browser CSRF token.');
      externalPosts.push(await readJson(request));
      const refusal = externalRefusals.shift();
      if (refusal) { refusal.change?.(); return refuse(response, 409, refusal.code, refusal.message); }
      Object.assign(task, { lifecycle: 'done', work_status: 'done', revision: task.revision + 1 });
      return json(response, { id: task.id, lifecycle: 'done', completed_externally: true });
    }
    const workflowMatch = url.pathname.match(/^\/api\/v1\/projects\/fixture-project\/workflow-activities\/([^/]+)\/(claim|review|release)$/);
    if (workflowMatch && request.method === 'POST') {
      workflowPosts.push({ activity: decodeURIComponent(workflowMatch[1]), action: workflowMatch[2], body: await readJson(request) });
      const scripted = workflowScript.findIndex((entry) => entry.action === workflowMatch[2]);
      if (scripted >= 0) {
        const [entry] = workflowScript.splice(scripted, 1);
        if (entry.status) return refuse(response, entry.status, entry.code, entry.message);
        if (entry.generation) return json(response, { attempt: { id: 'fixture-claimed', generation: entry.generation } });
      }
      if (workflowMatch[2] === 'review' && failNextReview) { failNextReview = false; return refuse(response, 409, 'submission_stale', 'The submission changed.'); }
      return json(response, workflowMatch[2] === 'claim' ? { attempt: { id: 'fixture-claimed', generation: 3 } } : { recorded: true });
    }
    if (url.pathname.startsWith(`/api/v1/projects/fixture-project/attempts/${recoveryAttempt.id}`)) return recoveryRoute(url.pathname, request, response);
    const resolveMatch = url.pathname.match(/^\/api\/v1\/projects\/fixture-project\/integrator\/reports\/([^/]+)\/resolve$/);
    if (resolveMatch && request.method === 'POST') return reportResolveRoute(decodeURIComponent(resolveMatch[1]), request, response);
    if (url.pathname === '/api/v1/projects/fixture-project/tasks') {
      const limit = Number(url.searchParams.get('limit') || 50);
      const start = Number(url.searchParams.get('cursor') || 0);
      const items = tasks.slice(start, start + limit);
      const nextCursor = start + items.length < tasks.length ? String(start + items.length) : null;
      return json(response, { items, next_cursor: nextCursor });
    }
    if (url.pathname === `/api/v1/projects/fixture-project/tasks/${task.id}/history` && url.searchParams.get('kind') === 'artifacts') {
      const items = [...uploadedAttachments.values()].map((artifact) => ({ task_id: task.id, relation: 'subject', record: artifact }));
      return json(response, { items, next_cursor: null });
    }
    if (url.pathname === '/api/v1/projects/fixture-project/artifacts/uploads' && request.method === 'POST') {
      let body = '';
      for await (const chunk of request) body += chunk;
      const input = JSON.parse(body);
      const id = `fixture-artifact-${attachmentReservations.size + 1}`;
      const artifact = { id, project_id: 'fixture-project', task_id: input.task_id, kind: 'upload', display_name: input.filename, media_type: input.media_type, size_bytes: input.size_bytes, sha256: input.sha256, state: 'reserved', pinned: false, retention_until: null, deleted_at: null };
      attachmentReservations.set(id, { artifact, input });
      return json(response, { artifact, upload_path: `/api/v1/projects/fixture-project/artifacts/${id}/content` });
    }
    const artifactMatch = url.pathname.match(/^\/api\/v1\/projects\/fixture-project\/artifacts\/([^/]+)\/content$/);
    if (artifactMatch && request.method === 'PUT') {
      const id = artifactMatch[1], reservation = attachmentReservations.get(id);
      const key = request.headers['idempotency-key'];
      attachmentUploadKeys.push(key);
      const chunks = [];
      for await (const chunk of request) chunks.push(Buffer.from(chunk));
      const bytes = Buffer.concat(chunks);
      if (failFirstAttachmentPut) {
        failFirstAttachmentPut = false;
        response.writeHead(503, { 'Content-Type': 'application/json' });
        response.end(JSON.stringify({ error: { code: 'upload_busy', message: 'Synthetic uncertain upload result.' } }));
        return;
      }
      assert(Boolean(key), 'Binary upload omitted its idempotency key.');
      assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'Binary upload omitted the browser CSRF token.');
      assert(reservation, 'Binary upload had no task artifact reservation.');
      assert(bytes.length === reservation.input.size_bytes, 'Uploaded bytes differ from the reservation size.');
      assert(createHash('sha256').update(bytes).digest('hex') === reservation.input.sha256, 'Uploaded bytes differ from the reserved digest.');
      const artifact = { ...reservation.artifact, state: 'finalized', finalized_at: new Date().toISOString() };
      uploadedAttachments.set(id, artifact); attachmentBytes.set(id, bytes);
      return json(response, { artifact });
    }
    if (artifactMatch && request.method === 'GET') {
      const artifact = uploadedAttachments.get(artifactMatch[1]), bytes = attachmentBytes.get(artifactMatch[1]);
      if (!artifact || !bytes) { response.writeHead(404); response.end(); return; }
      response.writeHead(200, { 'Content-Type': artifact.media_type, 'Content-Disposition': `attachment; filename="${artifact.display_name}"`, 'X-Content-Type-Options': 'nosniff' });
      response.end(bytes);
      return;
    }
    if (url.pathname === '/api/v1/projects/fixture-project/tasks/archived') return json(response, { items: [archivedTask, otherArchivedTask], next_cursor: null });
    if (url.pathname === `/api/v1/projects/fixture-project/tasks/${task.id}` && request.method === 'PATCH') {
      assert(request.headers['x-csrf-token'] === 'fixture-csrf', 'Task edit omitted CSRF protection.');
      const body = await readJson(request);
      assert(body.expected_revision === task.revision, 'Task edit used a stale revision.');
      kindPatches.push(body);
      Object.assign(task, body, { revision: task.revision + 1 });
      return json(response, task);
    }
    if (url.pathname === `/api/v1/projects/fixture-project/tasks/${task.id}`) {
      if (detailDelay) await new Promise((resolveDelay) => setTimeout(resolveDelay, detailDelay));
      return json(response, task);
    }
    if (url.pathname === `/api/v1/projects/fixture-project/tasks/${archivedTask.id}`) return json(response, archivedTask);
    const extraTask = fixtureTasks.get(decodeURIComponent(url.pathname.split('/').pop()));
    if (extraTask && url.pathname.startsWith('/api/v1/projects/fixture-project/tasks/')) return json(response, extraTask);
    if (url.pathname === '/api/v1/admin/credentials') return json(response, { items: [] });
    if (url.pathname === '/api/v1/admin/agents' && request.method === 'POST') return json(response, { token: 'synthetic-token-for-clipboard-test', name: 'Synthetic agent' });
    const file = files[url.pathname];
    if (!file) { response.writeHead(404); response.end(); return; }
    try {
      response.writeHead(200, { 'Content-Type': file[1], 'Cache-Control': 'no-store' });
      response.end(await readFile(join(root, file[0])));
    } catch (error) {
      response.writeHead(500); response.end(String(error));
    }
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

const OPEN_DIALOG_FORM = "document.querySelector('dialog[open] form')";
const ALERT_TEXT = "document.querySelector('#global-alert').textContent";

// Opens the integration owner dialog and waits for its owner select.
async function openOwnerDialog({ evaluate, waitPage }) {
  await evaluate("document.querySelector('#integration-owner-button').click()");
  await waitPage("document.querySelector('dialog[open] #workflow-integration_owner')", 'integration owner dialog');
}

// Chooses the new owner, fills provenance, optionally confirms, and submits.
async function submitOwner({ evaluate }, owner, confirm) {
  await evaluate(`(() => { const select = document.querySelector('#workflow-integration_owner'); select.value = ${JSON.stringify(owner)}; select.dispatchEvent(new Event('change', { bubbles: true }));
    document.querySelector('#workflow-provenance').value = 'S6 rollback drill'; document.querySelector('#workflow-confirm_owner').checked = ${confirm}; ${OPEN_DIALOG_FORM}.requestSubmit(); })()`);
}

// Integration owner: current owner shown, same owner and missing confirmation
// refused, a held integration explained, then a confirmed switch saved.
async function checkIntegrationOwner(page) {
  const { evaluate, waitPage } = page;
  await waitPage("document.querySelector('#integration-owner-summary').textContent.includes('Integrator service (policy revision 7)')", 'current integration owner');
  await openOwnerDialog(page);
  assert(await evaluate("document.querySelector('#workflow-integration_owner').value") === 'integrator', 'Owner dialog did not start on the current owner.');
  await submitOwner(page, 'integrator', true);
  assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && !document.querySelector('#workflow-integration_owner').validity.valid") && policyPatches.length === 0, 'Owner dialog saved the unchanged owner.');
  await submitOwner(page, 'agent', false);
  assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('from Integrator service to Agents')"), 'Owner confirmation does not name the exact switch.');
  assert(await evaluate("document.querySelector('#workflow-confirm_owner').validity.valueMissing") && policyPatches.length === 0, 'Owner changed without an explicit confirmation.');
  await submitOwner(page, 'agent', true);
  await waitPage(`${ALERT_TEXT}.includes('an integration currently holds the target')`, 'held-integration refusal');
  const [held] = policyPatches;
  assert(held.integration_owner === 'agent' && held.provenance === 'S6 rollback drill' && held.expected_revision === 7, 'Owner change sent the wrong owner, note or revision.');
  assert(held.rules === 'Run the gate.' && held.allow_subagent_reviews === true && held.review_mode === 'either' && held.automatic_integration === true, 'Owner change did not preserve the other policy values.');
  assert(await evaluate("document.querySelector('#integration-owner-summary').textContent.includes('Integrator service')"), 'Refused owner change altered the displayed owner.');
  await openOwnerDialog(page);
  await submitOwner(page, 'agent', true);
  await waitPage(`${ALERT_TEXT}.includes('Integration owner is now Agents') && document.querySelector('#integration-owner-summary').textContent.includes('Agents (policy revision 8)')`, 'saved integration owner');
}

// Opens the resolve dialog of the report card with this id.
async function openResolve({ evaluate, waitPage }, id) {
  await evaluate(`[...document.querySelector('[data-report-id=${JSON.stringify(id)}]').querySelectorAll('button')].find((button) => button.textContent === 'Resolve report').click()`);
  await waitPage("document.querySelector('dialog[open] #workflow-resolution_note')", `resolve dialog for ${id}`);
}

// Resolves the privilege gate: no preselected decision, allow needs a confirmation.
async function checkPrivilegeResolve(page) {
  const { evaluate, waitPage } = page;
  await openResolve(page, 'privilege-report');
  assert(await evaluate("document.querySelector('#workflow-report_decision').value") === '', 'Privilege decision is preselected.');
  assert(await evaluate("document.querySelector('#workflow-confirm_allow').closest('label').hidden"), 'Allow confirmation shown before allow was chosen.');
  await evaluate(`document.querySelector('#workflow-resolution_note').value = 'Workflow change reviewed'; ${OPEN_DIALOG_FORM}.requestSubmit()`);
  assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-report_decision').validity.valueMissing"), 'Privilege gate resolved without a decision.');
  await evaluate(`(() => { const select = document.querySelector('#workflow-report_decision'); select.value = 'allow'; select.dispatchEvent(new Event('change', { bubbles: true })); ${OPEN_DIALOG_FORM}.requestSubmit(); })()`);
  assert(await evaluate("!document.querySelector('#workflow-confirm_allow').closest('label').hidden && document.querySelector('#workflow-confirm_allow').validity.valueMissing"), 'Allow did not require its confirmation.');
  assert(reportResolutions.length === 0, 'An incomplete privilege resolution was sent.');
  await evaluate(`document.querySelector('#workflow-confirm_allow').checked = true; ${OPEN_DIALOG_FORM}.requestSubmit()`);
  await waitPage("!document.querySelector('[data-report-id=\"privilege-report\"]') && document.querySelectorAll('#reports-list .report-card').length === 1", 'resolved privilege gate leaves the open list');
  const [resolution] = reportResolutions;
  assert(resolution.id === 'privilege-report' && resolution.body.decision === 'allow' && resolution.body.note === 'Workflow change reviewed', 'Privilege resolution sent the wrong body.');
}

// Resolves an ordinary report with a note only.
async function checkNoteResolve(page) {
  const { evaluate, waitPage } = page;
  await openResolve(page, 'flaky-report');
  assert(await evaluate("!document.querySelector('#workflow-report_decision')"), 'A non-privilege report offered allow or deny.');
  await evaluate(`document.querySelector('#workflow-resolution_note').value = 'Reran after the runner outage'; ${OPEN_DIALOG_FORM}.requestSubmit()`);
  await waitPage("document.querySelector('#reports-state').textContent.includes('No open reports')", 'empty open-report list');
  assert(!('decision' in reportResolutions[1].body) && reportResolutions[1].body.note === 'Reran after the runner outage', 'Ordinary resolution sent a decision or lost its note.');
}

// A report resolved elsewhere meanwhile: the refusal is explained and the list refreshed.
async function checkAlreadyResolved(page) {
  const { evaluate, waitPage } = page;
  reports.push(fixtureReport('raced-report', 'ruleset_missing', { requires_human: true }));
  await evaluate("document.querySelector('#refresh-reports').click()");
  await waitPage("document.querySelector('[data-report-id=\"raced-report\"]')", 'newly recorded report');
  Object.assign(reports.at(-1), { resolved_at: '2026-10-06T02:00:00Z', resolved_by: 'other-operator', resolution_note: 'Handled elsewhere.' });
  await openResolve(page, 'raced-report');
  await evaluate(`document.querySelector('#workflow-resolution_note').value = 'Late resolution'; ${OPEN_DIALOG_FORM}.requestSubmit()`);
  await waitPage(`${ALERT_TEXT}.includes('already resolved') && !document.querySelector('[data-report-id="raced-report"]')`, 'already-resolved refusal');
}

// All reports with paging; resolved cards show their decision and note.
async function checkReportPaging(page) {
  const { evaluate, waitPage } = page;
  await evaluate("(() => { const filter = document.querySelector('#reports-filter'); filter.value = 'all'; filter.dispatchEvent(new Event('change', { bubbles: true })); })()");
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 50 && !document.querySelector('#load-more-reports').hidden", 'first page of all reports');
  assert(!('open' in reportQueries.at(-1)) && reportQueries.at(-1).limit === '50', 'All-report listing sent the wrong query.');
  assert(await evaluate("document.querySelector('[data-report-id=\"privilege-report\"]').textContent.includes('Resolved: allowed')"), 'Resolved privilege gate did not show its decision.');
  await checkLoadMoreFailure(page);
  await evaluate("document.querySelector('#load-more-reports').click()");
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 53 && document.querySelector('#load-more-reports').hidden", 'second page of all reports');
  assert(reportQueries.at(-1).before === reports[3].id, `Next page used the wrong cursor (${reportQueries.at(-1).before}).`);
}

// A failed next page keeps its cards and cursor and offers Load more again.
async function checkLoadMoreFailure(page) {
  const { evaluate, waitPage } = page;
  failNextReportPage = true;
  await evaluate("document.querySelector('#load-more-reports').click()");
  await waitPage("document.querySelector('#reports-state').textContent.includes('temporarily unavailable') && !document.querySelector('#load-more-reports').hidden", 'load-more failure keeps the control');
  assert(await evaluate("document.querySelectorAll('#reports-list .report-card').length") === 50, 'A failed next page dropped the loaded reports.');
  assert(reportQueries.at(-1).before === reports[3].id, 'The failed next page used the wrong cursor.');
}

// Sets a reports filter control the way a person commits it, then waits for the list to be requested.
async function setReportFilter({ evaluate, waitPage }, id, value) {
  const before = reportQueries.length;
  await evaluate(`(() => { const control = document.querySelector('#${id}'); control.value = ${JSON.stringify(value)}; control.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  for (let tries = 0; reportQueries.length === before; tries += 1) {
    assert(tries < 100, `Changing ${id} did not request the reports.`);
    await new Promise((resolveWait) => setTimeout(resolveWait, 50));
  }
  await waitPage("document.querySelector('#reports-state').textContent !== 'Loading reports…'", `reports loaded after changing ${id}`);
}

// Waits until the listed cards are exactly `ids`.
const waitReports = ({ waitPage }, ids, what) => waitPage(`JSON.stringify([...document.querySelectorAll('#reports-list .report-card')].map((card) => card.dataset.reportId)) === ${JSON.stringify(JSON.stringify(ids))}`, what);

// Kind, check, repository, target branch and task filters: labelled controls, each sent to the service,
// combined, reloading page one, carried to further pages, with card facts and a filtered empty state.
async function checkReportFilters(page) {
  const { evaluate, waitPage } = page;
  const about = (id, kind, check, repository, branch, verdict, extra = {}) => fixtureReport(id, kind, { details: { check_name: check, repository_url: repository, target_branch: branch, verdict }, ...extra });
  const added = [
    about('filter-a', 'fix_target', 'Coordination checks', 'https://example.test/a.git', 'main', 'target_failing', { task_id: 'task-copy-id-1' }),
    about('filter-b', 'flaky', 'Documentation checks', 'https://example.test/a.git', 'release', 'rerun_refused'),
    about('filter-c', 'flaky', 'Coordination checks', 'https://example.test/b.git', 'main', 'rerun_refused'),
  ];
  reports.push(...added);
  const controls = ['reports-filter', 'reports-kind', 'reports-check', 'reports-repository', 'reports-target', 'reports-task'];
  const labels = await evaluate(`${JSON.stringify(controls)}.map((id) => { const control = document.querySelector('#' + id); return [control.labels.length, control.labels[0]?.textContent.trim().split('\\n')[0], control.offsetWidth > 0 && control.getBoundingClientRect().right <= window.innerWidth]; })`);
  assert(labels.every(([count, text, visible]) => count === 1 && text && visible), `A reports filter lacks a visible label (${JSON.stringify(labels)}).`);
  const kinds = await evaluate("[...document.querySelectorAll('#reports-kind option')].map((option) => option.value)");
  assert(kinds.join() === ',privilege_gate,flaky,fix_target,unreviewed_landing,target_rewritten,ruleset_missing', `The kind filter offers the wrong kinds (${kinds}).`);
  // Start from page one of every report, so a filter change has a cursor to drop.
  await setReportFilter(page, 'reports-filter', 'all');
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 50 && !document.querySelector('#load-more-reports').hidden", 'first page of all reports');
  await setReportFilter(page, 'reports-kind', 'flaky');
  await waitReports(page, ['filter-c', 'filter-b', 'flaky-report'], 'flaky reports');
  let query = reportQueries.at(-1);
  assert(query.kind === 'flaky' && !('before' in query) && !('open' in query) && query.limit === '50', `Changing the kind sent ${JSON.stringify(query)}.`);
  assert(await evaluate("document.querySelector('#load-more-reports').hidden"), 'A filtered list kept Load more from the old filter.');
  // Facts on the card, taken from the report details.
  const facts = await evaluate("document.querySelector('[data-report-id=filter-b] .report-facts').textContent");
  assert(['Check', 'Documentation checks', 'Target branch', 'release', 'Verdict', 'rerun_refused'].every((part) => facts.includes(part)), `Report facts are incomplete: ${facts}`);
  assert(await evaluate("!document.querySelector('[data-report-id=flaky-report] .report-facts').textContent.includes('Verdict')"), 'A report without details showed an empty verdict.');
  await setReportFilter(page, 'reports-check', 'Coordination checks');
  await waitReports(page, ['filter-c'], 'flaky reports of one check');
  assert(reportQueries.at(-1).kind === 'flaky' && reportQueries.at(-1).check_name === 'Coordination checks', 'Kind and check were not combined.');
  await setReportFilter(page, 'reports-kind', '');
  await waitReports(page, ['filter-c', 'filter-a'], 'one check');
  assert(!('kind' in reportQueries.at(-1)), 'An emptied kind filter was still sent.');
  await setReportFilter(page, 'reports-check', '');
  await setReportFilter(page, 'reports-repository', 'https://example.test/a.git');
  await waitReports(page, ['filter-b', 'filter-a'], 'one repository');
  assert(reportQueries.at(-1).repository_url === 'https://example.test/a.git', 'The repository filter was not sent.');
  await setReportFilter(page, 'reports-target', 'release');
  await waitReports(page, ['filter-b'], 'repository and target branch');
  assert(reportQueries.at(-1).target_branch === 'release', 'The target branch filter was not sent.');
  await setReportFilter(page, 'reports-repository', '');
  await setReportFilter(page, 'reports-target', '');
  await setReportFilter(page, 'reports-task', ' task-copy-id-1 ');
  await waitReports(page, ['filter-a'], 'one task');
  assert(reportQueries.at(-1).task_id === 'task-copy-id-1', 'The task filter was not trimmed and sent.');
  await setReportFilter(page, 'reports-task', '');
  // A filter that matches nothing explains itself instead of claiming there are no reports.
  await setReportFilter(page, 'reports-target', 'no-such-branch');
  await waitPage("document.querySelector('#reports-state').textContent.includes('match these filters') && !document.querySelector('#reports-state').hidden", 'filtered empty state');
  assert(await evaluate("document.querySelectorAll('#reports-list .report-card').length") === 0, 'A filter with no match left cards on screen.');
  await setReportFilter(page, 'reports-target', '');
  // Combined with the open switch.
  await setReportFilter(page, 'reports-kind', 'fix_target');
  await setReportFilter(page, 'reports-filter', 'open');
  await waitReports(page, ['filter-a'], 'open fix_target reports');
  assert(reportQueries.at(-1).open === 'true' && reportQueries.at(-1).kind === 'fix_target', 'Open and kind were not combined.');
  // Further pages keep the filters the first page used, even when a control was edited since.
  await setReportFilter(page, 'reports-filter', 'all');
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 50 && !document.querySelector('#load-more-reports').hidden", 'first page of fix_target reports');
  await evaluate("document.querySelector('#reports-check').value = 'Edited but not applied'");
  await evaluate("document.querySelector('#load-more-reports').click()");
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 51 && document.querySelector('#load-more-reports').hidden", 'second page of fix_target reports');
  query = reportQueries.at(-1);
  assert(query.kind === 'fix_target' && !('check_name' in query) && query.before, `Load more sent ${JSON.stringify(query)}.`);
  // Phone width: the filters wrap instead of overflowing.
  await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth && ['reports-kind', 'reports-check', 'reports-repository', 'reports-target', 'reports-task'].every((id) => document.querySelector('#' + id).getBoundingClientRect().right <= window.innerWidth)"), 'The report filters overflow at phone width.');
  await page.send('Emulation.clearDeviceMetricsOverride');
  // Leave the view as the other checks expect it: every report, no extra filters.
  for (const id of ['reports-kind', 'reports-check']) await evaluate(`document.querySelector('#${id}').value = ''`);
  reports.splice(reports.length - added.length, added.length);
  await setReportFilter(page, 'reports-filter', 'all');
  await waitPage("document.querySelectorAll('#reports-list .report-card').length === 50", 'unfiltered reports');
}

// Integrator reports: open list, resolves, a raced resolve, paging, return.
async function checkIntegratorReports(page) {
  const { evaluate, waitPage } = page;
  await evaluate("document.querySelector('#integrator-reports-button').click()");
  await waitPage("!document.querySelector('#reports-view').hidden && document.querySelectorAll('#reports-list .report-card').length === 2", 'open integrator reports');
  assert(reportQueries.at(-1).open === 'true' && reportQueries.at(-1).limit === '50', 'Open-report listing sent the wrong query.');
  assert(await evaluate("document.querySelector('#reports-list .report-card').textContent.includes('Privilege gate') && document.querySelector('#reports-list .report-card').textContent.includes('Needs a person')"), 'Newest privilege gate is not first or not marked for a person.');
  await checkPrivilegeResolve(page);
  await checkNoteResolve(page);
  await checkAlreadyResolved(page);
  await checkReportPaging(page);
  await checkReportFilters(page);
  await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), 'Integrator reports overflow at phone width.');
  await page.send('Emulation.clearDeviceMetricsOverride');
  await evaluate("document.querySelector('#back-to-project-settings').click()");
  await waitPage("!document.querySelector('#project-view').hidden", 'return to project settings');
}

// Selects a connected-sessions window and waits for its query.
async function chooseSessionWindow({ evaluate, waitPage }, hours) {
  const before = agentSessionQueries.length;
  await evaluate(`(() => { const select = document.querySelector('#agent-sessions-window'); select.value = ${JSON.stringify(hours)}; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await waitPage(`document.querySelectorAll('#agent-sessions-list .agent-session-card').length === ${hours === '0' ? 3 : 2} || document.querySelector('#agent-sessions-state').textContent.includes('No agent sessions')`, `sessions window ${hours}`);
  assert(agentSessionQueries.length > before && agentSessionQueries.at(-1).active_within_hours === hours, `Window ${hours} sent the wrong query.`);
}

// Connected sessions: cards with held work, window switching, refresh, empty and error states, phone width, return.
async function checkAgentSessions(page) {
  const { evaluate, waitPage } = page;
  await evaluate("document.querySelector('#agent-sessions-button').click()");
  await waitPage("!document.querySelector('#agent-sessions-view').hidden && document.querySelectorAll('#agent-sessions-list .agent-session-card').length === 2", 'connected sessions');
  assert(agentSessionQueries.at(-1).active_within_hours === '24', 'Connected sessions did not default to 24 hours.');
  assert(await evaluate("document.querySelector('#agent-sessions-project-label').textContent") === 'Fixture project', 'Connected sessions did not name the project.');
  const reviewer = await evaluate("document.querySelector('[data-session-id=\"session-reviewer\"]').textContent");
  assert(reviewer.includes('builder-agent') && reviewer.includes('claude-code / subagent reviewer-1') && reviewer.includes('Review the fixture change') && reviewer.includes('Agent Review') && reviewer.includes('ws-laptop'), 'Reviewer session card is incomplete.');
  assert((await evaluate("document.querySelector('[data-session-id=\"session-worker\"]').textContent")).includes(task.title), 'Worker session card omits its held task.');
  assert(await evaluate("document.querySelector('[data-session-id=\"session-worker\"] .held-attempts .status-badge')?.textContent === 'Lease expired' && document.querySelector('[data-session-id=\"session-worker\"]').textContent.includes('needs recovery')"), 'Lapsed lease is not marked on the worker card.');
  assert(await evaluate("!document.querySelector('[data-session-id=\"session-reviewer\"] .held-attempts .status-badge') && document.querySelector('[data-session-id=\"session-reviewer\"]').textContent.includes('expires ')"), 'A live lease was marked expired or lost its expiry.');
  await chooseSessionWindow(page, '0');
  assert((await evaluate("document.querySelector('[data-session-id=\"session-idle\"]').textContent")).includes('Holds no attempts'), 'Idle session does not say it holds nothing.');
  await checkClientBuilds(page);
  await checkAgentSessionFilters(page);
  await checkClientBuildStatus(page);
  await chooseSessionWindow(page, '1');
  const before = agentSessionQueries.length;
  await evaluate("document.querySelector('#refresh-agent-sessions').click()");
  await waitPage(`document.querySelectorAll('#agent-sessions-list .agent-session-card').length === 2`, 'refreshed sessions');
  assert(agentSessionQueries.length > before && agentSessionQueries.at(-1).active_within_hours === '1', 'Refresh did not re-query the chosen window.');
  await checkAgentSessionStates(page);
  await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), 'Connected sessions overflow at phone width.');
  await page.send('Emulation.clearDeviceMetricsOverride');
  await evaluate("document.querySelector('#agent-sessions-back').click()");
  await waitPage("!document.querySelector('#project-view').hidden", 'return from connected sessions');
}

// The client build fact (short commit, full commit in the title, a dirty marker, or "Not reported") and the
// integrator and supervisor-host lines above the cards.
async function checkClientBuilds({ evaluate }) {
  const fact = (id) => evaluate(`(() => { const card = document.querySelector('[data-session-id="${id}"]'); const labels = [...card.querySelectorAll('dt')]; const label = labels.find((dt) => dt.textContent === 'Client build'); const value = label?.nextElementSibling; return value && { text: value.textContent, title: value.querySelector('.client-build')?.title ?? null, dirty: Boolean(value.querySelector('.client-build-dirty')) }; })()`);
  const reviewer = await fact('session-reviewer'), worker = await fact('session-worker'), idle = await fact('session-idle');
  assert(reviewer.text === 'agent-coordinator 0.1.2 @ 0123456789ab' && !reviewer.dirty, `Clean build fact is wrong: ${JSON.stringify(reviewer)}`);
  assert(reviewer.title.includes(`Commit ${reviewerCommit}`) && reviewer.title.includes('Target linux-x86_64') && reviewer.title.includes('https://example.test/agent-coordinator.git'), 'The full commit is not in the build title.');
  assert(worker.text.startsWith('agent-coordinator 0.1.2 @ fedcba987654') && worker.dirty && worker.text.endsWith(' dirty') && worker.title.includes(`Commit ${workerCommit}`), `Dirty build fact is wrong: ${JSON.stringify(worker)}`);
  assert(idle.text === 'Not reported' && idle.title === null && !idle.dirty, `Unreported build fact is wrong: ${JSON.stringify(idle)}`);
  const lines = await evaluate("[...document.querySelectorAll('#agent-sessions-builds-list li')].map((li) => li.textContent)");
  assert(await evaluate("!document.querySelector('#agent-sessions-builds').hidden && document.querySelector('#agent-sessions-builds').compareDocumentPosition(document.querySelector('#agent-sessions-list')) & Node.DOCUMENT_POSITION_FOLLOWING"), 'The component builds are not shown above the cards.');
  assert(lines.length === 3, `Expected an integrator line and two host lines, got ${JSON.stringify(lines)}.`);
  assert(lines[0].startsWith('Integrator: agentc-integrator 0.1.2 @ 0123456789ab') && lines[0].includes('last seen') && !lines[0].includes('dirty'), `Integrator line is wrong: ${lines[0]}`);
  assert(lines[1].startsWith('Supervisor host-a: agentc-supervisor 0.1.2 @ unknown commit') && lines[1].includes(' dirty') && lines[1].includes('reported'), `Supervisor host line is wrong: ${lines[1]}`);
  assert(lines[2].startsWith('Supervisor host-b: No build reported') && lines[2].includes('reported'), `Unreported host line is wrong: ${lines[2]}`);
  assert(await evaluate("document.querySelector('#agent-sessions-builds-list li:nth-child(2) .client-build').title.includes('Commit unknown')"), 'An unknown commit is not stated in the title.');
}

// Host, harness and activity filters narrow the loaded cards, combine with each other, make no request, and the cards
// report recorded activity and heartbeats as relative and absolute times without saying anything stopped.
async function checkAgentSessionFilters({ evaluate, waitPage }) {
  const cards = "Array.from(document.querySelectorAll('#agent-sessions-list .agent-session-card')).map(card => card.dataset.sessionId).sort().join(',')";
  const choose = async (name, value) => {
    const before = agentSessionQueries.length;
    await evaluate(`(() => { const select = document.querySelector('#agent-sessions-${name}'); select.value = ${JSON.stringify(value)}; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    assert(agentSessionQueries.length === before, `Changing the ${name} filter sent a request.`);
  };
  const expectCards = async (expected, label) => {
    await waitPage(`${cards} === ${JSON.stringify(expected)}`, label);
  };
  const options = (name) => evaluate(`Array.from(document.querySelectorAll('#agent-sessions-${name} option')).map(option => option.value).join('|')`);
  const count = () => evaluate("document.querySelector('#agent-sessions-count').textContent");
  await expectCards('session-idle,session-reviewer,session-worker', 'all sessions before filtering');
  assert(await count() === 'Showing 3 of 3 loaded sessions', `Unfiltered count was ${await count()}.`);
  assert(await options('host') === '|ws-build-server-with-a-very-long-identifier-that-must-wrap|ws-idle|ws-laptop', 'Host options do not come from the loaded sessions.');
  assert(await options('harness') === '|agent-coordinator-cli|claude-code', 'Harness options do not come from the loaded sessions.');
  assert(await evaluate("document.querySelector('label[for=\"agent-sessions-host\"]').textContent.startsWith('Host') && document.querySelector('label[for=\"agent-sessions-harness\"]').textContent.startsWith('Harness') && document.querySelector('label[for=\"agent-sessions-activity\"]').textContent.startsWith('Activity')"), 'Filter selects lack visible labels.');
  assert(await evaluate("Array.from(document.querySelectorAll('#agent-sessions-activity option')).map(option => option.textContent).join('|')") === 'All|Holding attempts|Idle|Lease expired', 'Activity options changed.');
  await choose('host', 'ws-laptop');
  await expectCards('session-reviewer', 'host filter');
  assert(await count() === 'Showing 1 of 3 loaded sessions', 'Count did not follow the host filter.');
  await choose('host', '');
  await choose('harness', 'agent-coordinator-cli');
  await expectCards('session-idle,session-worker', 'harness filter');
  await choose('activity', 'idle');
  await expectCards('session-idle', 'harness and activity filters');
  await choose('activity', 'expired');
  await expectCards('session-worker', 'lease-expired filter');
  await choose('activity', 'holding');
  await expectCards('session-worker', 'holding filter within a harness');
  await choose('harness', '');
  await expectCards('session-reviewer,session-worker', 'holding filter');
  await choose('host', 'ws-idle');
  await waitPage("document.querySelector('#agent-sessions-state').textContent.includes('No loaded sessions match these filters.') && !document.querySelector('#agent-sessions-list').childElementCount", 'no-match message');
  assert(await count() === 'Showing 0 of 3 loaded sessions', 'Count did not report zero matches.');
  await choose('host', '');
  await choose('activity', '');
  await expectCards('session-idle,session-reviewer,session-worker', 'filters cleared');
  await waitPage("document.querySelector('#agent-sessions-state').hidden", 'state hidden once cards match');
  // The window select still re-queries, and the filters combine with it: the idle session is outside the 24-hour window.
  await choose('host', 'ws-laptop');
  await choose('activity', 'holding');
  const beforeWindow = agentSessionQueries.length;
  await evaluate("(() => { const select = document.querySelector('#agent-sessions-window'); select.value = '24'; select.dispatchEvent(new Event('change', { bubbles: true })); })()");
  await waitPage("document.querySelector('#agent-sessions-count').textContent === 'Showing 1 of 2 loaded sessions'", 'filters combined with the window');
  assert(agentSessionQueries.length === beforeWindow + 1 && agentSessionQueries.at(-1).active_within_hours === '24', 'The window select did not re-query.');
  await expectCards('session-reviewer', 'filters combined with the window');
  assert(await options('host') === '|ws-build-server-with-a-very-long-identifier-that-must-wrap|ws-laptop', 'Host options were not rebuilt from the narrower window.');
  await choose('host', '');
  await choose('activity', '');
  await chooseSessionWindow({ evaluate, waitPage }, '0');
  // Recorded activity and heartbeats, relative to when the list was generated (2026-10-05T10:05Z).
  const reviewer = await evaluate("document.querySelector('[data-session-id=\"session-reviewer\"]').textContent");
  assert(reviewer.includes('(5 min ago)') && reviewer.includes('Last heartbeat') && reviewer.includes('(5 min ago)'), 'Reviewer card lacks relative activity or heartbeat.');
  assert(reviewer.includes('No recorded activity for 5 min'), 'Reviewer card lacks the recorded-activity label.');
  assert(await evaluate("document.querySelector('[data-session-id=\"session-reviewer\"] .held-heartbeat').textContent") === `Last heartbeat ${await evaluate("new Date('2026-10-05T10:00:00Z').toLocaleString([], { year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', timeZoneName: 'short' })")} (5 min ago)`, 'Heartbeat line is not absolute plus relative.');
  assert(await evaluate("document.querySelector('[data-session-id=\"session-reviewer\"] .held-heartbeat').title") === '2026-10-05T10:00:00.000Z', 'Heartbeat time does not carry its UTC instant.');
  const worker = await evaluate("document.querySelector('[data-session-id=\"session-worker\"]').textContent");
  assert(worker.includes('(35 min ago)') && worker.includes('No recorded activity for 35 min'), 'Worker card lacks its relative age.');
  const idle = await evaluate("document.querySelector('[data-session-id=\"session-idle\"]').textContent");
  assert(idle.includes('(26 h ago)') && idle.includes('No recorded activity for 26 h') && !idle.includes('heartbeat'), 'Idle card shows the wrong ages.');
  const wording = await evaluate("document.querySelector('#agent-sessions-view').textContent");
  assert(!/\b(dead|died|crashed|stopped|killed)\b/i.test(wording), 'The sessions page claims a session or process stopped.');
}

// The "Client differs from service" badge (words, not colour alone) with its upgrade note on a differing session only,
// the summary line naming the count and workstations, and the client-build filter, which makes no request.
async function checkClientBuildStatus({ evaluate, waitPage }) {
  const cards = "Array.from(document.querySelectorAll('#agent-sessions-list .agent-session-card')).map(card => card.dataset.sessionId).sort().join(',')";
  const choose = async (value) => {
    const before = agentSessionQueries.length;
    await evaluate(`(() => { const select = document.querySelector('#agent-sessions-client-build'); select.value = ${JSON.stringify(value)}; select.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    assert(agentSessionQueries.length === before, 'Changing the client-build filter sent a request.');
  };
  const badge = (id) => evaluate(`(() => { const card = document.querySelector('[data-session-id="${id}"]'); const node = card?.querySelector('.agent-session-build-differs'); return node ? { text: node.textContent, badge: node.querySelector('.status-badge')?.textContent } : null; })()`);
  await waitPage(`${cards} === 'session-idle,session-reviewer,session-worker'`, 'all sessions before the client-build filter');
  const worker = await badge('session-worker');
  assert(worker && worker.badge === 'Client differs from service' && worker.text === 'Client differs from service upgrade before its next connect, claim or code submission', `Differing session lacks its text badge and note: ${JSON.stringify(worker)}`);
  assert(await badge('session-reviewer') === null && await badge('session-idle') === null, 'A matching or unreported session shows the differing badge.');
  const summary = await evaluate("(() => { const node = document.querySelector('#agent-sessions-build-summary'); return { hidden: node.hidden, text: node.textContent }; })()");
  assert(!summary.hidden && summary.text.startsWith('1 loaded session runs a client build that differs from the service (ws-build-server-with-a-very-long-identifier-that-must-wrap)') && summary.text.includes('upgrade before its next connect, claim or code submission'), `Summary line is wrong: ${JSON.stringify(summary)}`);
  assert(await evaluate("document.querySelector('label[for=\"agent-sessions-client-build\"]').textContent.startsWith('Client build')"), 'The client-build filter lacks a visible label.');
  assert(await evaluate("Array.from(document.querySelectorAll('#agent-sessions-client-build option')).map(option => option.value + ':' + option.textContent).join('|')") === ':All|differs:Differs from service|unknown:Not reported', 'Client-build options changed.');
  await choose('differs');
  await waitPage(`${cards} === 'session-worker'`, 'differs filter');
  assert(await evaluate("document.querySelector('#agent-sessions-count').textContent") === 'Showing 1 of 3 loaded sessions', 'Count did not follow the client-build filter.');
  await choose('unknown');
  await waitPage(`${cards} === 'session-idle'`, 'unknown filter');
  assert(await evaluate("document.querySelector('#agent-sessions-build-summary').textContent.startsWith('1 loaded session runs')"), 'The summary changed with the filter.');
  await evaluate("(() => { const select = document.querySelector('#agent-sessions-host'); select.value = 'ws-laptop'; select.dispatchEvent(new Event('change', { bubbles: true })); })()");
  await waitPage("document.querySelector('#agent-sessions-state').textContent.includes('No loaded sessions match these filters.')", 'client-build filter combined with the host filter');
  await evaluate("(() => { const select = document.querySelector('#agent-sessions-host'); select.value = ''; select.dispatchEvent(new Event('change', { bubbles: true })); })()");
  await choose('');
  await waitPage(`${cards} === 'session-idle,session-reviewer,session-worker'`, 'client-build filter cleared');
  const lines = await evaluate("[...document.querySelectorAll('#agent-sessions-builds-list li')].map((li) => li.textContent)");
  assert(!lines[0].includes('differs from the service') && lines[1].includes('differs from the service (informational: only the CLI refuses)') && !lines[2].includes('differs from the service'), `Component lines do not carry the informational status: ${JSON.stringify(lines)}`);
}

// The empty-window message and a server error both show in the state line.
async function checkAgentSessionStates({ evaluate, waitPage }) {
  agentSessionsMode = 'empty';
  await evaluate("document.querySelector('#refresh-agent-sessions').click()");
  await waitPage("document.querySelector('#agent-sessions-state').textContent === 'No agent sessions are connected to this project in this window.' && !document.querySelector('#agent-sessions-list').childElementCount", 'empty sessions window');
  agentSessionsMode = 'fail';
  await evaluate("document.querySelector('#refresh-agent-sessions').click()");
  await waitPage("document.querySelector('#agent-sessions-state').textContent.includes('temporarily unavailable')", 'sessions load failure');
  agentSessionsMode = 'normal';
  await evaluate("document.querySelector('#refresh-agent-sessions').click()");
  await waitPage("document.querySelectorAll('#agent-sessions-list .agent-session-card').length === 2 && document.querySelector('#agent-sessions-state').hidden", 'sessions recover after a failure');
}

// A report resolution left pending by a reload: retrying it opens the reports
// page before the project list arrives, and the header names the project once it does.
async function checkReloadedResolutionLabel(page, serverPort) {
  const { evaluate, waitPage, send } = page;
  reports.push(fixtureReport('reload-report', 'flaky'));
  const pending = { actor_id: fixtureActor.id, operation: 'resolve_integrator_report', path: '/api/v1/projects/fixture-project/integrator/reports/reload-report/resolve', method: 'POST', key: 'reload-resolution-key', body: { note: 'Resolved across a reload' }, context: { projectId: 'fixture-project' } };
  await evaluate(`sessionStorage.setItem('agent-coordinator.pending-mutation', ${JSON.stringify(JSON.stringify(pending))})`);
  let releaseProjects;
  projectsGate = new Promise((resolveGate) => { releaseProjects = resolveGate; });
  try {
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    const retry = "[...document.querySelectorAll('#global-alert button')].find((button) => button.textContent === 'Retry request')";
    await waitPage(`Boolean(${retry})`, 'retained report resolution after a reload');
    await evaluate(`${retry}.click()`);
    await waitPage("!document.querySelector('#reports-view').hidden && document.querySelector('#reports-project-label').textContent === 'Project'", 'reports opened before the projects load');
    assert(reportResolutions.at(-1).id === 'reload-report' && reportResolutions.at(-1).body.note === 'Resolved across a reload', 'The retained resolution was not retried.');
  } finally { projectsGate = null; releaseProjects(); }
  await waitPage("document.querySelector('#reports-project-label').textContent === 'Fixture project'", 'reports label names the project once projects load');
}

// A non-human actor sees neither the owner control nor report resolution.
async function checkAgentActorControls(page, serverPort) {
  const { evaluate, waitPage, send } = page;
  fixtureActor.kind = 'agent';
  try {
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    await waitPage("document.querySelector('.project-settings-button')", 'agent-actor project list');
    await evaluate("document.querySelector('.project-settings-button').click()");
    await waitPage("!document.querySelector('#project-view').hidden && document.querySelector('#integration-owner-summary').textContent.includes('Current owner')", 'agent-actor settings');
    assert(await evaluate("document.querySelector('#integration-owner-button').hidden"), 'A non-human actor was offered the integration owner control.');
    reports.push(fixtureReport('agent-view-report', 'flaky'));
    await evaluate("document.querySelector('#integrator-reports-button').click()");
    await waitPage("document.querySelector('[data-report-id=\"agent-view-report\"]')", 'agent-actor reports');
    assert(await evaluate("![...document.querySelectorAll('#reports-list button')].some((button) => button.textContent === 'Resolve report')"), 'A non-human actor was offered report resolution.');
  } finally { fixtureActor.kind = 'human'; }
}

// A canceled task says who canceled it, when and why, and links to its replacement, which links back.
async function checkLifecycleReasons({ evaluate, waitPage }, openFixtureTask) {
  const replacement = { ...task, id: 'lifecycle-replacement', title: 'Replacement fixture task', lifecycle: 'open', replaces: [{ task_id: task.id, title: task.title, actor_id: 'fixture-agent', actor_name: 'Fixture agent', reason: 'Superseded by a better plan.', canceled_at: '2026-10-10T00:00:00Z' }], lifecycle_events: [] };
  Object.assign(task, { lifecycle: 'canceled', replaces: [], lifecycle_events: [
    { seq: 3, action: 'canceled', actor_id: 'fixture-agent', actor_name: 'Fixture agent', reason: 'Superseded by a better plan.', replacement_task_id: replacement.id, created_at: '2026-10-10T00:00:00Z' },
    { seq: 2, action: 'archived', actor_id: 'fixture-agent', actor_name: null, reason: null, replacement_task_id: null, created_at: '2026-10-09T00:00:00Z' },
  ] });
  fixtureTasks.set(replacement.id, replacement);
  await openFixtureTask();
  await waitPage("!document.querySelector('#lifecycle-card').hidden", 'lifecycle card');
  const text = await evaluate("document.querySelector('#lifecycle-content').textContent");
  assert(text.includes('Canceled by Fixture agent on') && text.includes(': Superseded by a better plan.') && text.includes(`Replaced by task ${replacement.id}`), `Lifecycle card lacks the cancel reason or replacement: ${text}`);
  assert(text.includes('Archived by fixture-agent on') && text.includes('(no reason was recorded)'), `Lifecycle card invented or hid an unrecorded reason: ${text}`);
  await evaluate("document.querySelector('#lifecycle-content .lifecycle-replacement button').click()");
  await waitPage("document.querySelector('#task-detail-heading').textContent === 'Replacement fixture task' && !document.querySelector('#lifecycle-card').hidden", 'replacement task');
  const back = await evaluate("document.querySelector('#lifecycle-content').textContent");
  assert(back.includes('Replaces') && back.includes(task.title) && back.includes('canceled by Fixture agent on') && back.includes('Superseded by a better plan.'), `The replacement does not link back: ${back}`);
  await evaluate("document.querySelector('#lifecycle-content button').click()");
  await waitPage(`document.querySelector('#task-detail-heading').textContent === ${JSON.stringify(task.title)}`, 'original task');
  fixtureTasks.delete(replacement.id);
  Object.assign(task, { lifecycle: 'open', replaces: [], lifecycle_events: [] });
}

// A human resolves a recovery whose expired attempt recorded a WIP revision: the dialog shows the
// recorded SHA and WIP refs, asks for the fetched SHA instead of the attestations, and posts it.
async function checkVerifiedRecovery({ evaluate, waitPage }, openFixtureTask) {
  Object.assign(task, { work_status: 'in_progress', current_attempt_id: recoveryAttempt.id, attempts: [recoveryAttempt, expiredAttempt], workflow: { activities: [] },
    checkpoints: [{ id: 'fixture-wip', attempt_id: expiredAttempt.id, summary: 'WIP pushed', current_action: '', next_step: '', blockers: [], revision: RECORDED_SHA, created_at: '2026-10-06T09:00:00Z' }] });
  await openFixtureTask();
  const button = "Array.from(document.querySelectorAll('#task-operator-actions button')).find(button => button.textContent === 'Review recovery evidence')";
  // The dashboard runs one mutation at a time; wait until the action is idle.
  await waitPage(`${button}?.disabled === false`, 'idle recovery action');
  await evaluate(`${button}.click()`);
  await waitPage("document.querySelector('dialog[open] #workflow-fetched_revision')", 'verified recovery dialog');
  const note = await evaluate("document.querySelector('#recovery-recorded-revision').textContent");
  assert(note.includes(RECORDED_SHA) && note.includes(`refs/agent-coordinator/candidates/wip/fixture-expired/${RECORDED_SHA}`) && note.includes(`git ls-remote origin 'refs/agent-coordinator/candidates/wip/fixture-expired/${RECORDED_SHA}'`) && note.includes(`git ls-remote origin 'refs/agent-coordinator/candidates/wip/${task.id}/*/${RECORDED_SHA}'`) && !note.includes('launch-1'), 'Recovery dialog does not show the recorded SHA and WIP refs.');
  assert(note.includes('only checks that the SHA you enter equals the recorded one'), 'Recovery dialog overclaims what the service verifies.');
  assert(await evaluate("!document.querySelector('#workflow-saved_work_checked') && !document.querySelector('#workflow-running_jobs_checked')"), 'Verified recovery still asks for local attestations.');
  await evaluate("document.querySelector('#workflow-summary').value = 'Fetched the WIP ref'; document.querySelector('#workflow-fetched_revision').value = 'not-a-sha'; document.querySelector('dialog[open] form').requestSubmit()");
  assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-fetched_revision').validity.patternMismatch"), 'A malformed SHA was submitted.');
  await evaluate(`document.querySelector('#workflow-fetched_revision').value = '${RECORDED_SHA}'; document.querySelector('dialog[open] form').requestSubmit()`);
  const deadline = Date.now() + 10000;
  while (recoveryPosts.length < 1 && Date.now() < deadline) await new Promise((resolveDelay) => setTimeout(resolveDelay, 50));
  const body = recoveryPosts[0];
  assert(body && body.fetched_revision === RECORDED_SHA && body.generation === 2 && !('saved_work_checked' in body), `Recovery posted the wrong body: ${JSON.stringify(body)}`);
  // The service has only received the request; wait for the page to settle it, or the next reload would restore it as a retained request.
  await waitPage("sessionStorage.getItem('agent-coordinator.pending-mutation') === null", 'recovery request settled');
  Object.assign(task, { current_attempt_id: null, attempts: [], checkpoints: [] });
}

const EXTERNAL_SHA = 'fedcba9876543210fedcba9876543210fedcba98';
const completeButton = "Array.from(document.querySelectorAll('#task-operator-actions button')).find(button => button.textContent === 'Complete as delivered externally')";

// A human completes an open task delivered outside the coordinator: the control is offered only
// when the task is eligible, prefilled from the roster, and shows the service's refusal code.
async function checkExternalCompletion({ evaluate, waitPage }, openFixtureTask) {
  const saved = { lifecycle: task.lifecycle, work_status: task.work_status, current_attempt_id: task.current_attempt_id, workflow: task.workflow, archived_at: task.archived_at, revision: task.revision };
  const ineligible = async (description, change) => {
    Object.assign(task, saved, change);
    await openFixtureTask();
    await waitPage(`document.querySelector('#task-detail-heading').textContent === ${JSON.stringify(task.title)} && document.querySelector('#detail-task-id-value').textContent === ${JSON.stringify(task.id)}`, `${description} detail`);
    assert(await evaluate(`!${completeButton}`), `The completion control was offered for ${description}.`);
  };
  await ineligible('a task with a current attempt', { current_attempt_id: 'fixture-attempt' });
  await ineligible('a task under review', { workflow: { phase: 'review', activities: [] } });
  await ineligible('a task with an active integration activity', { workflow: { activities: [{ id: 'fixture-integration', kind: 'integration', status: 'active' }] } });
  await ineligible('an archived task', { archived_at: '2026-09-23T00:00:00Z' });
  await ineligible('a closed task', { lifecycle: 'done', work_status: 'done' });
  fixtureActor.kind = 'agent';
  try { await ineligible('an agent actor', {}); } finally { fixtureActor.kind = 'human'; }

  Object.assign(task, saved, { lifecycle: 'open', work_status: 'ready', current_attempt_id: null, workflow: { activities: [] }, archived_at: null });
  await openFixtureTask();
  await waitPage(`${completeButton}?.disabled === false`, 'idle completion control');
  const openDialog = async () => {
    await evaluate(`${completeButton}.click()`);
    await waitPage("document.querySelector('dialog[open] #workflow-delivered_revision')", 'completion dialog');
  };
  await openDialog();
  const dialog = await evaluate(`(() => { const d = document.querySelector('dialog[open]'); return {
    identities: [...d.querySelectorAll('input[name=check_identity]')].map(input => input.value), readOnly: [...d.querySelectorAll('input[name=check_identity]')].every(input => input.readOnly),
    branch: d.querySelector('#workflow-target_branch').value, text: d.textContent }; })()`);
  assert(dialog.identities.join('|') === 'Coordination checks|Documentation checks' && dialog.readOnly, `Completion dialog did not offer the roster identities: ${dialog.identities}`);
  assert(dialog.branch === 'main', 'Completion dialog did not prefill the target branch.');
  assert(dialog.text.includes('does not verify either'), 'Completion dialog overclaims what the service verifies.');
  await evaluate("document.querySelector('#workflow-delivered_revision').value = 'not-a-sha'; document.querySelector('#workflow-reason').value = 'Landed by scripts/ship.py'; document.querySelector('dialog[open] form').requestSubmit()");
  assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-delivered_revision').validity.patternMismatch") && externalPosts.length === 0, 'A malformed revision was submitted.');
  await evaluate(`document.querySelector('#workflow-delivered_revision').value = '${EXTERNAL_SHA}'; document.querySelector('dialog[open] form').requestSubmit()`);
  assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('dialog[open] input[name=check_success]').validity.valueMissing") && externalPosts.length === 0, 'Completion was sent without every check confirmed.');
  const confirmAll = "document.querySelectorAll('dialog[open] input[name=check_success]').forEach(box => { box.checked = true; }); document.querySelector('dialog[open] form').requestSubmit()";
  // A stale revision is refused: the code is shown and the task reloaded.
  externalRefusals.push({ code: 'task_revision_changed', message: 'The task changed. Reload it before applying this lifecycle action.', change: () => { task.revision += 1; } });
  await evaluate(confirmAll);
  await waitPage(`${ALERT_TEXT}.includes('task_revision_changed') && ${ALERT_TEXT}.includes('The task changed')`, 'refusal code in the alert');
  await waitPage("sessionStorage.getItem('agent-coordinator.pending-mutation') === null", 'refused completion settled');
  assert(externalPosts.length === 1 && task.lifecycle === 'open', 'The refused completion changed the task.');
  // The refusal reloads the task; reopen the dialog only once the page shows the reloaded revision.
  await waitPage(`document.querySelector('#detail-task-revision').textContent === ${JSON.stringify(String(saved.revision + 1))} && ${completeButton}?.disabled === false`, 'reloaded task after the refusal');
  await openDialog();
  await evaluate(`document.querySelector('#workflow-delivered_revision').value = '${EXTERNAL_SHA}'; document.querySelector('#workflow-reason').value = 'Landed by scripts/ship.py'; ${confirmAll}`);
  await waitPage(`${ALERT_TEXT}.includes('completed as delivered externally') && !${completeButton}`, 'completed task');
  const [first, second] = externalPosts;
  assert(first.expected_revision === saved.revision && second.expected_revision === saved.revision + 1, 'The retry did not use the reloaded task revision.');
  const expected = { delivered_revision: EXTERNAL_SHA, target_branch: 'main', reason: 'Landed by scripts/ship.py', checks: [{ identity: 'Coordination checks', conclusion: 'success' }, { identity: 'Documentation checks', conclusion: 'success' }] };
  assert(Object.keys(second).length === 5 && Object.entries(expected).every(([key, value]) => JSON.stringify(second[key]) === JSON.stringify(value)), `External completion posted the wrong body: ${JSON.stringify(second)}`);
  await waitPage("sessionStorage.getItem('agent-coordinator.pending-mutation') === null", 'completion settled');
  Object.assign(task, saved);
}

async function typeSearch({ evaluate }, id, value) {
  await evaluate(`(() => { const input = document.querySelector('#${id}'); input.value = ${JSON.stringify(value)}; input.dispatchEvent(new Event('input', { bubbles: true })); })()`);
}

async function visibleTitles({ evaluate }, listId) {
  return evaluate(`[...document.querySelectorAll('#${listId} .task-row .task-title')].map((node) => node.textContent)`);
}

// Text search on the task name or id, for the queue, completed and archived views.
async function checkTaskSearch(page) {
  const { evaluate } = page;
  // Task queue: 30 "Fixture task N" rows plus the original task, case-insensitively.
  await typeSearch(page, 'tasks-search', 'COPY THIS');
  let titles = await visibleTitles(page, 'tasks-list');
  assert(titles.length === 1 && titles[0] === task.title, `Queue search returned ${JSON.stringify(titles)}.`);
  // Task id: a substring of one id, then a complete id.
  await typeSearch(page, 'tasks-search', 'ID-123');
  titles = await visibleTitles(page, 'tasks-list');
  assert(titles.length === 1 && titles[0] === task.title, `Queue id substring search returned ${JSON.stringify(titles)}.`);
  await typeSearch(page, 'tasks-search', 'task-copy-id-7');
  titles = await visibleTitles(page, 'tasks-list');
  assert(titles.length === 1 && titles[0] === 'Fixture task 8', `Queue full id search returned ${JSON.stringify(titles)}.`);
  await typeSearch(page, 'tasks-search', 'Fixture task 2');
  titles = await visibleTitles(page, 'tasks-list');
  assert(titles.length === 11 && titles.every((title) => title.includes('Fixture task 2')), `Queue prefix search returned ${titles.length} tasks.`);
  assert(await evaluate("document.querySelector('#tasks-page-status').textContent") === 'Page 1 of 11 tasks', 'Queue search did not update the page summary.');
  await typeSearch(page, 'tasks-search', 'no such task');
  assert((await visibleTitles(page, 'tasks-list')).length === 0, 'Queue search with no match still listed tasks.');
  assert(await evaluate("document.querySelector('#tasks-state').textContent.includes('match this search')"), 'Queue search with no match gave no empty message.');
  await typeSearch(page, 'tasks-search', '');
  assert((await visibleTitles(page, 'tasks-list')).length === 30, 'Clearing the queue search did not restore every task.');
  // Completed tasks keep their own search text.
  await typeSearch(page, 'tasks-search', 'Fixture task 2');
  await evaluate("document.querySelector('#completed-tasks-tab').click()");
  await page.waitPage("document.querySelector('#tasks-heading').textContent === 'Completed tasks' && document.querySelectorAll('#tasks-list .task-row').length === 1", 'completed tasks view');
  assert(await evaluate("document.querySelector('#tasks-search').value") === '', 'The queue search text leaked into the completed view.');
  await typeSearch(page, 'tasks-search', 'nothing');
  assert((await visibleTitles(page, 'tasks-list')).length === 0, 'Completed search with no match still listed tasks.');
  await typeSearch(page, 'tasks-search', 'completed FIXTURE');
  assert((await visibleTitles(page, 'tasks-list')).join() === 'Completed fixture task', 'Completed search did not match the task name.');
  await typeSearch(page, 'tasks-search', '');
  assert((await visibleTitles(page, 'tasks-list')).length === 1, 'Clearing the completed search did not restore every completed task.');
  await evaluate("document.querySelector('#task-queue-tab').click()");
  await page.waitPage("document.querySelector('#tasks-heading').textContent === 'Task queue' && document.querySelector('#tasks-search').value === 'Fixture task 2'", 'queue search restored');
  await typeSearch(page, 'tasks-search', '');
  // Archived tasks.
  await evaluate("document.querySelector('#archived-tasks-tab').click()");
  await page.waitPage("document.querySelectorAll('#archived-list .task-row').length === 2", 'archived tasks view');
  await typeSearch(page, 'archived-search', 'retired');
  assert((await visibleTitles(page, 'archived-list')).join() === 'Older retired item', 'Archived search did not match the task name.');
  await typeSearch(page, 'archived-search', 'nothing');
  assert((await visibleTitles(page, 'archived-list')).length === 0, 'Archived search with no match still listed tasks.');
  await typeSearch(page, 'archived-search', '');
  assert((await visibleTitles(page, 'archived-list')).length === 2, 'Clearing the archived search did not restore every archived task.');
  await evaluate("document.querySelector('#task-queue-tab').click()");
  await page.waitPage("!document.querySelector('#tasks-view').hidden && document.querySelectorAll('#tasks-list .task-row').length === 30", 'queue after search checks');
}

// The words a POSIX shell reads from a copied command, so the test proves quoting by running the shell, not by pattern.
function shellWords(command) {
  assert(command.startsWith('agent-coordinator '), `Command does not start with the CLI name: ${command}`);
  const script = `cmd() { for word in "$@"; do printf '%s\\0' "$word"; done; }; cmd ${command.slice('agent-coordinator'.length)}`;
  return execFileSync('sh', ['-c', script], { encoding: 'utf8' }).split('\0').slice(0, -1);
}

// The task page's CLI commands disclosure: which commands each task state offers, their quoting, their copy buttons and the clipboard fallback.
async function checkCliCommands({ evaluate, waitPage, send }, openFixtureTask) {
  const saved = JSON.parse(JSON.stringify(task));
  const commands = () => evaluate("[...document.querySelectorAll('#task-cli-commands-content .cli-command')].map((row) => ({ label: row.querySelector('.cli-command-label').textContent, command: row.querySelector('code').textContent, ownership: row.classList.contains('ownership'), copy: row.querySelector('button.button')?.getAttribute('aria-label') }))");
  const open = async (patch) => {
    Object.assign(task, { lifecycle: 'open', work_status: 'ready', current_attempt_id: null, human_delivered: false, archived_at: null, attempts: [], checkpoints: [], lifecycle_events: [], workflow: { activities: [] }, job_evidence: { jobs: [], reservations: [] }, revision: 7 }, patch);
    await openFixtureTask();
    await waitPage("document.querySelectorAll('#task-cli-commands-content .cli-command').length > 0", 'CLI commands');
    await evaluate("document.querySelector('#task-cli-commands').open = true");
    return commands();
  };
  const plain = (list) => list.map((item) => item.command);
  const history = (id) => [`agent-coordinator tasks history --id ${id} --kind attempts --limit 50`, `agent-coordinator tasks history --id ${id} --kind checkpoints --limit 50`];
  const forbidden = /token|password|proof|credential|session|state-dir|https?:|\.toml/i;

  let list = await open({});
  assert(JSON.stringify(plain(list)) === JSON.stringify([`agent-coordinator tasks show --id ${task.id}`, ...history(task.id), `agent-coordinator claim --task ${task.id} --revision 7`]), `Ready task commands differ: ${JSON.stringify(plain(list))}`);
  const claim = list.find((item) => item.command.includes(' claim '));
  assert(claim.ownership && /takes ownership/i.test(claim.label), 'The claim command is not labelled as taking ownership.');
  assert(list.filter((item) => item !== claim).every((item) => !item.ownership && !/ownership/i.test(item.label)), 'A read-only command is labelled as taking ownership.');
  assert(await evaluate("document.querySelector('#task-cli-commands > summary').textContent") === 'CLI commands', 'The disclosure has no visible CLI commands label.');
  assert(!list.some((item) => forbidden.test(item.command)), 'A command carries a credential, session, state directory or URL.');
  assert(await evaluate("[...document.querySelectorAll('#task-cli-commands-content button')].every((button) => button.tagName === 'BUTTON' && button.type === 'button' && button.tabIndex >= 0 && button.getAttribute('aria-label').startsWith('Copy command: '))"), 'A copy control is not a labelled keyboard-reachable button.');

  // Every copy button writes exactly its own command; when the clipboard refuses, that command is selected instead.
  for (let index = 0; index < list.length; index++) {
    await evaluate(`window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = false; document.querySelectorAll('#task-cli-commands-content button')[${index}].click()`);
    await waitPage('window.__copiedTaskDetailValue !== null', `CLI command ${index} clipboard write`);
    assert(await evaluate('window.__copiedTaskDetailValue') === list[index].command, `Copy button ${index} did not write exactly its command.`);
    assert((await evaluate("document.querySelector('#detail-copy-feedback').textContent")).includes('copied to clipboard'), 'Copy success was not reported.');
    await evaluate(`window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = true; document.querySelectorAll('#task-cli-commands-content button')[${index}].click()`);
    await waitPage("document.querySelector('#detail-copy-feedback').classList.contains('fallback')", `CLI command ${index} fallback`);
    const selected = await evaluate("window.getSelection().toString()"); assert(selected === list[index].command, `Clipboard fallback ${index} did not select exactly its command: ${JSON.stringify(selected)}.`);
    assert(await evaluate('window.__copiedTaskDetailValue') === null, 'A refused clipboard write was reported as written.');
    await evaluate("window.__rejectTaskDetailClipboard = false");
  }
  // At phone width the opened disclosure stays inside the page and its copy buttons stay reachable.
  await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await evaluate("(() => { const details = document.querySelector('#task-cli-commands'); details.open = true; const fits = document.documentElement.scrollWidth <= window.innerWidth && [...details.querySelectorAll('button')].every((button) => button.getBoundingClientRect().right <= window.innerWidth); return fits; })()"), 'The CLI commands overflow the page at phone width.');
  await send('Emulation.clearDeviceMetricsOverride');

  // Workflow activities add the review and integration lists; jobs add one inspect command each, quoted for the shell.
  const jobId = "job-1'; echo PWNED #";
  list = await open({ work_status: 'waiting_review', workflow: { activities: [{ id: 'activity-1', kind: 'agent_review', status: 'queued' }] }, job_evidence: { jobs: [{ id: jobId, label: 'Gate' }, { id: 'plain-job' }], reservations: [] } });
  assert(JSON.stringify(plain(list).slice(0, 4)) === JSON.stringify([`agent-coordinator tasks show --id ${task.id}`, ...history(task.id), `agent-coordinator reviews list --task ${task.id}`]), `Workflow commands differ: ${JSON.stringify(plain(list))}`);
  assert(plain(list).includes(`agent-coordinator integrations list --task ${task.id}`), 'Integration list is missing for a task with workflow activities.');
  const jobCommand = list.find((item) => item.command.includes('jobs inspect') && !item.command.includes('plain-job')).command;
  assert(JSON.stringify(shellWords(jobCommand)) === JSON.stringify(['jobs', 'inspect', '--job', jobId]), `A job ID was not quoted for the shell: ${jobCommand}`);
  assert(plain(list).includes('agent-coordinator jobs inspect --job plain-job'), 'A plain job ID was needlessly quoted or missing.');
  assert(!list.some((item) => / claim | recovery /.test(item.command)), 'A task under review offered claim or recovery.');

  // Recovery inspect appears only for recovery_required, and never a claim.
  const attemptId = 'attempt$(echo PWNED)`id`"x"';
  list = await open({ work_status: 'recovery_required', current_attempt_id: attemptId, attempts: [{ id: attemptId, task_id: task.id, generation: 1, mode: 'work', state: 'expired' }] });
  const recovery = list.filter((item) => item.command.includes('recovery inspect'));
  assert(recovery.length === 1 && JSON.stringify(shellWords(recovery[0].command)) === JSON.stringify(['recovery', 'inspect', '--attempt', attemptId]), `Recovery inspect is wrong: ${JSON.stringify(plain(list))}`);
  assert(!list.some((item) => item.ownership || / claim /.test(item.command)), 'A recovery-required task offered a claim.');

  // Claim never appears for owned, human-delivered, archived, blocked or planned tasks, nor recovery inspect.
  for (const patch of [{ work_status: 'in_progress', current_attempt_id: 'live-attempt' }, { human_delivered: true }, { archived_at: '2026-09-23T00:00:00Z', lifecycle: 'canceled' }, { work_status: 'blocked', blocked_reason: 'Needs a decision' }, { work_status: 'planned', lifecycle: 'planned' }]) {
    list = await open(patch);
    assert(!list.some((item) => item.ownership || / claim | recovery /.test(item.command)), `Unexpected claim or recovery for ${JSON.stringify(patch)}.`);
    assert(plain(list).includes(`agent-coordinator tasks show --id ${task.id}`), 'The show command vanished.');
  }

  // A task ID with shell metacharacters is quoted in every command; one with control characters yields no command.
  const hostile = "task'; echo PWNED; `id` $(id) \"x\" #";
  const hostileTask = { ...JSON.parse(JSON.stringify(task)), id: hostile, title: 'Hostile ID task', lifecycle_events: [], replaces: [{ task_id: task.id, title: task.title, actor_id: 'a', reason: 'r', canceled_at: '2026-10-10T00:00:00Z' }], work_status: 'ready', lifecycle: 'open', workflow: { activities: [{ id: 'activity-2', kind: 'agent_review', status: 'queued' }] }, job_evidence: { jobs: [], reservations: [] } };
  fixtureTasks.set(hostile, hostileTask);
  Object.assign(task, { lifecycle: 'open', work_status: 'ready', current_attempt_id: null, workflow: { activities: [] }, job_evidence: { jobs: [], reservations: [] }, lifecycle_events: [{ seq: 1, action: 'canceled', actor_id: 'a', reason: 'r', replacement_task_id: hostile, created_at: '2026-10-10T00:00:00Z' }] });
  await openFixtureTask();
  await evaluate("document.querySelector('#lifecycle-content .lifecycle-replacement button').click()");
  await waitPage("document.querySelector('#task-detail-heading').textContent === 'Hostile ID task' && document.querySelectorAll('#task-cli-commands-content .cli-command').length > 0", 'hostile ID task');
  list = await commands();
  const expected = { 'tasks show': ['tasks', 'show', '--id', hostile], 'reviews list': ['reviews', 'list', '--task', hostile], 'integrations list': ['integrations', 'list', '--task', hostile], ' claim ': ['claim', '--task', hostile, '--revision', '7'] };
  for (const [needle, words] of Object.entries(expected)) {
    const item = list.find((entry) => entry.command.includes(needle));
    assert(item && JSON.stringify(shellWords(item.command)) === JSON.stringify(words), `Hostile task ID was not safely quoted for ${needle}: ${item?.command}`);
  }
  assert(list.filter((entry) => entry.command.includes('tasks history')).every((entry) => shellWords(entry.command)[3] === hostile), 'Hostile task ID was not safely quoted in task history.');
  await evaluate("document.querySelector('#lifecycle-content button').click()");
  await waitPage(`document.querySelector('#task-detail-heading').textContent === ${JSON.stringify(task.title)}`, 'original task');
  fixtureTasks.delete(hostile);

  const controlId = 'job-\nrm';
  list = await open({ job_evidence: { jobs: [{ id: controlId }, { id: '-dash' }], reservations: [] }, lifecycle_events: [] });
  assert(!list.some((item) => item.command.includes('rm')), 'A control-character ID produced a command.');
  assert(plain(list).includes('agent-coordinator jobs inspect --job=-dash'), 'A leading-dash ID can be read as an option.');
  Object.keys(task).forEach((key) => delete task[key]); Object.assign(task, saved);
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

// Exercise the real edit dialog in Chrome and verify both kind directions.
async function checkTaskKind({ evaluate, waitPage, send }) {
  for (const [before, after] of [['code', 'general'], ['general', 'code']]) {
    const revision = task.revision;
    await evaluate(`document.querySelector('button[aria-label="Edit task"]').click()`);
    await waitPage("document.querySelector('dialog[open] #workflow-kind')", 'task kind dialog');
    assert(await evaluate("document.querySelector('#workflow-kind').value") === before, 'Kind select did not preserve the current kind.');
    if (before === 'code' && process.env.TASK_KIND_SCREENSHOT) {
      const { data } = await send('Page.captureScreenshot', { format: 'png' });
      await writeFile(process.env.TASK_KIND_SCREENSHOT, Buffer.from(data, 'base64'));
    }
    await evaluate(`(() => {
      document.querySelector('#workflow-kind').value = ${JSON.stringify(after)};
      document.querySelector('#workflow-criteria').value = 'Verify kind correction';
      document.querySelector('dialog[open] form').requestSubmit();
    })()`);
    await waitPage(`document.querySelector('#detail-task-revision').textContent === ${JSON.stringify(String(revision + 1))}`, 'saved kind correction');
    assert(kindPatches.at(-1).kind === after && kindPatches.at(-1).expected_revision === revision, 'Task kind save omitted the selection or revision.');
    assert(task.kind === after, 'Task kind was not saved.');
    assert(!('not_before' in kindPatches.at(-1)), 'An edit that left the schedule alone sent not_before.');
  }
  // Scheduled opening: a planned task's time is sent as RFC 3339, shown back in local time, and cleared with null.
  const submitSchedule = async (value) => {
    const revision = task.revision;
    await evaluate(`document.querySelector('button[aria-label="Edit task"]').click()`);
    await waitPage("document.querySelector('dialog[open] #workflow-not_before')", 'schedule field');
    await evaluate(`(() => { document.querySelector('#workflow-planned').value = 'true'; document.querySelector('#workflow-not_before').value = ${JSON.stringify(value)}; document.querySelector('dialog[open] form').requestSubmit(); })()`);
    await waitPage(`document.querySelector('#detail-task-revision').textContent === ${JSON.stringify(String(revision + 1))}`, 'saved schedule');
  };
  await submitSchedule('2030-01-02T03:04');
  assert(kindPatches.at(-1).not_before === new Date('2030-01-02T03:04').toISOString() && kindPatches.at(-1).planned === true, 'The schedule was not sent as an RFC 3339 time on a planned task.');
  // The page rebinds its Edit button to the saved task a moment after the revision shows; retry until it does.
  let shown = '';
  for (let tries = 0; tries < 50 && shown !== '2030-01-02T03:04'; tries++) {
    await evaluate(`document.querySelector('button[aria-label="Edit task"]').click()`);
    await waitPage("document.querySelector('dialog[open] #workflow-not_before')", 'schedule field');
    shown = await evaluate("document.querySelector('#workflow-not_before').value");
    if (shown !== '2030-01-02T03:04') { await evaluate("document.querySelector('dialog[open]').close()"); await new Promise((resolveDelay) => setTimeout(resolveDelay, 100)); }
  }
  assert(shown === '2030-01-02T03:04', 'The edit dialog did not show the scheduled time.');
  await evaluate("document.querySelector('dialog[open]').close()");
  await submitSchedule('');
  assert(kindPatches.at(-1).not_before === null, 'Clearing the field did not send null: ' + JSON.stringify(kindPatches.at(-1)));
}

async function main() {
  const server = await fixtureServer();
  const serverPort = server.address().port;
  const debugPort = await unusedPort();
  const profile = await mkdtemp(join(tmpdir(), 'agent-coordinator-copy-test-'));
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
    const pageSocket = page.find((item) => item.id === target.targetId).webSocketDebuggerUrl;
    connection = await connect(pageSocket);
    socket = connection.connection;
    const { send } = connection;
    const evaluate = async (expression) => {
      const result = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (result.exceptionDetails) throw new Error(`${result.exceptionDetails.exception?.description || result.exceptionDetails.text} IN: ${expression.slice(0, 300)}`);
      return result.result.value;
    };

    await send('Page.enable');
    await send('Page.addScriptToEvaluateOnNewDocument', { source: `
      window.__copiedTaskDetailValue = null;
      window.__rejectTaskDetailClipboard = false;
      window.__credentialDownloadRequested = false;
      Object.defineProperty(Navigator.prototype, 'clipboard', { configurable: true, value: {
        writeText(value) {
          if (window.__rejectTaskDetailClipboard) return Promise.reject(new DOMException('Denied', 'NotAllowedError'));
          window.__copiedTaskDetailValue = value;
          return Promise.resolve();
        }
      }});
      const anchorClick = HTMLAnchorElement.prototype.click;
      HTMLAnchorElement.prototype.click = function () {
        if (this.id === 'download-credential') { window.__credentialDownloadRequested = true; return; }
        return anchorClick.call(this);
      };
    ` });
    await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
    const waitPage = async (expression, label) => {
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline) {
        if (await evaluate(expression)) return;
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 30));
      }
      throw new Error(`Timed out waiting for ${label} (alert: ${await evaluate("document.querySelector('#global-alert')?.textContent || ''")})`);
    };
    await waitPage("document.querySelector('.project-open')", 'project list');
    const press = async (key, code, virtualKey) => {
      await send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: virtualKey, text: key === 'Enter' ? '\r' : '' });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: virtualKey });
    };
    const back = async () => {
      await evaluate("document.querySelector('.nav-item[data-view=overview]').click()");
      await waitPage("!document.querySelector('#overview-view').hidden", 'return to projects');
    };
    await evaluate(`(() => {
      const title = document.querySelector('.project-card h3');
      const range = document.createRange(); range.selectNodeContents(title);
      window.getSelection().removeAllRanges(); window.getSelection().addRange(range);
      title.click();
    })()`);
    assert(await evaluate("!document.querySelector('#overview-view').hidden && window.getSelection().toString() === 'Fixture project'"), 'Selecting project text navigated away.');
    await evaluate("window.getSelection().removeAllRanges(); document.querySelector('.project-card h3').click()");
    await waitPage("!document.querySelector('#tasks-view').hidden && document.querySelector('#tasks-list .task-row')", 'card title navigation');
    assert(await evaluate("document.querySelector('#project-select').value") === 'fixture-project', 'Card opened the wrong project.');
    await back();
    await evaluate("document.querySelector('.project-card').click()");
    await waitPage("!document.querySelector('#tasks-view').hidden", 'blank card navigation');
    await back();
    await evaluate("document.querySelector('.project-settings-button').focus()");
    await press('Tab', 'Tab', 9);
    assert(await evaluate("document.activeElement.classList.contains('autonomy-open')"), 'Autonomy is not reachable by Tab.');
    await press('Tab', 'Tab', 9);
    assert(await evaluate("document.activeElement.classList.contains('project-open')"), 'Open tasks is not reachable by Tab.');
    assert(await evaluate("getComputedStyle(document.activeElement).outlineStyle !== 'none' && parseFloat(getComputedStyle(document.activeElement).outlineWidth) > 0"), 'Open tasks has no visible keyboard focus.');
    await press('Enter', 'Enter', 13);
    await waitPage("!document.querySelector('#tasks-view').hidden", 'keyboard task navigation');
    await back();
    await evaluate("document.querySelector('.project-settings-button').focus()");
    await press('Enter', 'Enter', 13);
    await waitPage("!document.querySelector('#project-view').hidden", 'keyboard settings navigation');
    assert(await evaluate("document.activeElement.id") === 'project-heading', 'Settings heading did not receive focus.');
    assert(await evaluate("document.querySelector('#tasks-view').hidden"), 'Settings gear also opened tasks.');
    assert(await evaluate("document.querySelector('#project-binding-content button').textContent") === 'Download', 'Project binding download action is missing.');
    await evaluate("document.querySelector('#project-binding-content button').click()");
    await waitPage("document.querySelector('#project-binding-content button').textContent === 'Downloaded'", 'binding download');
    assert(await evaluate("document.querySelector('#project-binding-content code').textContent.includes('project_id = \"fixture-project\"')"), 'Binding omitted the current project.');
    assert(await evaluate("!document.querySelector('#project-view').hidden"), 'Binding download navigated away.');
    const ui = { evaluate, waitPage, send };
    await checkIntegrationOwner(ui);
    await checkIntegratorReports(ui);
    await checkAgentSessions(ui);
    await send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
    assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), 'Settings page overflows at phone width.');
    await evaluate("document.querySelector('#back-to-projects').click()");
    await waitPage("!document.querySelector('#overview-view').hidden", 'settings return navigation');
    assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), 'Project cards overflow at phone width.');
    await send('Emulation.clearDeviceMetricsOverride');
    await evaluate("window.__copiedTaskDetailValue = null; document.querySelector('.project-open').click()");
    await waitPage("document.querySelector('#tasks-list .task-row')", 'task queue');
    await evaluate("document.querySelector('#archived-tasks-tab').click()");
    await waitPage("document.querySelector('#archived-list .task-title')?.textContent === 'Archived fixture task'", 'dedicated archived tasks view');
    assert(await evaluate("!document.querySelector('#archived-view').hidden && document.querySelector('#tasks-view').hidden"), 'Archived tasks did not open in a separate view.');
    await evaluate("document.querySelector('#archived-list [role=button]').click()");
    await waitPage("!document.querySelector('#task-detail-content').hidden", 'archived task detail');
    assert(await evaluate("document.querySelector('#task-operator-actions').textContent.includes('Restore archived task')"), 'Archived task did not expose an explicit restore action.');
    await evaluate("document.querySelector('#back-to-tasks').click()");
    await waitPage("!document.querySelector('#archived-view').hidden", 'return to archive list');
    await evaluate("document.querySelector('#task-queue-tab').click()");
    await waitPage("!document.querySelector('#tasks-view').hidden", 'return from archive');
    assert(await evaluate("!Array.from(document.querySelectorAll('#tasks-list .task-title')).some(node => node.textContent === 'Archived fixture task')"), 'An archived task appeared in the main task queue.');
    assert(await evaluate("document.querySelectorAll('#tasks-list .task-row').length") === 25, `The first task page did not use the default page size (${await evaluate("document.querySelectorAll('#tasks-list .task-row').length")}).`);
    assert(await evaluate("document.querySelector('.task-id-value').textContent") === task.id, 'Queue task ID differs.');
    for (const selector of ['.task-title', '.task-id-value']) {
      const selected = await evaluate(`(() => {
        const node = document.querySelector('${selector}');
        const range = document.createRange(); range.selectNodeContents(node);
        window.getSelection().removeAllRanges(); window.getSelection().addRange(range);
        node.click();
        return { value: window.getSelection().toString(), queueVisible: !document.querySelector('#tasks-view').hidden, selectable: getComputedStyle(node).userSelect };
      })()`);
      assert(selected.value === (selector === '.task-title' ? task.title : task.id), 'Queue selection differs from task identity.');
      assert(selected.queueVisible && selected.selectable === 'text', 'Selecting queue identity navigated away or is disabled.');
    }
    await evaluate("window.getSelection().removeAllRanges()");
    for (const width of [1280, 390, 320]) {
      await send('Emulation.setDeviceMetricsOverride', { width, height: 844, deviceScaleFactor: 1, mobile: true });
      assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), `Task queue overflows at ${width}px.`);
    }
    await send('Emulation.clearDeviceMetricsOverride');
    await evaluate("document.querySelector('#tasks-next-page').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent.startsWith('Page 2')", 'next task page');
    assert(await evaluate("document.querySelectorAll('#tasks-list .task-row').length") === 5, 'Next page did not show the remaining tasks.');
    assert(await evaluate("document.querySelectorAll('#tasks-page-numbers button').length") === 2, 'The second page was not represented by a numbered control.');
    await evaluate("document.querySelector('#tasks-previous-page').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent.startsWith('Page 1')", 'previous task page');
    await evaluate("(() => { const size = document.querySelector('#tasks-page-size'); size.value = '10'; size.dispatchEvent(new Event('change', { bubbles: true })); })()");
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 10", 'page size update');
    await evaluate("document.querySelector('#tasks-last-page').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent === 'Page 3 of 30 tasks'", 'last task page');
    await evaluate("document.querySelector('#tasks-first-page').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent.startsWith('Page 1')", 'first task page');
    await evaluate("[...document.querySelectorAll('#tasks-page-numbers button')].find((button) => button.textContent === '2').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent.startsWith('Page 2')", 'numbered task page');
    await evaluate("document.querySelector('#tasks-first-page').click()");
    await waitPage("document.querySelector('#tasks-page-status').textContent.startsWith('Page 1')", 'first task page before detail');
    await evaluate("(() => { const size = document.querySelector('#tasks-page-size'); size.value = '50'; size.dispatchEvent(new Event('change', { bubbles: true })); })()");
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 30", 'all fixture queue tasks');
    const doneFixtureTask = { ...task, id: 'task-copy-id-done', title: 'Completed fixture task' };
    tasks.push(doneFixtureTask);
    await evaluate("document.querySelector('#refresh-tasks').click()");
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 31 && [...document.querySelectorAll('#tasks-list .task-row .task-title')].some((node) => node.textContent === 'Completed fixture task')", 'new example task in queue');
    assert(await evaluate("![...document.querySelector('#status-filter').options].some((option) => option.value === 'done')"), 'Task queue still offers a Done status filter.');
    doneFixtureTask.lifecycle = 'done'; doneFixtureTask.work_status = 'done';
    await evaluate("document.querySelector('#refresh-tasks').click()");
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 30 && ![...document.querySelectorAll('#tasks-list .task-row .task-title')].some((node) => node.textContent === 'Completed fixture task')", 'queue after completing example task');
    assert(await evaluate("![...document.querySelectorAll('#tasks-list .task-row .task-title')].some((node) => node.textContent === 'Completed fixture task')"), 'A completed task appeared in the task queue.');
    await evaluate("document.querySelector('#completed-tasks-tab').click()");
    await waitPage("[...document.querySelectorAll('#tasks-list .task-row .task-title')].some((node) => node.textContent === 'Completed fixture task')", 'completed task view');
    assert(await evaluate("document.querySelector('#tasks-heading').textContent === 'Completed tasks'"), 'Completed task view has the wrong heading.');
    assert(await evaluate("document.querySelectorAll('#tasks-list .task-row').length === 1"), 'Completed view included non-completed tasks.');
    await evaluate("document.querySelector('#task-queue-tab').click()");
    await waitPage("document.querySelector('#tasks-heading').textContent === 'Task queue'", 'return to task queue');
    assert(await evaluate("![...document.querySelectorAll('#tasks-list .task-row .task-title')].some((node) => node.textContent === 'Completed fixture task')"), 'A completed task appeared after returning to the task queue.');
    await evaluate("(() => { const size = document.querySelector('#tasks-page-size'); size.value = '25'; size.dispatchEvent(new Event('change', { bubbles: true })); })()");
    await evaluate("(() => { const size = document.querySelector('#tasks-page-size'); size.value = '50'; size.dispatchEvent(new Event('change', { bubbles: true })); })()");
    await waitPage("document.querySelectorAll('#tasks-list .task-row').length === 30 && document.querySelector('#tasks-page-status').textContent === 'Page 1 of 30 tasks'", 'latest 50-item selection');
    assert(await evaluate("document.querySelectorAll('#tasks-list .task-row').length === 30 && document.querySelector('#tasks-page-size').value === '50' && document.querySelector('#tasks-page-status').textContent === 'Page 1 of 30 tasks'"), 'The 50-item selection did not show every queued task on one page.');
    await checkTaskSearch(ui);
    await evaluate("document.querySelector('#tasks-list .task-row[role=button]').focus()");
    await press('Enter', 'Enter', 13);
    await waitPage("document.querySelector('#task-detail-content') && !document.querySelector('#task-detail-content').hidden", 'task detail');

    await checkTaskKind(ui);
    assert(await evaluate("document.querySelector('#task-detail-heading').textContent") === task.title, 'Task name was not rendered exactly.');
    assert(await evaluate("document.querySelector('#detail-task-id-value').textContent") === task.id, 'Task ID was not rendered exactly.');
    assert(await evaluate("(() => { const labels = Array.from(document.querySelectorAll('#task-operator-actions button'), button => (button.getAttribute('aria-label') || button.textContent)); return labels.includes('Archive task') && labels.includes('Cancel task'); })()"), 'Open task did not expose labeled archive and cancellation controls.');
    assert(await evaluate("!document.querySelector('#copy-task-name') && !document.querySelector('#copy-task-id')"), 'Copy task name and Copy task ID buttons were not removed.');
    await evaluate("document.querySelector('#task-detail-heading').click()");
    await waitPage("window.__copiedTaskDetailValue !== null", 'task-name clipboard write');
    assert(await evaluate('window.__copiedTaskDetailValue') === task.title, 'Clicking the task name did not write the exact task title.');

    await evaluate("window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = true; document.querySelector('#detail-task-id-value').click()");
    await waitPage("document.querySelector('#detail-copy-feedback').textContent.includes('Clipboard access was unavailable')", 'manual-copy fallback');
    assert(await evaluate('window.getSelection().toString()') === task.id, 'Clipboard fallback did not select the exact task ID.');
    assert(await evaluate("document.querySelector('#detail-copy-feedback').classList.contains('fallback')"), 'Clipboard fallback was not identified to assistive technology and styling.');
    await evaluate("window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = false; document.querySelector('#detail-task-id-value').click()");
    await waitPage("window.__copiedTaskDetailValue !== null", 'task-id clipboard write');
    assert(await evaluate('window.__copiedTaskDetailValue') === task.id, 'Clicking the task ID did not write the exact task ID.');
    const openFixtureTask = async () => {
      await send('Page.navigate', { url: `http://127.0.0.1:${serverPort}/` });
      await waitPage("document.querySelector('.project-open')", 'fixture project');
      await evaluate("document.querySelector('.project-open').click()");
      await waitPage("document.querySelector('#tasks-list .task-row')", 'fixture queue');
      await evaluate("document.querySelector('#tasks-list .task-row').click()");
      await waitPage("!document.querySelector('#task-detail-content').hidden", 'fixture detail');
    };
    await openFixtureTask();
    const palette = '<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12"><rect width="12" height="12" fill="#123456"/></svg>';
    await evaluate(`(() => { const input = document.querySelector('#task-attachment-files'); const transfer = new DataTransfer(); transfer.items.add(new File([${JSON.stringify(palette)}], 'palette.svg', { type: 'image/svg+xml' })); input.files = transfer.files; document.querySelector('#upload-task-attachments').click(); })()`);
    await waitPage("!document.querySelector('#retry-task-attachments').hidden", 'saved attachment retry after uncertain upload');
    assert(await evaluate("document.querySelector('#task-attachments-state').textContent.includes('saved bytes and request keys')"), 'Uncertain attachment upload did not explain safe retry.');
    await evaluate("document.querySelector('#retry-task-attachments').click()");
    await waitPage("document.querySelector('#task-attachments-list').textContent.includes('palette.svg') && document.querySelector('#task-attachments-list a')", 'uploaded task attachment');
    const downloadedAttachment = await evaluate("(async () => { const link = document.querySelector('#task-attachments-list .task-attachment-heading a'); const response = await fetch(link.href); return { ok: response.ok, filename: link.download, label: link.getAttribute('aria-label'), iconOnly: link.textContent === '' && Boolean(link.querySelector('svg')), besideName: link.previousElementSibling?.textContent === 'palette.svg', type: response.headers.get('content-type'), body: await response.text() }; })()");
    assert(downloadedAttachment.ok && downloadedAttachment.filename === 'palette.svg' && downloadedAttachment.body === palette, 'The attachment download did not preserve the uploaded image context.');
    assert(downloadedAttachment.iconOnly && downloadedAttachment.besideName && downloadedAttachment.label === 'Download palette.svg', 'The attachment download is not an icon button beside the attachment name.');
    assert(downloadedAttachment.type === 'image/svg+xml', `The attachment downloaded as ${downloadedAttachment.type}, not its image/svg+xml media type.`);
    assert(attachmentUploadKeys.length === 2 && attachmentUploadKeys[0] === attachmentUploadKeys[1], 'Retry did not reuse the exact binary upload idempotency key.');
    const mixedFiles = [
      { name: 'pixel.png', type: 'image/png', bytes: [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff] },
      { name: 'notes.txt', type: 'text/plain', bytes: [...Buffer.from('plain notes\n')] },
      { name: 'brief.pdf', type: 'application/pdf', bytes: [...Buffer.from('%PDF-1.4\n%%EOF\n')] }
    ];
    await evaluate(`(() => { const input = document.querySelector('#task-attachment-files'); const transfer = new DataTransfer(); for (const file of ${JSON.stringify(mixedFiles)}) transfer.items.add(new File([new Uint8Array(file.bytes)], file.name, { type: file.type })); input.files = transfer.files; document.querySelector('#upload-task-attachments').click(); })()`);
    await waitPage("document.querySelectorAll('#task-attachments-list .task-attachment-heading a').length === 4", 'download icons for every uploaded file type');
    const downloads = await evaluate("(async () => Promise.all([...document.querySelectorAll('#task-attachments-list .task-attachment-entry')].map(async (entry) => { const link = entry.querySelector('.task-attachment-heading a'); const response = await fetch(link.href); return { name: entry.querySelector('strong').textContent, filename: link.download, listed: entry.querySelector('p').textContent.split(' · ')[0], type: response.headers.get('content-type'), disposition: response.headers.get('content-disposition'), bytes: [...new Uint8Array(await response.arrayBuffer())] }; })))()");
    for (const expected of [{ name: 'palette.svg', type: 'image/svg+xml', bytes: [...Buffer.from(palette)] }, ...mixedFiles]) {
      const got = downloads.find((entry) => entry.name === expected.name);
      assert(got, `${expected.name} has no download icon.`);
      assert(got.type === expected.type && got.listed === expected.type, `${expected.name} downloaded as ${got.type} (listed ${got.listed}), not ${expected.type}.`);
      assert(got.filename === expected.name && got.disposition.startsWith('attachment') && JSON.stringify(got.bytes) === JSON.stringify(expected.bytes), `${expected.name} did not download with its own name and bytes.`);
    }
    task.lifecycle = 'canceled';
    task.work_status = 'canceled';
    await openFixtureTask();
    assert(await evaluate("document.querySelector('#task-operator-actions').textContent.includes('Delete task')"), 'Canceled task did not expose the labeled delete control.');
    await evaluate("[...document.querySelectorAll('#task-operator-actions button')].find(button => button.textContent === 'Delete task').click()");
    await waitPage("document.querySelector('dialog[open] h2')?.textContent === 'Delete task'", 'delete confirmation');
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('soft delete that retains task and audit history')"), 'Delete confirmation did not explain retained task and audit history.');
    await evaluate("document.querySelector('dialog[open] button[type=button]').click()");
    task.lifecycle = 'open';
    task.work_status = 'ready';
    const submission = { id: 'fixture-submission', task_id: task.id, kind: 'code', summary: 'Saved candidate', candidate_revision: 'fixture-source', acceptance_evidence: [] };
    task.blocked_reason = 'Saved blocker\nRepository access must be restored.';
    for (const phase of ['review', 'integration', 'done']) {
      task.lifecycle = phase === 'done' ? 'done' : 'open';
      task.work_status = phase === 'done' ? 'done' : `waiting_${phase}`;
      task.workflow = { phase, submission, activities: phase === 'review' ? [{ id: 'fixture-review', kind: 'human_review', status: 'queued' }] : [] };
      await openFixtureTask();
      assert(await evaluate("!Array.from(document.querySelectorAll('#task-operator-actions button')).some(button => (button.getAttribute('aria-label') || button.textContent) === 'Resolve blocker')"), `Ordinary blocker resolution offered during ${phase}.`);
      if (phase === 'review') {
        assert(await evaluate("document.querySelector('#workflow-content').textContent.includes('Start human review')"), 'Human review start action missing.');
        assert(await evaluate("document.querySelector('#workflow-content').textContent.includes('The review is reserved for you only when you record your decision')"), 'Review claim-on-decision explanation missing.');
        // An earlier step's retried upload may still be pending; the dashboard runs one mutation at a time.
        await waitPage("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review')?.disabled === false", 'idle review action');
        await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review').click()");
        await waitPage("document.querySelector('dialog[open] #workflow-decision')", 'unclaimed human review dialog');
        await evaluate("document.querySelector('dialog[open]').close()");
        assert(workflowPosts.length === 0, 'Opening or dismissing the review form claimed the review.');
        await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review').click()");
        await waitPage("document.querySelector('dialog[open] #workflow-decision')", 'reopened human review dialog');
        const awaitPosts = async (count) => { const until = Date.now() + 10000; while (workflowPosts.length < count && Date.now() < until) await new Promise((resolveDelay) => setTimeout(resolveDelay, 50)); };
        const actions = () => workflowPosts.map((post) => post.action).join();
        // The dashboard silently ignores a submit while an earlier step's request is still in flight; resubmit until one starts.
        const submitUntilPosted = async () => { const before = workflowPosts.length; for (let tries = 0; tries < 20 && workflowPosts.length === before; tries += 1) { await evaluate("document.querySelector('dialog[open] form').requestSubmit()"); const until = Date.now() + 500; while (workflowPosts.length === before && Date.now() < until) await new Promise((resolveDelay) => setTimeout(resolveDelay, 50)); } };
        failNextReview = true;
        // Scope to the open dialog: the dismissed one may not have been removed yet and shares the field ids.
        await evaluate("document.querySelector('dialog[open] #workflow-decision').value = 'approved'; document.querySelector('dialog[open] #workflow-summary').value = 'Synthetic review'");
        await submitUntilPosted();
        await awaitPosts(3);
        assert(actions() === 'claim,review,release', `A failed decision did not give its claim back: ${actions()} (alert: ${await evaluate("document.querySelector('#global-alert')?.textContent || ''")}; form: ${await evaluate("JSON.stringify({open: Boolean(document.querySelector('dialog[open]')), valid: document.querySelector('dialog[open] form')?.checkValidity(), recording: document.querySelector('dialog[open] form')?.dataset.recording})")})`);
        assert(workflowPosts[2].body.generation === 3, 'Release did not name the claimed attempt.');
        await waitPage("document.querySelector('dialog[open] .dialog-error')?.textContent.includes('The submission changed.')", 'review failure shown in the form');
        assert(await evaluate("document.querySelector('dialog[open] #workflow-decision').value === 'approved' && document.querySelector('dialog[open] #workflow-summary').value === 'Synthetic review'"), 'The failed form lost the entered decision.');
        // Let the release's own detail reload finish, so the retry's claim reload is the one held open.
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 800));
        detailDelay = 1500;
        await submitUntilPosted();
        await awaitPosts(4);
        // Resubmit while the claim's detail reload is held: the form must not start a second claim-then-review chain.
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 400));
        assert(await evaluate("!document.querySelector('dialog[open] .dialog-error')"), 'The previous failure note stayed during the retry.');
        await evaluate("document.querySelector('dialog[open] form').requestSubmit()");
        await awaitPosts(5);
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 1500));
        detailDelay = 0;
        assert(actions() === 'claim,review,release,claim,review', `Retry did not claim then review: ${actions()}`);
        assert(workflowPosts[0].body.expected_submission_id === 'fixture-submission', 'Claim did not pin the submission.');
        assert(workflowPosts[4].body.generation === 3 && workflowPosts[4].body.decision === 'approved', 'Review did not use the claimed attempt generation.');
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after recording');
        // The decision request cannot start after a fresh claim (its pending-request save fails once):
        // the form reports it, gives the claim back, and a retry still works.
        const startedAt = workflowPosts.length;
        await waitPage("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review')?.disabled === false", 'idle review action for the not-started case');
        await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review').click()");
        await waitPage("document.querySelector('dialog[open] #workflow-decision')", 'review dialog for the not-started case');
        await evaluate("document.querySelector('dialog[open] #workflow-decision').value = 'approved'; document.querySelector('dialog[open] #workflow-summary').value = 'Synthetic review'");
        await evaluate("(() => { const save = Storage.prototype.setItem; let armed = true; Storage.prototype.setItem = function (key, value) { let path = ''; try { path = JSON.parse(value).path || ''; } catch (_) {} if (armed && path.endsWith('/review')) { armed = false; throw new Error('Synthetic storage failure'); } return save.call(this, key, value); }; })()");
        await submitUntilPosted();
        await awaitPosts(startedAt + 2);
        assert(workflowPosts.slice(startedAt).map((post) => post.action).join() === 'claim,release', `A decision that could not start did not give its claim back: ${workflowPosts.slice(startedAt).map((post) => post.action).join()}`);
        await waitPage("document.querySelector('dialog[open] .dialog-error')?.textContent.includes('could not start')", 'not-started decision reported in the form');
        await waitPage("document.querySelector('dialog[open] button[type=submit]')?.disabled === false", 'idle form after the not-started decision');
        await submitUntilPosted();
        await awaitPosts(startedAt + 4);
        assert(workflowPosts.slice(startedAt + 2).map((post) => post.action).join() === 'claim,review', 'The form stayed stuck after a decision that could not start.');
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after the retry');
        // The summary is bounded in UTF-8 bytes, like the service: 6000 three-byte characters exceed it.
        await waitPage("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review')?.disabled === false", 'idle review action for the byte limit');
        await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review').click()");
        await waitPage("document.querySelector('dialog[open] #workflow-summary')", 'review dialog for the byte limit');
        assert(await evaluate("(() => { const summary = document.querySelector('dialog[open] #workflow-summary'); summary.value = '\u20ac'.repeat(6000); summary.dispatchEvent(new Event('input')); return !summary.validity.valid && summary.maxLength === 16384; })()"), 'An over-limit summary in bytes was accepted.');
        // A summary within its own limit but over the 8192-byte evidence limit is still recordable with a remedy:
        // the evidence copied from it is cut to 8192 bytes, never mid-character.
        const evidenceAt = workflowPosts.length;
        await evaluate("(() => { const form = document.querySelector('dialog[open]'); form.querySelector('#workflow-decision').value = 'changes_requested'; const summary = form.querySelector('#workflow-summary'); summary.value = 'a'.repeat(8191) + '\u20ac' + 'b'.repeat(900); summary.dispatchEvent(new Event('input')); form.querySelector('#workflow-findings').value = 'Fix the thing'; })()");
        await submitUntilPosted();
        await awaitPosts(evidenceAt + 2);
        const recorded = workflowPosts[evidenceAt + 1].body;
        assert(workflowPosts.slice(evidenceAt).map((post) => post.action).join() === 'claim,review', 'The long-summary decision was not claimed then recorded.');
        assert(recorded.summary.length === 9092 && recorded.findings[0].evidence === 'a'.repeat(8191), 'Finding evidence was not cut to 8192 bytes at a character boundary.');
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after the long-summary decision');
        // A claim the form could not give back, or whose outcome is uncertain, is kept: the retry reuses it and never claims again.
        const startReview = async (label) => {
          await waitPage("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review')?.disabled === false", `idle review action for ${label}`);
          await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Start human review').click()");
          await waitPage("document.querySelector('dialog[open] #workflow-decision')", `review dialog for ${label}`);
          await evaluate("document.querySelector('dialog[open] #workflow-decision').value = 'approved'; document.querySelector('dialog[open] #workflow-summary').value = 'Synthetic review'");
        };
        const sentSince = (at) => workflowPosts.slice(at).map((post) => post.action).join();
        const pause = (milliseconds) => new Promise((resolveDelay) => setTimeout(resolveDelay, milliseconds));
        const failRelease = "(() => { const save = Storage.prototype.setItem; let armed = true; Storage.prototype.setItem = function (key, value) { let path = ''; try { path = JSON.parse(value).path || ''; } catch (_) {} if (armed && path.endsWith('/release')) { armed = false; throw new Error('Synthetic storage failure'); } return save.call(this, key, value); }; })()";
        const formIdle = "document.querySelector('dialog[open] .dialog-error') && document.querySelector('dialog[open] button[type=submit]')?.disabled === false";
        // An uncertain (5xx) answer after the form's claim gives nothing back; the retained request is retried with the same attempt.
        let at = workflowPosts.length;
        workflowScript.push({ action: 'claim', generation: 5 }, { action: 'review', status: 503, code: 'unavailable', message: 'The service is busy.' });
        await startReview('the uncertain decision');
        await submitUntilPosted();
        await awaitPosts(at + 2);
        await waitPage("document.querySelector('dialog[open] .dialog-error')?.textContent.includes('The service is busy.') && document.querySelector('#global-alert')?.textContent.includes('may still be processing')", 'uncertain decision reported');
        await pause(800);
        assert(sentSince(at) === 'claim,review', `An uncertain decision sent a release or a second request: ${sentSince(at)}`);
        await evaluate("Array.from(document.querySelectorAll('#global-alert button')).find(button => button.textContent === 'Retry request').click()");
        await awaitPosts(at + 3);
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after the uncertain retry');
        assert(sentSince(at) === 'claim,review,review', `The uncertain retry claimed again or released: ${sentSince(at)}`);
        assert(workflowPosts[at + 1].body.generation === 5 && workflowPosts[at + 2].body.generation === 5 && workflowPosts[at + 2].body.decision === 'approved', 'The uncertain retry did not record under the same attempt generation.');
        // A release that cannot start keeps the claim; the retry records under it without a second claim.
        at = workflowPosts.length;
        workflowScript.push({ action: 'claim', generation: 9 });
        failNextReview = true;
        await startReview('the unreleasable claim');
        await evaluate(failRelease);
        await submitUntilPosted();
        await awaitPosts(at + 2);
        await waitPage(formIdle, 'refused decision reported with an idle form');
        await pause(800);
        assert(sentSince(at) === 'claim,review', `A release that cannot start was sent anyway: ${sentSince(at)}`);
        await submitUntilPosted();
        await awaitPosts(at + 3);
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after reusing the kept claim');
        assert(sentSince(at) === 'claim,review,review', `The retry did not reuse the kept claim: ${sentSince(at)}`);
        assert(workflowPosts[at + 2].body.generation === 9, 'The retry did not record under the kept attempt generation.');
        // A kept attempt the service answers with lease_expired is forgotten: the error is shown and the next submit claims afresh.
        at = workflowPosts.length;
        workflowScript.push({ action: 'claim', generation: 11 });
        failNextReview = true;
        await startReview('the lost lease');
        await evaluate(failRelease);
        await submitUntilPosted();
        await awaitPosts(at + 2);
        await waitPage(formIdle, 'refused decision reported before the lease is lost');
        workflowScript.push({ action: 'review', status: 409, code: 'lease_expired', message: 'This ownership grant is no longer valid.' }, { action: 'claim', generation: 12 });
        await submitUntilPosted();
        await awaitPosts(at + 3);
        await waitPage("document.querySelector('dialog[open] .dialog-error')?.textContent.includes('This ownership grant is no longer valid.') && document.querySelector('dialog[open] button[type=submit]')?.disabled === false", 'lease loss reported in the form');
        await pause(800);
        assert(sentSince(at) === 'claim,review,review', `The lost lease was released or claimed too early: ${sentSince(at)}`);
        assert(workflowPosts[at + 2].body.generation === 11, 'The first retry did not use the kept attempt.');
        await submitUntilPosted();
        await awaitPosts(at + 5);
        await waitPage("!document.querySelector('dialog[open] #workflow-decision')", 'review form closed after claiming afresh');
        assert(sentSince(at) === 'claim,review,review,claim,review', `The dead attempt was not dropped for a fresh claim: ${sentSince(at)}`);
        assert(workflowPosts[at + 4].body.generation === 12 && workflowPosts[at + 4].body.decision === 'approved', 'The decision did not use the fresh claim generation.');
        // An ended session (401) after the claim gives nothing back: a release would only fail again.
        at = workflowPosts.length;
        workflowScript.push({ action: 'review', status: 401, code: 'authentication_required', message: 'Sign in.' });
        await startReview('the ended session');
        await submitUntilPosted();
        await awaitPosts(at + 2);
        await pause(800);
        assert(sentSince(at) === 'claim,review', `An ended session sent a release: ${sentSince(at)}`);
        // The ended session closes the form and leaves its request saved; once it has, drop the request and reload so the later steps start clean.
        await waitPage("!document.querySelector('dialog[open]') && sessionStorage.getItem('agent-coordinator.pending-mutation') !== null", 'ended session closing the review form');
        await evaluate("sessionStorage.removeItem('agent-coordinator.pending-mutation')");
        await openFixtureTask();
      }
    }
    task.lifecycle = 'open'; task.work_status = 'waiting_review';
    task.workflow = { phase: 'review', submission, activities: [{ id: 'fixture-review', kind: 'human_review', status: 'active', current_attempt: { id: 'fixture-attempt', generation: 1, owner_id: 'fixture-operator', session_id: 'fixture-browser', state: 'active', valid_by_time: true, owner_authorized: true } }] };
    await openFixtureTask();
    await evaluate("Array.from(document.querySelectorAll('#workflow-content button')).find(button => button.textContent === 'Record human review').click()");
    await waitPage("document.querySelector('dialog[open] #workflow-decision')", 'human review dialog');
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('fixture-submission')"), 'Review does not identify the saved submission.');
    assert(await evaluate("document.querySelector('#workflow-decision').value") === '', 'Review decision is preselected.');
    await evaluate("document.querySelector('#workflow-summary').value = 'Summary only'; document.querySelector('dialog[open] form').requestSubmit()");
    assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('#workflow-decision').validity.valueMissing"), 'Review recorded without a chosen decision.');
    await evaluate("document.querySelector('#workflow-decision').value = 'approved'; document.querySelector('#workflow-summary').value = 'Synthetic review'; document.querySelector('#workflow-findings').value = 'Still needs a fix'; document.querySelector('dialog[open] form').requestSubmit()");
    assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && !document.querySelector('#workflow-findings').validity.valid"), 'Required remedies allowed approval.');
    await evaluate("document.querySelector('dialog[open]').close()");

    await checkCliCommands({ evaluate, waitPage, send }, openFixtureTask);
    await checkVerifiedRecovery({ evaluate, waitPage }, openFixtureTask);
    await checkLifecycleReasons({ evaluate, waitPage }, openFixtureTask);
    await checkExternalCompletion({ evaluate, waitPage }, openFixtureTask);
    task.work_status = 'blocked'; task.workflow = { activities: [] };
    await openFixtureTask();
    // The recovery step's mutation may still be in flight; the dashboard runs one mutation at a time.
    await waitPage("Array.from(document.querySelectorAll('#task-operator-actions button')).find(button => (button.getAttribute('aria-label') || button.textContent) === 'Resolve blocker')?.disabled === false", 'idle blocker action');
    await evaluate("Array.from(document.querySelectorAll('#task-operator-actions button')).find(button => (button.getAttribute('aria-label') || button.textContent) === 'Resolve blocker').click()");
    await waitPage("document.querySelector('dialog[open] .saved-blocker')", 'saved blocker dialog');
    assert(await evaluate("document.querySelector('.saved-blocker').textContent") === task.blocked_reason, 'Saved blocker reason was lost.');
    assert(await evaluate("document.querySelector('#workflow-reason').maxLength") === 4096, 'Resolution evidence bound changed.');
    assert(await evaluate("document.querySelector('dialog[open]').textContent.includes('Record what changed and how you checked it.')"), 'Resolution instructions missing.');
    const helpSelector = 'dialog[open] [aria-label="Help: Resolution evidence"]';
    const helpVisible = "!document.querySelector('dialog[open] [role=tooltip]').hidden";
    await evaluate(`document.querySelector('${helpSelector}').focus()`);
    await waitPage(helpVisible, 'keyboard help');
    await press('Escape', 'Escape', 27);
    assert(await evaluate("Boolean(document.querySelector('dialog[open]')) && document.querySelector('dialog[open] [role=tooltip]').hidden"), 'Escape closed dialog or failed to dismiss help.');
    const helpPoint = await evaluate(`(() => { const node = document.querySelector('${helpSelector}'); node.scrollIntoView(); const rect = node.getBoundingClientRect(); return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 }; })()`);
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...helpPoint });
    await waitPage(helpVisible, 'pointer hover help');
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 0, y: 0 });
    await waitPage("document.querySelector('dialog[open] [role=tooltip]').hidden", 'hover dismissal');
    await send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ ...helpPoint, radiusX: 1, radiusY: 1 }] });
    await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await waitPage(helpVisible, 'emulated touch help');
    await send('Emulation.setDeviceMetricsOverride', { width: 375, height: 844, deviceScaleFactor: 1, mobile: true });
    assert(await evaluate("document.documentElement.scrollWidth <= window.innerWidth"), 'Blocker dialog overflows on phone.');
    await evaluate("document.querySelector('dialog[open]').close()");
    await evaluate("document.querySelector('button.nav-item[data-view=\"admin\"]').click()");
    await waitPage("!document.querySelector('#admin-view').hidden", 'admin view');
    await evaluate("document.querySelector('#agent-name').value = 'Synthetic agent'; document.querySelector('#issue-form').requestSubmit()");
    await waitPage("!document.querySelector('#token-reveal').hidden", 'issued token reveal');
    assert(await evaluate("document.querySelector('#issued-token').textContent") === 'synthetic-token-for-clipboard-test', 'Issued token was not revealed exactly.');
    assert(await evaluate('window.__credentialDownloadRequested'), 'Credential download was not prepared.');
    await evaluate("window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = false; document.querySelector('#copy-token').focus()");
    await press('Enter', 'Enter', 13);
    await waitPage("window.__copiedTaskDetailValue === 'synthetic-token-for-clipboard-test'", 'keyboard token clipboard write');
    assert(await evaluate("document.querySelector('#issue-feedback').textContent") === 'Token copied to clipboard.', 'Token success feedback was not truthful.');
    await evaluate("window.__copiedTaskDetailValue = null; window.__rejectTaskDetailClipboard = true; document.querySelector('#copy-token').click()");
    await waitPage("document.querySelector('#issue-feedback').textContent.includes('Clipboard access was unavailable')", 'token manual-copy fallback');
    assert(await evaluate('window.getSelection().toString()') === 'synthetic-token-for-clipboard-test', 'Token fallback did not select the complete synthetic token.');
    await checkAgentActorControls(ui, serverPort);
    await checkReloadedResolutionLabel(ui, serverPort);
    console.log('PASS: headless Chrome verified task kind prefill and revision-checked saves in both directions, project navigation, the confirmed integration owner setting (held-integration refusal included), integrator reports listing, paging (with a failed-page retry) and resolution (privilege allow/deny, already-resolved refusal, and the project label after a reload with a pending resolution), connected agent sessions (held review and work attempts, the lapsed-lease marker, activity windows, host/harness/activity filters that combine with each other and the window without a request, relative and absolute activity and heartbeat times, client builds per session with a dirty marker and an unreported note, integrator and supervisor-host builds, the "Client differs from service" badge, summary line and client-build filter, refresh, empty and error states), human-only owner and resolve controls, dedicated archived-task view, queue exclusion, task lifecycle controls and deletion safeguards, keyboard focus, queue/completed-task separation, task-name search in the queue, completed and archived views, pagination, task attachments with safe uncertain-upload retry and download, binding download, task-detail and issued-token copy/fallback, per-state CLI inspection and resume commands with shell quoting and copy/fallback, completion action gating, human-review dialog, service-verified recovery dialog (fetched SHA instead of attestations), lifecycle reasons with replacement links in both directions, the human-only external-completion control (eligibility, roster-prefilled checks, request body, refusal codes), saved blockers, and keyboard/hover/emulated-touch help.');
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
