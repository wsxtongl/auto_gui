// End-to-end test for `autogui run` (M3 Part 1: autogui-brain streaming planner + decider).
// Starts a real AutoGUI Fixture window and a local loopback OpenAI-compatible SSE mock server,
// then verifies:
//   1. `autogui doctor` reports provider env status (names & booleans only, never values)
//   2. `autogui run --provider fake:demo --mode dry-run` succeeds offline with zero API keys
//   3. `autogui run --provider openai:mock-stream --base-url http://127.0.0.1:<port> --mode background`
//      receives real JPEG + AX table, streams lines incrementally, executes `type #N` + human-approved
//      `press #M` via background UIA with `roi_changed=true`, and updates FixtureApp's status label.
//
// Usage: node scripts/e2e_brain.mjs [path-to-autogui.exe]

import { spawn, execFile } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const exe = process.argv[2] ?? (
  existsSync(join(root, 'target', 'debug', 'autogui.exe'))
    ? join(root, 'target', 'debug', 'autogui.exe')
    : join(root, 'target', 'release', 'autogui.exe')
);

const work = mkdtempSync(join(tmpdir(), 'autogui-brain-e2e-'));
const approvalFile = join(work, 'approval.json');
const runsDir = join(work, 'runs');
const fixtureTitle = 'AutoGUI Brain Fixture';
const sentinel = 'SENTINEL-BRAIN-77';

let failures = 0;
function check(cond, label, detail = '') {
  if (cond) console.log(`PASS  ${label}`);
  else { failures += 1; console.log(`FAIL  ${label}${detail ? ' :: ' + detail : ''}`); }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function runCli(args, envExtra = {}, timeout = 30000) {
  return new Promise((res) => {
    execFile(exe, args, { timeout, env: { ...process.env, ...envExtra } }, (err, stdout, stderr) => {
      res({ code: err ? (err.code ?? 1) : 0, stdout: String(stdout), stderr: String(stderr) });
    });
  });
}

// Local loopback SSE mock server that parses the live AX prompt and streams DSL lines.
let capturedReq = null;
const server = createServer((req, res) => {
  let body = '';
  req.on('data', (c) => { body += c.toString('utf8'); });
  req.on('end', async () => {
    capturedReq = { url: req.url, headers: req.headers, body: JSON.parse(body) };
    const userMsg = capturedReq.body.messages?.find((m) => m.role === 'user')?.content;
    const textPart = Array.isArray(userMsg)
      ? (userMsg.find((p) => p.type === 'text')?.text ?? '')
      : String(userMsg ?? '');
    const nameMatch = textPart.match(/#(\d+)\s+Edit\s+"Full name[^"]*"/);
    const saveMatch = textPart.match(/#(\d+)\s+Button\s+"Save"/);
    const nameRef = nameMatch ? nameMatch[1] : '2';
    const saveRef = saveMatch ? saveMatch[1] : '5';

    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache', Connection: 'close' });
    const sendDelta = (content) => {
      res.write(`data: ${JSON.stringify({ choices: [{ delta: { content } }] })}\n\n`);
    };
    sendDelta(`note "streaming from mock SSE"\n`);
    sendDelta(`type #${nameRef} "Brain `);
    await sleep(40);
    sendDelta(`Streamed"\n`);
    await sleep(40);
    sendDelta(`press #${saveRef}\n`);
    sendDelta(`done "Saved Brain Streamed"\n`);
    res.write('data: [DONE]\n\n');
    res.end();
  });
});

await new Promise((r) => server.listen(0, '127.0.0.1', r));
const port = server.address().port;

const fixture = spawn(exe, ['fixture-app', '--title', fixtureTitle, '--sentinel', sentinel], {
  stdio: ['ignore', 'pipe', 'pipe'],
});
await sleep(900);

try {
  // 1. autogui doctor reports provider env status without leaking key values
  const fakeKey = 'sk-doctor-never-leak-9999';
  const doc = await runCli(['doctor'], { OPENAI_API_KEY: fakeKey });
  check(doc.code === 0, 'autogui doctor exits 0', doc.stderr);
  const docJson = JSON.parse(doc.stdout);
  check(docJson.providers?.openai?.configured === true, 'doctor reports openai env configured', doc.stdout.slice(0, 400));
  check(!doc.stdout.includes(fakeKey), 'doctor output never leaks API key value');

  // 2. fake:demo dry-run needs no key and injects nothing
  const demo = await runCli([
    'run', '--provider', 'fake:demo', '--decider', 'local',
    '--mode', 'dry-run', '--private', fixtureTitle,
    '--runs-dir', runsDir, '--no-image', '--text', 'run demo',
  ]);
  check(demo.code === 0, 'autogui run fake:demo dry-run exits 0', demo.stderr);
  const demoJson = JSON.parse(demo.stdout);
  check(demoJson.ok === true && demoJson.mode === 'dry-run' && demoJson.commands?.length >= 1,
    'fake:demo plans commands in dry-run', demo.stdout.slice(0, 400));
  check(demoJson.commands.every((c) => c.result?.via === 'dry-run'),
    'dry-run injects nothing', JSON.stringify(demoJson.commands));

  // 3. Streaming OpenAI-compatible SSE server + background execution + human approval + ROI check
  let approved = 0;
  let stopApprover = false;
  const approverLoop = (async () => {
    while (!stopApprover) {
      const p = await runCli(['pending', '--approval-file', approvalFile]);
      if (p.code === 0) {
        try {
          const list = JSON.parse(p.stdout).pending ?? [];
          for (const item of list) {
            const ap = await runCli(['approve', item.confirm_id, '--decision', 'allow_once', '--approval-file', approvalFile]);
            if (ap.code === 0) approved += 1;
          }
        } catch {}
      }
      await sleep(120);
    }
  })();

  const liveRun = await runCli([
    'run',
    '--provider', 'openai:mock-stream',
    '--base-url', `http://127.0.0.1:${port}`,
    '--decider', 'local',
    '--mode', 'background',
    '--private', fixtureTitle,
    '--approval-file', approvalFile,
    '--runs-dir', runsDir,
    '--text', 'Type Brain Streamed and press Save',
  ], { OPENAI_API_KEY: 'sk-mock-stream-token' });
  stopApprover = true;
  await approverLoop;

  check(liveRun.code === 0, 'streaming background autogui run exits 0', liveRun.stderr + liveRun.stdout.slice(-300));
  const runJson = JSON.parse(liveRun.stdout);
  check(runJson.ok === true && runJson.done_summary === 'Saved Brain Streamed',
    'brain runner finishes streaming task cleanly', JSON.stringify({ ok: runJson.ok, done: runJson.done_summary, stop: runJson.stop_reason }));
  check(approved === 1, 'high-risk streamed press required and received human approval', `approved=${approved}`);
  check(runJson.commands?.length === 2, 'both streamed commands executed', JSON.stringify(runJson.commands));
  check(runJson.commands?.[0]?.result?.via === 'ax-value', 'first streamed line ran via ax-value');
  check(runJson.commands?.[1]?.result?.via === 'ax-invoke' && runJson.commands?.[1]?.result?.roi_changed === true,
    'second streamed line ran via ax-invoke with ROI verification', JSON.stringify(runJson.commands?.[1]));
  check(typeof runJson.ttfa_ms === 'number' && runJson.ttfa_ms > 0, 'TTFA metric recorded', `ttfa_ms=${runJson.ttfa_ms}`);

  // Verify mock server saw real JPEG + AX table and never saw password sentinel
  check(!!capturedReq && capturedReq.url === '/chat/completions', 'mock SSE server received /chat/completions');
  const reqStr = JSON.stringify(capturedReq?.body ?? {});
  check(reqStr.includes('data:image/jpeg;base64,/9j/'), 'planner request included live JPEG screenshot');
  check(!reqStr.includes(sentinel), 'planner request never contained password sentinel');
} finally {
  server.close();
  try { fixture.kill(); } catch {}
  await sleep(250);
  try { rmSync(work, { recursive: true, force: true }); } catch {}
}

console.log(failures === 0 ? '\nALL BRAIN E2E CHECKS PASSED' : `\n${failures} BRAIN E2E CHECK(S) FAILED`);
process.exit(failures === 0 ? 0 : 1);
