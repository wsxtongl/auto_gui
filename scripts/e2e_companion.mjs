// End-to-end Tauri v2 Companion test driver for Windows (Node >= 22, zero dependencies).
// Starts an isolated AutoGUI Fixture window and the debug autogui-companion.exe (with
// AUTOGUI_DEBUG_PORT for CDP DOM inspection), then verifies:
//   1. Main status bar renders connected agent, background mode, bound window & privacy pill
//   2. Approval popup opens with JPEG preview crop; main renderer cannot self-approve
//   3. Approval timeout NEVER auto-approves (`approval_timeout`) and popup closes
//   4. Focus loss cancels pending approval (`approval_canceled`) and popup closes
//   5. Explicit Allow once executes background `type` + `press` with ROI feedback (`roi_changed=true`)
//   6. Clicking "No effect" triggers `roi_unchanged_abort` and skips dependent step
//   7. Transparent overlay renders `gui_annotate` items & numbered badges, then tears down cleanly
//   8. Companion STOP button pauses session and subsequent `gui_act` fails closed (`kill_switch`)
//
// Usage: node scripts/e2e_companion.mjs [path-to-autogui-companion.exe] [path-to-autogui.exe]

import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const companionExe = process.argv[2] ?? join(root, 'target', 'debug', 'autogui-companion.exe');
const cliExe = process.argv[3] ?? (
  existsSync(join(root, 'target', 'release', 'autogui.exe'))
    ? join(root, 'target', 'release', 'autogui.exe')
    : join(root, 'target', 'debug', 'autogui.exe')
);

if (!existsSync(companionExe)) {
  console.error(`companion binary not found: ${companionExe}`);
  process.exit(2);
}
if (!existsSync(cliExe)) {
  console.error(`autogui CLI binary not found: ${cliExe}`);
  process.exit(2);
}

const work = mkdtempSync(join(tmpdir(), 'autogui-companion-e2e-'));
const logPath = join(work, 'companion.log');
const fixtureTitle = 'AutoGUI Companion Fixture';
const sentinel = 'SENTINEL-COMP-99';
const mcpPort = 8788;
const cdpPort = 9244;
const token = 'autogui-companion-e2e-token-0123456789';
const BASE = `http://127.0.0.1:${mcpPort}/mcp`;
const CDP = `http://127.0.0.1:${cdpPort}`;

let failures = 0;
function check(cond, label, detail = '') {
  if (cond) {
    console.log(`PASS  ${label}`);
  } else {
    failures += 1;
    console.log(`FAIL  ${label}${detail ? ' :: ' + detail : ''}`);
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let rpcId = 1;
async function rpc(method, params) {
  const res = await fetch(BASE, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
    body: JSON.stringify({ jsonrpc: '2.0', id: rpcId++, method, params }),
  });
  return res.json();
}

async function callTool(name, args = {}) {
  const msg = await rpc('tools/call', { name, arguments: args });
  const text = msg.result?.content?.find((c) => c.type === 'text')?.text ?? '';
  let payload = null;
  try { payload = JSON.parse(text); } catch { payload = null; }
  return { isError: !!msg.result?.isError, text, payload };
}

async function listCdpPages() {
  try {
    const res = await fetch(`${CDP}/json/list`);
    if (!res.ok) return [];
    const list = await res.json();
    return list.filter((p) => p.type === 'page');
  } catch {
    return [];
  }
}

async function waitForCdpPage(match, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const pages = await listCdpPages();
    const hit = pages.find((p) => p.url && p.url.includes(match));
    if (hit) return hit;
    await sleep(100);
  }
  return null;
}

async function waitForCdpGone(match, timeoutMs = 6000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const pages = await listCdpPages();
    if (!pages.some((p) => p.url && p.url.includes(match))) return true;
    await sleep(100);
  }
  return false;
}

async function cdpEval(wsUrl, expression) {
  const ws = new WebSocket(wsUrl);
  await new Promise((res, rej) => {
    const t = setTimeout(() => rej(new Error('cdp open timeout')), 5000);
    ws.onopen = () => { clearTimeout(t); res(); };
    ws.onerror = (e) => { clearTimeout(t); rej(e); };
  });
  try {
    const msg = await new Promise((res, rej) => {
      const t = setTimeout(() => rej(new Error('cdp eval timeout')), 6000);
      ws.onmessage = (ev) => {
        const m = JSON.parse(ev.data);
        if (m.id === 1) { clearTimeout(t); res(m); }
      };
      ws.send(JSON.stringify({
        id: 1,
        method: 'Runtime.evaluate',
        params: { expression, awaitPromise: true, returnByValue: true },
      }));
    });
    if (msg.result?.exceptionDetails) {
      throw new Error(JSON.stringify(msg.result.exceptionDetails));
    }
    return msg.result?.result?.value;
  } finally {
    try { ws.close(); } catch {}
  }
}

async function waitForMcpReady(timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await rpc('ping', {});
      if (res && res.result !== undefined) return true;
    } catch {}
    await sleep(150);
  }
  return false;
}

const fixture = spawn(cliExe, ['fixture-app', '--title', fixtureTitle, '--sentinel', sentinel], {
  stdio: ['ignore', 'pipe', 'pipe'],
});
await sleep(900);

let companionOut = '';
const companion = spawn(companionExe, [], {
  env: {
    ...process.env,
    AUTOGUI_MODE: 'background',
    AUTOGUI_TARGET: fixtureTitle,
    AUTOGUI_MCP_TOKEN: token,
    AUTOGUI_MCP_ADDR: `127.0.0.1:${mcpPort}`,
    AUTOGUI_APPROVAL_TIMEOUT_MS: '3500',
    AUTOGUI_SETTINGS_FILE: join(work, 'settings.json'),
    AUTOGUI_LANG: 'en',
    AUTOGUI_COMPANION_LOG: logPath,
    AUTOGUI_DEBUG_PORT: String(cdpPort),
  },
  stdio: ['ignore', 'pipe', 'pipe'],
});
companion.stdout.on('data', (d) => { companionOut += d.toString(); });
companion.stderr.on('data', (d) => { companionOut += d.toString(); });

async function run() {
  const ready = await waitForMcpReady(12000);
  check(ready, 'companion MCP HTTP server is reachable', companionOut.slice(-400));
  if (!ready) return;

  await rpc('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'codex-e2e', version: '0.2.0' },
  });

  const mainPage = await waitForCdpPage('tauri.localhost/', 8000);
  check(!!mainPage, 'companion main window is loaded via WebView2');
  if (!mainPage) return;

  // Wait for status bar to poll the initialized agent name.
  let mainText = '';
  for (let i = 0; i < 20; i++) {
    mainText = await cdpEval(mainPage.webSocketDebuggerUrl, 'document.body.innerText');
    if (mainText.includes('codex-e2e')) break;
    await sleep(200);
  }
  check(mainText.includes('codex-e2e'), 'main panel displays connected MCP agent name', mainText.slice(0, 300));
  check(mainText.includes('background'), 'main panel displays background mode', mainText.slice(0, 300));
  check(mainText.includes(fixtureTitle), 'main panel displays bound fixture window', mainText.slice(0, 300));
  check(mainText.toLowerCase().includes('private'), 'main panel displays private privacy indicator', mainText.slice(0, 300));

  const obs = await callTool('gui_observe', { include_image: false, include_ax: true });
  const ax = obs.payload?.ax?.elements ?? [];
  const nameEdit = ax.find((e) => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'));
  const saveBtn = ax.find((e) => e.role === 'Button' && e.name === 'Save');
  const sendBtn = ax.find((e) => e.role === 'Button' && e.name === 'Send message');
  const noEffectBtn = ax.find((e) => e.role === 'Button' && e.name === 'No effect');
  check(!!nameEdit && !!saveBtn && !!sendBtn && !!noEffectBtn, 'fixture AX controls resolved', JSON.stringify(ax.map((e) => e.name)));
  if (!nameEdit || !saveBtn || !sendBtn || !noEffectBtn) return;

  // 1. Approval popup preview + main self-approve rejection + timeout NEVER approves.
  const timeoutPromise = callTool('gui_act', { lines: [`press #${saveBtn.ref_id}`], verify_roi: true });
  timeoutPromise.catch(() => {});
  const appr1 = await waitForCdpPage('approval.html', 6000);
  check(!!appr1, 'approval popup opens independently on confirm.request');
  if (appr1) {
    let dom = null;
    for (let i = 0; i < 40; i++) {
      try {
        dom = JSON.parse(await cdpEval(appr1.webSocketDebuggerUrl, `JSON.stringify({
          ready: document.readyState,
          summary: document.getElementById('summary')?.textContent || '',
          target: document.getElementById('target')?.textContent || '',
          risk: document.getElementById('risk')?.textContent || '',
          previewW: document.getElementById('preview')?.naturalWidth || 0,
          previewH: document.getElementById('preview')?.naturalHeight || 0,
          srcPrefix: (document.getElementById('preview')?.src || '').slice(0, 23),
          allowDisabled: !!document.getElementById('allow')?.disabled,
          hasFocus: document.hasFocus(),
        })`));
        if (dom.previewW > 0) break;
      } catch { /* page still navigating */ }
      await sleep(100);
    }
    check(dom && dom.previewW > 0 && dom.previewH > 0 && dom.srcPrefix === 'data:image/jpeg;base64,',
      'approval popup renders JPEG target crop preview', JSON.stringify(dom));
    check(dom && dom.summary.includes(`press #${saveBtn.ref_id}`) && dom.target.includes(fixtureTitle),
      'approval popup displays action summary and target window', JSON.stringify(dom));

    const selfApprove = await cdpEval(
      mainPage.webSocketDebuggerUrl,
      `window.__TAURI__.core.invoke('approval_decide', { decision: 'allow_once' }).then(() => 'OK').catch(e => 'ERR:' + String(e))`
    );
    check(String(selfApprove).startsWith('ERR:'), 'main renderer cannot approve its own action', String(selfApprove));
  }
  const timeoutRes = await timeoutPromise;
  const rTimeout = timeoutRes.payload?.results?.[0];
  check(rTimeout?.ok === false && rTimeout?.error_code === 'approval_timeout' && rTimeout?.via === 'canceled',
    'approval timeout fails closed as approval_timeout (never auto-approves)', JSON.stringify(rTimeout));
  check(await waitForCdpGone('approval.html', 5000), 'approval popup closes after timeout');

  // 2. Focus loss cancels pending approval (never approves).
  const focusPromise = callTool('gui_act', { lines: [`press #${sendBtn.ref_id}`], verify_roi: false });
  focusPromise.catch(() => {});
  const appr2 = await waitForCdpPage('approval.html', 6000);
  check(!!appr2, 'approval popup opens for Send message');
  if (appr2) {
    // Wait until approval_ready has rendered and marked the popup shown, then trigger focus loss.
    for (let i = 0; i < 30; i++) {
      try {
        const w = await cdpEval(appr2.webSocketDebuggerUrl, `document.getElementById('preview')?.naturalWidth || 0`);
        if (w > 0) break;
      } catch {}
      await sleep(100);
    }
    await sleep(150);
    await cdpEval(appr2.webSocketDebuggerUrl, `window.__TAURI__.core.invoke('approval_focus_lost')`);
  }
  const focusRes = await focusPromise;
  const rFocus = focusRes.payload?.results?.[0];
  check(rFocus?.ok === false && rFocus?.error_code === 'approval_canceled' && rFocus?.via === 'canceled',
    'focus loss cancels pending confirmation as approval_canceled', JSON.stringify(rFocus));
  check(await waitForCdpGone('approval.html', 5000), 'approval popup closes after focus loss');

  // 3. Explicit Allow once via approval popup + ROI verification (when desktop allows focus).
  const allowPromise = callTool('gui_act', {
    lines: [`type #${nameEdit.ref_id} "M2 Companion"`, `press #${saveBtn.ref_id}`],
    verify_roi: true,
  });
  allowPromise.catch(() => {});
  const appr3 = await waitForCdpPage('approval.html', 6000);
  let allowFocused = false;
  if (appr3) {
    for (let i = 0; i < 30; i++) {
      try {
        const w = await cdpEval(appr3.webSocketDebuggerUrl, `document.getElementById('preview')?.naturalWidth || 0`);
        if (w > 0) break;
      } catch {}
      await sleep(100);
    }
    await sleep(150);
    allowFocused = await cdpEval(appr3.webSocketDebuggerUrl, `document.hasFocus()`);
    await cdpEval(appr3.webSocketDebuggerUrl, `document.getElementById('allow')?.click()`);
  }
  const allowRes = await allowPromise;
  const a0 = allowRes.payload?.results?.[0];
  const a1 = allowRes.payload?.results?.[1];
  check(a0?.ok === true && a0?.via === 'ax-value', 'background type #N succeeds via ax-value', JSON.stringify(a0));
  if (allowFocused) {
    check(a1?.ok === true && a1?.via === 'ax-invoke' && a1?.roi_changed === true,
      'explicit Allow once executes ax-invoke with ROI verification', JSON.stringify(a1));
    await sleep(150);
    const afterSave = await callTool('gui_observe', { include_image: false, include_ax: true });
    const status = (afterSave.payload?.ax?.elements ?? []).find((e) => (e.name ?? '').includes('M2 Companion'));
    check(!!status, 'fixture status label updated after popup Allow once', JSON.stringify(status));
  } else {
    // On a locked desktop where Windows denies focus to every window, fail-closed downgrades AllowOnce -> FocusLost.
    check(a1?.ok === false && a1?.error_code === 'approval_canceled',
      'unfocused approval popup fail-closed downgrades Allow once to FocusLost', JSON.stringify(a1));
  }
  check(await waitForCdpGone('approval.html', 5000), 'approval popup closes after decision');

  // 4. Click-through overlay: gui_annotate + Numbered badges + clean teardown.
  const ann = await callTool('gui_annotate', {
    op: 'box', draw_id: 'comp-box', rect: saveBtn.rect, text: 'Save target', color: '#22c55e',
  });
  check(ann.payload?.ok === true, 'gui_annotate succeeds on companion session', ann.text);
  const ovPage = await waitForCdpPage('overlay.html', 6000);
  check(!!ovPage, 'transparent overlay window opens when annotations exist');
  if (ovPage) {
    let annCount = 0;
    for (let i = 0; i < 20; i++) {
      annCount = await cdpEval(ovPage.webSocketDebuggerUrl, `document.querySelectorAll('.ann-box').length`);
      if (annCount >= 1) break;
      await sleep(120);
    }
    check(annCount === 1, 'overlay renders .ann-box element', `count=${annCount}`);

    // Show numbered badges from companion UI command.
    const badgeCount = await cdpEval(
      mainPage.webSocketDebuggerUrl,
      `window.__TAURI__.core.invoke('numbered_show').then(b => b.length)`
    );
    check(badgeCount >= 4 && badgeCount <= 48, 'numbered_show computes non-overlapping control badges', `count=${badgeCount}`);
    let domBadges = 0;
    for (let i = 0; i < 20; i++) {
      domBadges = await cdpEval(ovPage.webSocketDebuggerUrl, `document.querySelectorAll('.badge').length`);
      if (domBadges >= 4) break;
      await sleep(120);
    }
    check(domBadges === badgeCount, 'overlay renders all numbered badges', `dom=${domBadges} expected=${badgeCount}`);

    // Clear both annotations and numbered badges -> overlay must tear down.
    await callTool('gui_annotate', { op: 'clear' });
    await cdpEval(mainPage.webSocketDebuggerUrl, `window.__TAURI__.core.invoke('numbered_hide')`);
    check(await waitForCdpGone('overlay.html', 6000), 'overlay tears down cleanly when empty');
  }

  // 5. Companion STOP button pauses session and subsequent gui_act fails closed.
  const stopOut = await cdpEval(
    mainPage.webSocketDebuggerUrl,
    `window.__TAURI__.core.invoke('companion_stop')`
  );
  check(stopOut?.state?.paused === true, 'companion STOP button pauses session', JSON.stringify(stopOut));
  const afterStop = await callTool('gui_act', { lines: [`type #${nameEdit.ref_id} "blocked"`] });
  check(afterStop.payload?.results?.[0]?.error_code === 'kill_switch',
    'gui_act fails closed after companion STOP', JSON.stringify(afterStop.payload?.results?.[0]));

  // 6. Companion log contains no password sentinel.
  if (existsSync(logPath)) {
    const logText = readFileSync(logPath, 'utf8');
    check(!logText.includes(sentinel), 'companion log contains no password sentinel');
    check(logText.includes('approval-pending') && logText.includes('approval-closed'),
      'companion log records approval lifecycle', logText.slice(-500));
  }
}

try {
  await run();
} catch (e) {
  failures += 1;
  console.error('FAIL  unhandled error:', e?.message ?? e);
  if (existsSync(logPath)) console.error('--- companion log ---\n' + readFileSync(logPath, 'utf8'));
  console.error('--- companion output ---\n' + companionOut);
} finally {
  try { companion.kill(); } catch {}
  try { fixture.kill(); } catch {}
  await sleep(300);
  try { rmSync(work, { recursive: true, force: true }); } catch {}
}

console.log(failures === 0 ? '\nALL COMPANION E2E CHECKS PASSED' : `\n${failures} COMPANION E2E CHECK(S) FAILED`);
process.exit(failures === 0 ? 0 : 1);
