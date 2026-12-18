// End-to-end MCP test driver for Windows (Node >= 18, no dependencies).
// Usage: node scripts/e2e_mcp.mjs [path-to-autogui.exe] [fixture-title]
// Requires an already-running `autogui fixture-app --title <fixture-title>` window.

import { spawn, execFile } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const releaseExe = join(root, 'target', 'release', 'autogui.exe');
const debugExe = join(root, 'target', 'debug', 'autogui.exe');
const exe = process.argv[2] ?? (existsSync(releaseExe) ? releaseExe : debugExe);
const fixtureTitle = process.argv[3] ?? 'AutoGUI Fixture';
const sentinel = process.argv[4] ?? 'SENTINEL-PW-42';

const work = mkdtempSync(join(tmpdir(), 'autogui-e2e-'));
const approvalFile = join(work, 'approval.json');
const runsDir = join(work, 'runs');
const workflowsFile = join(work, 'workflows.json');

let failures = 0;
function check(cond, label, detail = '') {
  if (cond) {
    console.log(`PASS  ${label}`);
  } else {
    failures += 1;
    console.log(`FAIL  ${label}${detail ? ' :: ' + detail : ''}`);
  }
}

function sleep(ms) { return new Promise(r => setTimeout(r, ms)); }

function runCli(args) {
  return new Promise((resolveRun) => {
    execFile(exe, args, { timeout: 8000 }, (err, stdout, stderr) => {
      resolveRun({ code: err ? (err.code ?? 1) : 0, stdout: String(stdout), stderr: String(stderr) });
    });
  });
}

// ---- MCP stdio client ----
const child = spawn(exe, [
  'mcp', '--mode', 'background', '--private', fixtureTitle,
  '--approval-file', approvalFile, '--runs-dir', runsDir, '--workflows-file', workflowsFile,
], { stdio: ['pipe', 'pipe', 'pipe'] });

let stderrBuf = '';
child.stderr.on('data', d => { stderrBuf += d.toString(); });

const pending = new Map();
let nextId = 1;
let outBuf = '';
child.stdout.on('data', chunk => {
  outBuf += chunk.toString('utf8');
  let idx;
  while ((idx = outBuf.indexOf('\n')) >= 0) {
    const line = outBuf.slice(0, idx).trim();
    outBuf = outBuf.slice(idx + 1);
    if (!line) continue;
    let msg;
    try { msg = JSON.parse(line); } catch (e) {
      console.log('NON-JSON STDOUT:', line);
      failures += 1;
      continue;
    }
    if (msg.id !== undefined && pending.has(msg.id)) {
      const { resolve: res, reject: rej } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) rej(new Error(JSON.stringify(msg.error))); else res(msg.result);
    }
  }
});
child.on('exit', (code) => {
  for (const { reject } of pending.values()) reject(new Error(`server exited ${code}: ${stderrBuf}`));
  pending.clear();
});

function rpc(method, params, timeoutMs = 15000) {
  const id = nextId++;
  const msg = { jsonrpc: '2.0', id, method };
  if (params !== undefined) msg.params = params;
  return new Promise((res, rej) => {
    const timer = setTimeout(() => {
      if (pending.has(id)) { pending.delete(id); rej(new Error(`timeout waiting for ${method}`)); }
    }, timeoutMs);
    pending.set(id, {
      resolve: v => { clearTimeout(timer); res(v); },
      reject: e => { clearTimeout(timer); rej(e); },
    });
    child.stdin.write(JSON.stringify(msg) + '\n');
  });
}
function notify(method, params) {
  const msg = { jsonrpc: '2.0', method };
  if (params !== undefined) msg.params = params;
  child.stdin.write(JSON.stringify(msg) + '\n');
}
async function callTool(name, args = {}) {
  const result = await rpc('tools/call', { name, arguments: args }, 20000);
  const textPart = result.content?.find(c => c.type === 'text');
  let payload = null;
  try { payload = JSON.parse(textPart?.text ?? 'null'); } catch { payload = null; }
  return { raw: result, text: textPart?.text ?? '', payload, image: result.content?.find(c => c.type === 'image') };
}

// Approve the first pending human confirmation (acts as the human via the CLI).
async function approveNextPending(decision = 'allow_once') {
  for (let i = 0; i < 100; i++) {
    const res = await runCli(['pending', '--approval-file', approvalFile]);
    if (res.code === 0) {
      try {
        const list = JSON.parse(res.stdout).pending ?? [];
        if (list.length > 0) {
          const id = list[0].confirm_id;
          const ap = await runCli(['approve', id, '--decision', decision, '--approval-file', approvalFile]);
          return { confirmId: id, request: list[0], approve: ap };
        }
      } catch { /* console may not be ready yet */ }
    }
    await sleep(100);
  }
  throw new Error('no pending approval appeared');
}

async function main() {
  // 1. initialize
  const init = await rpc('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'e2e-test', version: '0.1.0' },
  });
  check(init.serverInfo?.name === 'autogui', 'initialize returns serverInfo', JSON.stringify(init));
  check(init.protocolVersion === '2025-06-18', 'protocol version negotiated', init.protocolVersion);
  notify('notifications/initialized');

  // 2. tools/list
  const tools = await rpc('tools/list', {});
  const names = (tools.tools ?? []).map(t => t.name).sort();
  check(JSON.stringify(names) === JSON.stringify([
    'gui_act', 'gui_annotate', 'gui_ax_query', 'gui_bind_session', 'gui_fast_run', 'gui_list_windows',
    'gui_observe', 'gui_point', 'gui_stop', 'gui_workflow',
  ]), 'tools/list exposes all 10 contract tools', JSON.stringify(names));

  // 3. gui_list_windows
  const lw = await callTool('gui_list_windows', {});
  const fixture = lw.payload?.windows?.find(w => w.title === fixtureTitle);
  check(!!fixture, 'gui_list_windows finds fixture window', lw.text.slice(0, 300));
  check(fixture && fixture.pid > 0 && fixture.can_background === true, 'fixture window is background-capable', JSON.stringify(fixture));

  // 4. gui_observe
  const obs = await callTool('gui_observe', { include_image: true, include_ax: true });
  check(obs.raw.isError === false, 'gui_observe succeeds', obs.text.slice(0, 300));
  const obsText = obs.text;
  const ax = obs.payload?.ax?.elements ?? [];
  check(ax.length >= 5, 'AX table contains controls', `count=${ax.length}`);
  check(ax.some(e => e.role === 'Edit' && (e.name ?? '').startsWith('Full name')), 'AX has Full name edit');
  check(ax.some(e => e.role === 'Button' && e.name === 'Save'), 'AX has Save button');
  check(ax.some(e => e.role === 'Edit' && (e.name ?? '').startsWith('Password')), 'AX has Password edit');
  check(!obsText.includes(sentinel), 'AX text never contains password sentinel');
  check(obs.payload?.frame?.password_masked === true, 'private frame reports password_masked');
  check(!!obs.image && obs.image.mimeType === 'image/jpeg' && obs.image.data.startsWith('/9j/'), 'gui_observe returns JPEG image content');
  check(obs.payload?.state?.bound_process?.pid === fixture.pid, 'session bound to fixture pid');

  const nameEdit = ax.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'));
  const passEdit = ax.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Password'));
  const saveBtn = ax.find(e => e.role === 'Button' && e.name === 'Save');
  check(!!nameEdit && !!passEdit && !!saveBtn, 'refs resolved');

  // 5. gui_ax_query
  const q = await callTool('gui_ax_query', { role: 'Button', name_contains: 'save' });
  check(q.payload?.elements?.length === 1 && q.payload.elements[0].name === 'Save', 'gui_ax_query filters by role + name', q.text);

  // 5b. gui_point: AX first, local OCR fallback, never clicks
  const pt = await callTool('gui_point', { target: 'Save', strategy: 'auto' });
  const ptc = pt.payload?.candidates?.[0];
  check(pt.payload?.found === true && ptc?.source === 'ax' && (ptc?.name ?? '').includes('Save'),
    'gui_point resolves Save via AX tree', pt.text.slice(0, 400));
  if (saveBtn && ptc) {
    const [sx, sy, sw, sh] = saveBtn.rect;
    check(Math.abs(ptc.x - (sx + sw / 2)) <= 2 && Math.abs(ptc.y - (sy + sh / 2)) <= 2,
      'gui_point AX coordinates match element center', JSON.stringify({ ptc, rect: saveBtn.rect }));
  }
  const ptOcr = await callTool('gui_point', { target: 'Save', strategy: 'ocr_only' });
  const ocrC = ptOcr.payload?.candidates?.[0];
  check(ptOcr.payload?.found === true && ocrC?.source === 'ocr',
    'gui_point falls back to local Windows OCR (ocr_only)', ptOcr.text.slice(0, 400));
  check(!!ocrC && ocrC.x > 0 && ocrC.y > 0, 'OCR candidate reports screen coordinates', JSON.stringify(ocrC));
  const ptMiss = await callTool('gui_point', { target: 'zzz-not-a-real-control', strategy: 'ax_only' });
  check(ptMiss.payload?.found === false && Array.isArray(ptMiss.payload?.notes) && ptMiss.payload.notes.length > 0,
    'gui_point reports not found with explanatory notes', ptMiss.text.slice(0, 300));

  // 5c. gui_annotate: overlay hints only (never injects OS input)
  const annRect = saveBtn ? saveBtn.rect : [100, 100, 80, 30];
  const annBox = await callTool('gui_annotate', { op: 'box', draw_id: 'e2e-save', rect: annRect, text: 'Save button', color: '#22c55e' });
  check(annBox.payload?.ok === true && annBox.payload?.outcome?.active_count === 1,
    'gui_annotate draws a box on the overlay state', annBox.text.slice(0, 300));
  const annStep = await callTool('gui_annotate', { op: 'step', draw_id: 'e2e-step', rect: [40, 40, 160, 24], text: '1. Fill name', color: '#f59e0b', keep: true });
  check(annStep.payload?.outcome?.active_count === 2, 'gui_annotate adds a kept step label', annStep.text.slice(0, 300));
  const annArrow = await callTool('gui_annotate', { op: 'arrow', draw_id: 'e2e-step', rect: [50, 50, 120, 24], text: '1. Fill name', color: '#f59e0b', keep: true });
  check(annArrow.payload?.outcome?.active_count === 2, 'gui_annotate replaces same draw_id', annArrow.text.slice(0, 300));
  const annClear = await callTool('gui_annotate', { op: 'clear' });
  check(annClear.payload?.outcome?.active_count === 1 && annClear.payload?.outcome?.affected === 1,
    'gui_annotate clear keeps keep=true items', annClear.text.slice(0, 300));
  const annErase = await callTool('gui_annotate', { op: 'erase', draw_id: 'e2e-step' });
  check(annErase.payload?.outcome?.active_count === 0, 'gui_annotate erase removes kept item', annErase.text.slice(0, 300));
  const annBad = await callTool('gui_annotate', { op: 'box', rect: [1, 2, 3, 4], color: 'red;background:url(x)' });
  check(annBad.raw.isError === true && annBad.payload?.error_code === 'bad_command', 'gui_annotate rejects non-hex colors', annBad.text.slice(0, 200));

  const saveRef = q.payload?.elements?.[0]?.ref_id ?? saveBtn?.ref_id;
  // Refresh AX after query (query starts a new generation).
  const obs2 = await callTool('gui_observe', { include_image: false, include_ax: true });
  const ax2 = obs2.payload?.ax?.elements ?? [];
  const nameRef2 = ax2.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'))?.ref_id;
  const passRef2 = ax2.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Password'))?.ref_id;
  const saveRef2 = ax2.find(e => e.role === 'Button' && e.name === 'Save')?.ref_id;
  check(!!nameRef2 && !!passRef2 && !!saveRef2, 'refs resolved after refresh');

  // 6. password field is blocked (never requires approval, never written)
  const pw = await callTool('gui_act', { lines: [`type #${passRef2} "${sentinel}"`] });
  check(pw.payload?.results?.[0]?.ok === false && pw.payload.results[0].error_code === 'password_field_blocked',
    'password field write is blocked', pw.text);
  check(!pw.text.includes(sentinel), 'blocked password command result does not echo sentinel');

  // 7. background value write (no approval needed) + human-approved button press
  const actPromise = callTool('gui_act', {
    lines: [`type #${nameRef2} "Ada Lovelace"`, `press #${saveRef2}`],
    verify_roi: true,
  });
  const approval = await approveNextPending('allow_once');
  const act = await actPromise;
  check(approval.request?.risk_category === 'numbered_click', 'Save press asked for numbered_click approval', JSON.stringify(approval.request));
  const r0 = act.payload?.results?.[0];
  const r1 = act.payload?.results?.[1];
  check(r0?.ok === true && r0?.via === 'ax-value', 'type #N uses background ax-value', JSON.stringify(r0));
  check(r1?.ok === true && r1?.via === 'ax-invoke', 'press #N uses background ax-invoke', JSON.stringify(r1));
  check(r1?.roi_changed === true, 'post-click ROI detected visible feedback', JSON.stringify(r1));
  check(act.payload?.state?.paused === false, 'session still active after approved action');

  // 8. verify the fixture app actually processed the click (status label updated)
  await sleep(150);
  const after = await callTool('gui_observe', { include_image: false, include_ax: true });
  const axAfter = after.payload?.ax?.elements ?? [];
  const statusEl = axAfter.find(e => (e.name ?? '').includes('Status: Saved'));
  check(!!statusEl && statusEl.name.includes('Ada Lovelace'), 'fixture app updated its status label', JSON.stringify(axAfter.map(e => e.name)));

  // 9. clicking "No effect" aborts remaining lines via ROI verification
  const noEffect = axAfter.find(e => e.role === 'Button' && e.name === 'No effect');
  const nameRef3 = axAfter.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'))?.ref_id;
  if (noEffect) {
    const actNoEffect = callTool('gui_act', {
      lines: [`press #${noEffect.ref_id}`, `type #${nameRef3} "should-not-run"`],
      verify_roi: true,
    });
    const ap2 = await approveNextPending('allow_once');
    const res2 = await actNoEffect;
    const a0 = res2.payload?.results?.[0];
    const a1 = res2.payload?.results?.[1];
    check(ap2.request?.risk_category === 'numbered_click', 'no-effect press asked for approval');
    check(a0?.ok === false && a0?.error_code === 'roi_unchanged_abort' && a0?.roi_changed === false,
      'unchanged ROI is detected', JSON.stringify(a0));
    check(a1?.via === 'skipped' && a1?.error_code === 'roi_unchanged_abort',
      'dependent step is skipped after unchanged ROI', JSON.stringify(a1));
  } else {
    check(false, 'fixture exposes "No effect" button');
  }

  // 10. human cancel aborts batch and nothing executes
  const sendBtn = (after.payload?.ax?.elements ?? []).find(e => e.name === 'Send message');
  if (sendBtn) {
    const actCancel = callTool('gui_act', {
      lines: [`press #${sendBtn.ref_id}`, `type #${nameRef3} "cancelled"`],
      verify_roi: false,
    });
    const ap3 = await approveNextPending('cancel');
    const res3 = await actCancel;
    check(ap3.request?.risk_category === 'send_message', 'Send message maps to send_message risk', JSON.stringify(ap3.request));
    check(res3.payload?.results?.[0]?.error_code === 'approval_canceled', 'cancel returns approval_canceled', JSON.stringify(res3.payload?.results?.[0]));
    check(res3.payload?.results?.[1]?.via === 'skipped', 'cancel skips remaining lines');
  } else {
    check(false, 'fixture exposes "Send message" button');
  }

  // 10b. local parameterized workflows: save/list/run/delete with wait_for/expect assertions
  const preWf = await callTool('gui_observe', { include_image: false, include_ax: true });
  const wfAx = preWf.payload?.ax?.elements ?? [];
  const wfNameRef = wfAx.find(e => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'))?.ref_id;
  check(!!wfNameRef, 'resolved Full name ref for workflow');
  const wfSave = await callTool('gui_workflow', {
    action: 'save', name: 'e2e-fill-name',
    steps: [
      { kind: 'dsl', expr: `type #${wfNameRef} "{{name}}"` },
      { kind: 'expect', expr: 'role=Edit name~="Full name"' },
      { kind: 'wait_for', expr: 'role=Button name~="Save" timeout_ms=1000' },
      { kind: 'sleep_ms', expr: '10' },
    ],
  });
  check(wfSave.payload?.ok === true && wfSave.payload?.workflow?.name === 'e2e-fill-name',
    'gui_workflow save stores workflow', wfSave.text.slice(0, 300));
  const wfList1 = await callTool('gui_workflow', { action: 'list' });
  check((wfList1.payload?.workflows ?? []).some(w => w.name === 'e2e-fill-name'),
    'gui_workflow list returns saved workflow', wfList1.text.slice(0, 300));

  // Injection attempt: quote + `; wait 5000` must stay plain text inside the quoted string.
  const wfInj = await callTool('gui_workflow', {
    action: 'save', name: 'e2e-inject',
    steps: [{ kind: 'dsl', expr: `type #${wfNameRef} "{{v}}"` }],
  });
  check(wfInj.payload?.ok === true, 'saved injection test workflow');
  const injStart = Date.now();
  const wfInjRun = await callTool('gui_workflow', { action: 'run', name: 'e2e-inject', params: { v: 'Bob" ; wait 5000' } });
  const injMs = Date.now() - injStart;
  const injStep = wfInjRun.payload?.steps?.[0];
  check(wfInjRun.payload?.ok === true && injStep?.rendered === `type #${wfNameRef} "Bob\\" ; wait 5000"` && injStep?.command?.via === 'ax-value' && injMs < 3000,
    'workflow param with quote/semicolon is escaped, not executed', `ms=${injMs} ${wfInjRun.text.slice(0, 400)}`);

  // Normal parameterized run.
  const wfRun = await callTool('gui_workflow', { action: 'run', name: 'e2e-fill-name', params: { name: 'Grace "Hopper"' } });
  const wfSteps = wfRun.payload?.steps ?? [];
  check(wfRun.payload?.ok === true && wfSteps.length === 4,
    'gui_workflow runs all steps with params + assertions', wfRun.text.slice(0, 500));
  check(wfSteps[0]?.rendered === `type #${wfNameRef} "Grace \\"Hopper\\""` && wfSteps[0]?.command?.via === 'ax-value',
    'workflow dsl step substituted and ran via ax-value', JSON.stringify(wfSteps[0]));
  check(wfSteps[1]?.ok === true && wfSteps[2]?.ok === true && wfSteps[3]?.ok === true,
    'workflow expect/wait_for/sleep steps succeeded', JSON.stringify(wfSteps.map(s => ({ kind: s.kind, ok: s.ok }))));

  // Failing wait_for stops before dependent steps.
  const wfFailSave = await callTool('gui_workflow', {
    action: 'save', name: 'e2e-timeout',
    steps: [
      { kind: 'wait_for', expr: 'name~="Definitely not present" timeout_ms=120' },
      { kind: 'dsl', expr: `type #${wfNameRef} "must-not-run"` },
    ],
  });
  check(wfFailSave.payload?.ok === true, 'saved timeout workflow');
  const wfFail = await callTool('gui_workflow', { action: 'run', name: 'e2e-timeout' });
  check(wfFail.payload?.ok === false && wfFail.payload?.steps?.length === 1 && wfFail.payload?.steps?.[0]?.error_code === 'assertion_failed' && wfFail.payload?.failed_step === 0,
    'wait_for timeout returns assertion_failed and stops workflow', wfFail.text.slice(0, 500));

  // Missing param fails preparation with zero steps executed.
  const wfMissing = await callTool('gui_workflow', { action: 'run', name: 'e2e-fill-name', params: {} });
  check(wfMissing.payload?.ok === false && (wfMissing.payload?.steps ?? []).length === 0 && (wfMissing.payload?.error ?? '').includes('missing workflow param'),
    'missing workflow param fails before any step runs', wfMissing.text.slice(0, 300));

  // Delete workflows.
  for (const n of ['e2e-fill-name', 'e2e-inject', 'e2e-timeout']) {
    const del = await callTool('gui_workflow', { action: 'delete', name: n });
    check(del.payload?.deleted === true, `gui_workflow delete ${n}`, del.text.slice(0, 200));
  }
  const wfList2 = await callTool('gui_workflow', { action: 'list' });
  check((wfList2.payload?.workflows ?? []).length === 0, 'workflow list empty after deletes', wfList2.text.slice(0, 200));

  // 11. gui_stop pauses the session and releases keys
  const stop = await callTool('gui_stop', {});
  check(stop.payload?.ok === true && stop.payload?.state?.paused === true, 'gui_stop pauses session', stop.text);
  const afterStop = await callTool('gui_act', { lines: ['type #1 "x"'] });
  check(afterStop.payload?.results?.[0]?.error_code === 'kill_switch', 'actions fail closed after stop', afterStop.text);

  // 12. no sentinel leaked into clocks or approval files
  if (existsSync(runsDir)) {
    for (const f of readdirSync(runsDir)) {
      const content = readFileSync(join(runsDir, f), 'utf8');
      check(!content.includes(sentinel), `clock log ${f} contains no sentinel`);
    }
  }
  check(!stderrBuf.includes(sentinel), 'server stderr contains no sentinel');
}

try {
  await main();
} catch (e) {
  failures += 1;
  console.log('FAIL  unhandled error:', e?.message ?? e);
  console.log('--- server stderr ---\n' + stderrBuf);
} finally {
  try { child.stdin.end(); } catch {}
  await sleep(200);
  try { child.kill(); } catch {}
}
console.log(failures === 0 ? '\nALL E2E CHECKS PASSED' : `\n${failures} E2E CHECK(S) FAILED`);
process.exit(failures === 0 ? 0 : 1);
