// Real Codex CLI integration test: Codex mounts `autogui mcp` as an MCP server, drives the
// AutoGUI Fixture window, and a local "human" approves the high-risk button press via the
// approval console CLI. Requires a logged-in codex CLI and a running fixture app:
//   autogui fixture-app --title "AutoGUI Fixture" --sentinel "SENTINEL-PW-42"
// Usage: node scripts/e2e_codex.mjs [path-to-autogui.exe] [fixture-title]

import { spawn, execFile } from 'node:child_process';
import { mkdtempSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const releaseExe = join(root, 'target', 'release', 'autogui.exe');
const debugExe = join(root, 'target', 'debug', 'autogui.exe');
const exe = resolve(process.argv[2] ?? (existsSync(releaseExe) ? releaseExe : debugExe)).replaceAll('\\', '/');
const fixtureTitle = process.argv[3] ?? 'AutoGUI Fixture';
const codexJs = join(process.env.APPDATA ?? '', 'npm', 'node_modules', '@openai', 'codex', 'bin', 'codex.js');

if (!existsSync(codexJs)) {
  console.error(`codex CLI not found at ${codexJs}`);
  process.exit(2);
}

const work = mkdtempSync(join(tmpdir(), 'autogui-codex-e2e-')).replaceAll('\\', '/');
const approvalFile = `${work}/approval.json`;
const runsDir = `${work}/runs`;
const lastFile = `${work}/last.txt`;

function runCli(args) {
  return new Promise((resolveRun) => {
    execFile(exe, args, { timeout: 8000 }, (err, stdout, stderr) => {
      resolveRun({ code: err ? (err.code ?? 1) : 0, stdout: String(stdout), stderr: String(stderr) });
    });
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let approvals = [];
let stopApprover = false;
const approverLoop = (async () => {
  while (!stopApprover) {
    const res = await runCli(['pending', '--approval-file', approvalFile]);
    if (res.code === 0) {
      try {
        const pending = JSON.parse(res.stdout).pending ?? [];
        for (const p of pending) {
          const ap = await runCli(['approve', p.confirm_id, '--decision', 'allow_once', '--approval-file', approvalFile]);
          if (ap.code === 0) {
            approvals.push({ confirm_id: p.confirm_id, risk_category: p.risk_category, summary: p.summary });
            console.log(`[human] approved ${p.confirm_id} [${p.risk_category}] ${p.summary}`);
          }
        }
      } catch { /* console not ready yet */ }
    }
    await sleep(150);
  }
})();

const prompt = `You are verifying the autogui MCP server. Use ONLY the autogui MCP tools (names starting with gui_), no shell or other tools.
Steps:
1. Call gui_list_windows and confirm a window titled "${fixtureTitle}" exists.
2. Call gui_bind_session with {"mode":"background","capture_scope":"private","target_app":"${fixtureTitle}"}.
3. Call gui_observe with {"include_image":false,"include_ax":true}. Find the Edit control whose name starts with "Full name" (record its ref_id) and the Button named "Save" (record its ref_id).
4. Call gui_act with verify_roi=true and lines ["type #<FullNameRef> \\"Codex Was Here\\"", "press #<SaveRef>"] using the ref_ids you found. The press requires human approval, so the tool call may wait; just wait for its result.
5. In your final answer report: the Save button ref_id, and for each of the two gui_act results whether ok is true and the values of via, error_code and roi_changed. Then stop.`;

const codexArgs = [
  codexJs, 'exec', '--skip-git-repo-check', '--dangerously-bypass-approvals-and-sandbox',
  '-C', work, '-o', lastFile,
  '-c', `mcp_servers.autogui.command="${exe}"`,
  '-c', `mcp_servers.autogui.args=["mcp","--mode","background","--private","${fixtureTitle}","--approval-file","${approvalFile}","--runs-dir","${runsDir}"]`,
  prompt,
];

const codex = spawn(process.execPath, codexArgs, { stdio: ['ignore', 'pipe', 'pipe'] });
let stdout = '';
let stderr = '';
codex.stdout.on('data', (d) => { stdout += d.toString(); });
codex.stderr.on('data', (d) => { stderr += d.toString(); });

const exitCode = await new Promise((resolveExit) => {
  const timer = setTimeout(() => { codex.kill(); resolveExit(-1); }, 180000);
  codex.on('exit', (code) => { clearTimeout(timer); resolveExit(code ?? -1); });
});
stopApprover = true;
await approverLoop;

console.log(`--- codex exit code: ${exitCode} ---`);
const last = existsSync(lastFile) ? (await import('node:fs')).readFileSync(lastFile, 'utf8') : '';
console.log('--- codex final message ---');
console.log(last.trim());

// External verification: a fresh session observes the fixture's status label.
async function observeStatus() {
  const child = spawn(exe, ['mcp', '--mode', 'background', '--private', fixtureTitle, '--no-approval'], { stdio: ['pipe', 'pipe', 'pipe'] });
  let buf = '';
  const lines = [];
  const waiters = new Map();
  child.stdout.on('data', (d) => {
    buf += d.toString();
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i).trim();
      buf = buf.slice(i + 1);
      if (!line) continue;
      const msg = JSON.parse(line);
      if (waiters.has(msg.id)) { waiters.get(msg.id)(msg); waiters.delete(msg.id); }
      lines.push(msg);
    }
  });
  let nextId = 1;
  const rpc = (method, params) => new Promise((res) => {
    const id = nextId++;
    waiters.set(id, res);
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  });
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'verify', version: '1' } });
  const resp = await rpc('tools/call', { name: 'gui_observe', arguments: { include_image: false, include_ax: true } });
  child.stdin.end();
  child.kill();
  const payload = JSON.parse(resp.result.content[0].text);
  return (payload.ax?.elements ?? []).map((e) => e.name ?? '').find((n) => n.startsWith('Status: Saved'));
}

const status = await observeStatus();
console.log('--- fixture status label externally observed:', JSON.stringify(status));

let failures = 0;
const check = (cond, label, detail = '') => {
  console.log(`${cond ? 'PASS' : 'FAIL'}  ${label}${cond ? '' : ' :: ' + detail}`);
  if (!cond) failures += 1;
};
check(exitCode === 0, 'codex exec completed successfully', stderr.slice(-500));
check(approvals.length === 1 && approvals[0].risk_category === 'numbered_click', 'exactly one human approval was requested for the element press', JSON.stringify(approvals));
check(last.includes('ax-value') && last.includes('ax-invoke'), "codex's report includes ax-value and ax-invoke", last);
check(!!status && status.includes('Codex Was Here'), 'fixture UI shows the text typed by Codex (via approved Save press)', String(status));
if (existsSync(runsDir)) {
  const files = (await import('node:fs')).readdirSync(runsDir);
  for (const f of files) {
    const content = (await import('node:fs')).readFileSync(join(runsDir, f), 'utf8');
    check(content.includes('c1') && content.includes('c2'), `clock log ${f} recorded both commands`);
  }
}
console.log(failures === 0 ? '\nCODEX E2E PASSED' : `\n${failures} CODEX E2E CHECK(S) FAILED`);
process.exit(failures === 0 ? 0 : 1);
