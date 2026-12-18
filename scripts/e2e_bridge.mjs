// End-to-end test for the Codex daily-driver upgrades:
//   1. `autogui-companion.exe --tray` starts with ZERO WebView2 windows (low-memory tray mode)
//      and auto-publishes loopback MCP discovery info to companion.json (no manual token required).
//   2. `autogui.exe mcp` (stdio, as mounted by Codex CLI) auto-discovers and bridges to the running
//      Companion, triggering the visual JPEG Approval Popup on `gui_act` and updating FixtureApp.
//   3. `autogui replay --json` parses the Six-Clocks JSONL logged during the bridged session.
//   4. `autogui bench` measures real Windows capture, AX enumeration and local OCR latencies.
//
// Usage: node scripts/e2e_bridge.mjs [path-to-autogui-companion.exe] [path-to-autogui.exe]

import { spawn, execFile } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const companionExe = process.argv[2] ?? join(root, 'target', 'debug', 'autogui-companion.exe');
const cliExe = process.argv[3] ?? join(root, 'target', 'debug', 'autogui.exe');

const work = mkdtempSync(join(tmpdir(), 'autogui-bridge-e2e-'));
const companionFile = join(work, 'companion.json');
const runsDir = join(work, 'runs');
const logPath = join(work, 'companion.log');
const fixtureTitle = 'AutoGUI Bridge Fixture';
const sentinel = 'SENTINEL-BRIDGE-88';
const cdpPort = 9249;
const CDP = `http://127.0.0.1:${cdpPort}`;

let failures = 0;
function check(cond, label, detail = '') {
  if (cond) console.log(`PASS  ${label}`);
  else { failures += 1; console.log(`FAIL  ${label}${detail ? ' :: ' + detail : ''}`); }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function runCli(args, timeout = 30000) {
  return new Promise((res) => {
    execFile(cliExe, args, { timeout }, (err, stdout, stderr) => {
      res({ code: err ? (err.code ?? 1) : 0, stdout: String(stdout), stderr: String(stderr) });
    });
  });
}

async function listCdpPages() {
  try {
    const r = await fetch(`${CDP}/json/list`);
    if (!r.ok) return [];
    const list = await r.json();
    return list.filter((p) => p.type === 'page');
  } catch {
    return [];
  }
}

async function waitForCdpPage(match, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const hit = (await listCdpPages()).find((p) => p.url && p.url.includes(match));
    if (hit) return hit;
    await sleep(100);
  }
  return null;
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
    if (msg.result?.exceptionDetails) throw new Error(JSON.stringify(msg.result.exceptionDetails));
    return msg.result?.result?.value;
  } finally {
    try { ws.close(); } catch {}
  }
}

const fixture = spawn(cliExe, ['fixture-app', '--title', fixtureTitle, '--sentinel', sentinel], {
  stdio: ['ignore', 'pipe', 'pipe'],
});
await sleep(900);

// Start Companion in low-memory --tray mode (no AUTOGUI_MCP_TOKEN — auto-generated!).
const companion = spawn(companionExe, ['--tray'], {
  env: {
    ...process.env,
    AUTOGUI_COMPANION_FILE: companionFile,
    AUTOGUI_RUNS_DIR: runsDir,
    AUTOGUI_COMPANION_LOG: logPath,
    AUTOGUI_APPROVAL_TIMEOUT_MS: '6000',
    AUTOGUI_DEBUG_PORT: String(cdpPort),
  },
  stdio: ['ignore', 'pipe', 'pipe'],
});

let stdioBridge = null;
let bridgeStderr = '';

try {
  // 1. Companion writes discovery file and keeps 0 WebView2 pages open in --tray mode.
  let discovered = null;
  for (let i = 0; i < 40; i++) {
    if (existsSync(companionFile)) {
      try { discovered = JSON.parse(readFileSync(companionFile, 'utf8')); break; } catch {}
    }
    await sleep(150);
  }
  check(!!discovered && typeof discovered.addr === 'string' && discovered.token?.length === 64,
    'companion auto-publishes loopback endpoint + 64-char token to companion.json', JSON.stringify(discovered));
  await sleep(500);
  const idlePages = await listCdpPages();
  check(idlePages.length === 0, 'companion --tray starts with ZERO WebView2 windows open', JSON.stringify(idlePages));

  // 2. Spawn `autogui mcp` over stdio (exact Codex CLI transport) and verify automatic bridge!
  stdioBridge = spawn(cliExe, [
    'mcp', '--mode', 'background', '--private', fixtureTitle, '--companion-file', companionFile,
  ], { stdio: ['pipe', 'pipe', 'pipe'] });
  stdioBridge.stderr.on('data', (d) => { bridgeStderr += d.toString(); });

  const pending = new Map();
  let nextId = 1;
  let buf = '';
  stdioBridge.stdout.on('data', (chunk) => {
    buf += chunk.toString('utf8');
    let idx;
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx).trim();
      buf = buf.slice(idx + 1);
      if (!line) continue;
      const msg = JSON.parse(line);
      if (msg.id !== undefined && pending.has(msg.id)) {
        const { res, rej } = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) rej(new Error(JSON.stringify(msg.error))); else res(msg.result);
      }
    }
  });
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++;
    const timer = setTimeout(() => { pending.delete(id); rej(new Error(`timeout: ${method}`)); }, 25000);
    pending.set(id, {
      res: (v) => { clearTimeout(timer); res(v); },
      rej: (e) => { clearTimeout(timer); rej(e); },
    });
    stdioBridge.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  });
  const callTool = async (name, args = {}) => {
    const result = await rpc('tools/call', { name, arguments: args });
    const text = result.content?.find((c) => c.type === 'text')?.text ?? '';
    return { isError: !!result.isError, text, payload: JSON.parse(text) };
  };

  const init = await rpc('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'codex-stdio-bridge', version: '1.0' },
  });
  check(init.serverInfo?.name === 'autogui', 'stdio MCP initialize bridged to companion', JSON.stringify(init));
  check(bridgeStderr.includes('bridged stdio MCP -> running companion'),
    'autogui mcp logs bridge attachment on stderr', bridgeStderr.trim());

  const obs = await callTool('gui_observe', { include_image: false, include_ax: true });
  const ax = obs.payload?.ax?.elements ?? [];
  const nameEdit = ax.find((e) => e.role === 'Edit' && (e.name ?? '').startsWith('Full name'));
  const saveBtn = ax.find((e) => e.role === 'Button' && e.name === 'Save');
  check(!!nameEdit && !!saveBtn, 'bridged gui_observe resolves fixture AX controls');

  // 3. Bridged stdio gui_act pops up the Companion's visual JPEG Approval Popup!
  const actPromise = callTool('gui_act', {
    lines: [`type #${nameEdit.ref_id} "Bridged From Codex"`, `press #${saveBtn.ref_id}`],
    verify_roi: true,
  });
  const appr = await waitForCdpPage('approval.html', 8000);
  check(!!appr, 'stdio gui_act triggers Companion visual approval popup');
  if (appr) {
    let previewW = 0;
    for (let i = 0; i < 30; i++) {
      try {
        previewW = await cdpEval(appr.webSocketDebuggerUrl, `document.getElementById('preview')?.naturalWidth || 0`);
        if (previewW > 0) break;
      } catch {}
      await sleep(100);
    }
    check(previewW > 0, 'approval popup rendered JPEG preview for bridged stdio call', `previewW=${previewW}`);
    await sleep(150);
    await cdpEval(appr.webSocketDebuggerUrl, `document.getElementById('allow')?.click()`);
  }
  const act = await actPromise;
  const r0 = act.payload?.results?.[0];
  const r1 = act.payload?.results?.[1];
  check(r0?.ok === true && r0?.via === 'ax-value', 'bridged type #N ran via ax-value', JSON.stringify(r0));
  check(r1?.ok === true && r1?.via === 'ax-invoke' && r1?.roi_changed === true,
    'bridged press #N approved via popup and verified via ROI', JSON.stringify(r1));

  await sleep(150);
  const after = await callTool('gui_observe', { include_image: false, include_ax: true });
  const status = (after.payload?.ax?.elements ?? []).find((e) => (e.name ?? '').includes('Bridged From Codex'));
  check(!!status, 'FixtureApp updated status label through stdio -> Companion bridge', JSON.stringify(status));

  // 4. `autogui replay --json` parses the Six-Clocks JSONL recorded by the Companion!
  const replay = await runCli(['replay', runsDir, '--json']);
  check(replay.code === 0, 'autogui replay --json exits 0', replay.stderr);
  const replayJson = JSON.parse(replay.stdout);
  check(replayJson.summary?.total_records >= 2 && replayJson.summary?.approval_wait?.count >= 1,
    'autogui replay aggregates six-clocks & approval wait P50/P95', replay.stdout.slice(0, 400));

  // 5. `autogui bench` measures real Windows capture, AX and OCR latencies!
  const bench = await runCli(['bench', '--private', fixtureTitle, '--runs', '2']);
  check(bench.code === 0, 'autogui bench exits 0', bench.stderr);
  const benchJson = JSON.parse(bench.stdout);
  check(benchJson.ok === true && benchJson.capture_jpeg_warm?.p50_ms > 0 && benchJson.enumerate_ax?.p50_ms > 0 && benchJson.ocr_local?.p50_ms > 0,
    'autogui bench reports warm capture, AX and local OCR P50/P95 latencies', bench.stdout.slice(0, 500));
} catch (e) {
  failures += 1;
  console.error('FAIL  unhandled error:', e?.message ?? e);
  console.error('--- bridge stderr ---\n' + bridgeStderr);
  if (existsSync(logPath)) console.error('--- companion log ---\n' + readFileSync(logPath, 'utf8'));
} finally {
  try { stdioBridge?.kill(); } catch {}
  try { companion.kill(); } catch {}
  try { fixture.kill(); } catch {}
  await sleep(300);
  try { rmSync(work, { recursive: true, force: true }); } catch {}
}

console.log(failures === 0 ? '\nALL BRIDGE & OBSERVABILITY E2E CHECKS PASSED' : `\n${failures} CHECK(S) FAILED`);
process.exit(failures === 0 ? 0 : 1);
