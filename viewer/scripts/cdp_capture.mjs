// Headless Chromium console capture for the Seattle web bundle.
//
//   node scripts/cdp_capture.mjs <page-url> <out-file> [timeout-sec]
//
// Connects to a Chromium already listening on 127.0.0.1:9222 (see
// sym_capture.sh), navigates a fresh tab to <page-url>, and writes every
// console line until the wasm panics or the timeout expires. Raises
// Error.stackTraceLimit before the page loads so the panic hook's JS stack
// reaches the application frame instead of stopping at the hook frames.
import fs from 'node:fs';

const url = process.argv[2];
const out = process.argv[3];
const timeoutSec = Number(process.argv[4] || 240);
const lines = [];
const write = (s) => {
  lines.push(s);
  fs.appendFileSync(out, s + '\n');
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const cdpPort = Number(process.env.CDP_PORT || 9222);
async function version() {
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${cdpPort}/json/version`);
      if (r.ok) return await r.json();
    } catch (_) {}
    await sleep(500);
  }
  throw new Error('chromium not reachable on 9222');
}

const v = await version();
write(`# browser ${v.Browser}`);

let target;
for (let i = 0; i < 20; i++) {
  const r = await fetch(`http://127.0.0.1:${cdpPort}/json/new?about:blank`, { method: 'PUT' });
  if (r.ok) { target = await r.json(); break; }
  await sleep(500);
}
if (!target) throw new Error('could not create tab');
write(`# target ${target.id}`);

const ws = new WebSocket(target.webSocketDebuggerUrl);
let id = 0;
const pending = new Map();
const send = (method, params = {}) => new Promise((resolve, reject) => {
  const msgId = ++id;
  pending.set(msgId, { resolve, reject });
  ws.send(JSON.stringify({ id: msgId, method, params }));
});

const panicSeen = () => lines.some((l) => l.includes('time not implemented on this platform')
  || l.includes('panic'));

ws.onmessage = (ev) => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) {
    const { resolve, reject } = pending.get(msg.id);
    pending.delete(msg.id);
    if (msg.error) reject(new Error(JSON.stringify(msg.error))); else resolve(msg.result);
    return;
  }
  const p = msg.params || {};
  if (msg.method === 'Runtime.consoleAPICalled') {
    const text = p.args.map((a) => {
      if (a.value !== undefined) return typeof a.value === 'string' ? a.value : JSON.stringify(a.value);
      return a.description || a.type;
    }).join(' ');
    write(`[console.${p.type}] ${text}`);
  } else if (msg.method === 'Runtime.exceptionThrown') {
    const d = p.exceptionDetails || {};
    write(`[exception] ${d.text || ''} ${d.exception?.description || ''}`);
  } else if (msg.method === 'Log.entryAdded') {
    write(`[log.${p.entry.level}] ${p.entry.text}`);
  } else if (msg.method === 'Page.loadEventFired') {
    write('# page load fired');
  } else if (msg.method === 'Page.frameNavigated' && p.frame?.parentId === undefined) {
    write(`# navigated ${p.frame.url}`);
  }
};

await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = (e) => reject(new Error('ws error ' + (e.message || '')));
});

await send('Runtime.enable');
await send('Log.enable');
await send('Page.enable');
// Applied to every document before any page script runs; the bundled page also
// sets it, but an older deployed page would otherwise truncate at 10 frames.
await send('Page.addScriptToEvaluateOnNewDocument', {
  source: 'Error.stackTraceLimit = 100;',
});
await send('Page.navigate', { url });

const deadline = Date.now() + timeoutSec * 1000;
const clickAfter = Number(process.env.CDP_CLICK_AFTER_MS || 0);
let clicked = false;
while (Date.now() < deadline) {
  await sleep(2000);
  // Optional interaction probe: a real pointer gesture resumes the
  // AudioContext and exercises input paths the idle boot never reaches.
  if (clickAfter && !clicked && Date.now() > deadline - timeoutSec * 1000 + clickAfter) {
    clicked = true;
    write('# click probe');
    try {
      for (const type of ['mousePressed', 'mouseReleased']) {
        await send('Input.dispatchMouseEvent', {
          type, x: 720, y: 450, button: 'left', clickCount: 1,
        });
      }
      await send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'w', code: 'KeyW', windowsVirtualKeyCode: 87 });
      await send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'w', code: 'KeyW', windowsVirtualKeyCode: 87 });
    } catch (e) { write(`# click probe failed: ${e}`); }
  }
  if (panicSeen()) {
    // Give the hook a moment to finish printing the backtrace.
    await sleep(4000);
    break;
  }
}

// Read the loading card: it narrates asset failures even when the console does not.
try {
  const r = await send('Runtime.evaluate', {
    expression: 'document.querySelector("#loading .status")?.textContent || ""',
    returnByValue: true,
  });
  if (r.result?.value) write(`# loading-card: ${r.result.value}`);
} catch (_) {}

// Reveal the canvas even if the loading-card gate has not fired: the card is
// diagnostic chrome, and a headless software adapter can take longer than the
// capture window to satisfy it. The card text is recorded above first.
try {
  await send('Runtime.evaluate', {
    expression: 'const l=document.getElementById("loading"); if(l) l.style.display="none";',
  });
} catch (_) {}

// Screenshot the final frame: the reporting contract asks for visual evidence,
// not only console text. The loading card covers the canvas until boot ends,
// so this frame shows either the city or the narrated failure.
try {
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  const png = out.replace(/\.[^.]+$/, '') + '.png';
  fs.writeFileSync(png, Buffer.from(shot.data, 'base64'));
  write(`# screenshot ${png}`);
} catch (_) {}

ws.close();
write('# done');
console.log(`wrote ${out}`);
