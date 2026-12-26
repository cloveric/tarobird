import { ISLAND_HEIGHT, ISLAND_WIDTH } from './island-contract.mjs';
import { applySettled, cardFor, FRESH_MS, isFinished, openView, restView, rowKey, rowSignature, SETTLED_MS } from './island-model.mjs';
import { IslandView } from './island-view.mjs';

const OPEN_MS = 140, CLOSE_MS = 420, HELLO_MS = 2600, RESULT_MS = 8000, CALM_FRAME_MS = 40;
const bridge = window.tarobirdIsland, root = document.getElementById('island');
const reduced = matchMedia('(prefers-reduced-motion:reduce)');
const scale = () => Math.min(2, Math.max(1, devicePixelRatio));
const view = new IslandView(root, { width: innerWidth || ISLAND_WIDTH, height: innerHeight || ISLAND_HEIGHT, scale: scale() });

let rows = [], motion = true, paused = false, over = false, hit = false, typing = false, hello = false, busy, seq = 0, running = false, last = 0, drawn = 0, slow = 0;
let openTimer, closeTimer, helloTimer, freshTimer, busyTimer, sequence = 0, pointer;
const settled = new Map(), freshUntil = new Map(), known = new Map(), pending = new Map();

function data(message) {
  if (message.motion !== undefined) motion = message.motion;
  if (message.lang) document.documentElement.lang = message.lang;
  rows = message.rows; seq = message.seq;
  const now = Date.now(), present = new Set(rows.map(rowKey));
  for (const row of rows) {
    const key = rowKey(row), signature = rowSignature(row);
    if (known.get(key) !== signature) { known.set(key, signature); if (isFinished(row)) freshUntil.set(key, now + FRESH_MS); }
  }
  for (const key of known.keys()) if (!present.has(key)) { known.delete(key); freshUntil.delete(key); }
  view.setStill(!motion || reduced.matches);
  view.setData({ ...message, rows: applySettled(rows, settled, now) });
  scheduleClock();
  view.hit.setAttribute('aria-label', view.labels.expand ?? '');
  if (message.hello) { hello = true; clearTimeout(helloTimer); helloTimer = setTimeout(() => { hello = false; settle(); }, HELLO_MS); }
  update(); wake();
}
/** Facts changed: keep what the person is looking at, otherwise fold. */
function update() {
  if (busy) return;
  if (hello && !view.rows.length) { view.show('hello'); return; }
  const card = view.view === 'ask' || view.view === 'reply' || view.view === 'list';
  if (card && (over || typing)) { if (view.refresh()) return; typingOff(); view.rows.length ? view.show('list') : view.show('none'); return; }
  settle();
}
function settle() {
  if (busy) return;
  if (hello && !view.rows.length) { view.show('hello'); return; }
  const now = Date.now(), next = restView(view.rows, freshUntil, now), same = next.view === view.view && next.key === view.key;
  if (same) view.refresh(); else view.show(next.view, next.key);
  clearTimeout(freshTimer);
  if (next.view === 'peek') { const until = freshUntil.get(next.key); if (until > now) freshTimer = setTimeout(() => { if (!over) settle(); }, until - now + 30); }
  wake();
}
function open() { const next = openView(view.rows, view); if (next.view !== 'none') { view.show(next.view, next.key); wake(); } }
const folded = () => view.view === 'pill' || view.view === 'peek';
const later = fn => { clearTimeout(closeTimer); closeTimer = setTimeout(fn, CLOSE_MS); };

// ---- pointer: main keeps the window click-through until the shape is touched
function track() {
  const now = view.contains(pointer?.x, pointer?.y); view.pointer(pointer?.x, pointer?.y);
  if (now === hit) return;
  hit = now; bridge.send({ type: 'hit', on: now }); root.toggleAttribute('data-hit', now);
  if (now) { over = true; clearTimeout(closeTimer); clearTimeout(openTimer); openTimer = setTimeout(() => { if (over && folded()) open(); }, OPEN_MS); }
  else { over = false; clearTimeout(openTimer); if (!typing) later(settle); }
}
const at = event => ({ x: event.clientX - innerWidth / 2, y: event.clientY - view.top });
addEventListener('mousemove', event => { pointer = at(event); track(); wake(); });
document.documentElement.addEventListener('mouseleave', () => { pointer = undefined; track(); wake(); });
addEventListener('contextmenu', event => { event.preventDefault(); const { x, y } = at(event); if (view.contains(x, y)) bridge.send({ type: 'menu' }); });

// ---- actions: the App carries them out and answers
function ask(act, row, extra) {
  const id = `i${++sequence}`;
  bridge.send({ type: 'act', id, act, hostId: row.hostId, conversationId: row.conversationId, ...extra });
  return new Promise(resolve => { const timer = setTimeout(() => { pending.delete(id); resolve(false); }, RESULT_MS); pending.set(id, ok => { clearTimeout(timer); pending.delete(id); resolve(ok); }); });
}
async function act(node) {
  const kind = node.dataset.act, row = view.row(view.key);
  if (kind === 'list') { view.show('list'); wake(); return; }
  if (kind === 'pick') {
    const picked = view.row(node.dataset.key); if (!picked) return;
    if (picked.state === 'working') void ask('open', picked); else view.show(cardFor(picked), node.dataset.key);
    wake(); return;
  }
  if (!row || busy) return;
  const input = view.cur?.input, text = kind === 'send' ? input?.value.trim() : undefined; if (kind === 'send' && !text) return;
  const key = view.key, raw = rows.find(item => rowKey(item) === key), signature = raw && rowSignature(raw);
  view.press(node); wake(); busy = kind;
  const ok = await ask(kind === 'send' ? 'reply' : kind, row, { ...(row.requestId && (kind === 'allow' || kind === 'deny') ? { requestId: row.requestId } : {}), ...(text ? { text } : {}) });
  if (!ok) { busy = undefined; view.fail(); wake(); if (!over && !typing) later(settle); return; }
  if (kind !== 'open' && signature) { settled.set(key, { signature, as: kind === 'read' ? 'gone' : 'working', text: text ?? '', since: Date.now() }); setTimeout(() => { view.setData({ rows: applySettled(rows, settled, Date.now()) }); update(); wake(); }, SETTLED_MS + 100); }
  if (kind === 'send') view.drafts.delete(key);
  if (kind === 'allow') view.allowed();
  typingOff(); wake(); clearTimeout(busyTimer);
  busyTimer = setTimeout(() => { busy = undefined; view.setData({ rows: applySettled(rows, settled, Date.now()) }); settle(); }, kind === 'allow' ? 950 : kind === 'send' ? 420 : 80);
}
root.addEventListener('click', event => {
  const node = event.target.closest('[data-act]');
  if (node) void act(node); else if (folded()) { clearTimeout(openTimer); open(); }
});
// A window that does not hold the keyboard reports no focus event, so the press itself asks for it.
root.addEventListener('pointerdown', event => { if (event.target.closest('.field') && !event.target.closest('button')) typingOn(); });
root.addEventListener('focusin', event => { if (!event.target.matches('input')) return; event.target.parentNode.classList.add('focus'); typingOn(); });
root.addEventListener('focusout', event => { if (!event.target.matches('input')) return; event.target.parentNode?.classList.remove('focus'); typingOff(false); });
// A half-written reply survives the card folding under another window.
root.addEventListener('input', event => { view.drafts.set(view.key, event.target.value); event.target.parentNode.querySelector('button')?.classList.toggle('on', !!event.target.value.trim()); });
function typingOn() { if (typing) return; typing = true; clearTimeout(closeTimer); bridge.send({ type: 'typing', on: true }); }
/** The keyboard goes back to the App the person came from. */
function typingOff(blur = true) {
  if (!typing) return;
  typing = false; bridge.send({ type: 'typing', on: false });
  if (blur) document.activeElement?.blur?.();
  if (!over && !busy) later(settle);
}
addEventListener('blur', () => typingOff());
addEventListener('keydown', event => {
  if (event.key === 'Escape') { typingOff(); clearTimeout(closeTimer); over = false; settle(); }
  if (event.key === 'Enter' && !event.isComposing && event.target.matches?.('input')) { const send = view.cur?.node.querySelector('[data-act=send]'); if (send) void act(send); }
});

// ---- frames: full rate while something moves, a slow drift at rest, none when empty
function frame(now) {
  if (paused) { running = false; return; }
  const raw = last ? (now - last) / 1000 : 1 / 60, calm = view.calm;
  if (calm && now - drawn < CALM_FRAME_MS) { requestAnimationFrame(frame); return; }
  last = drawn = now;
  const dt = view.still ? .36 : Math.min(.05, Math.max(0, raw)), n = Math.max(1, Math.ceil(dt / .009));
  for (let i = 0; i < n; i++) view.step(dt / n);
  view.paint(); track();
  if (view.empty && !view.rows.length && !hello) { running = false; last = 0; if (seq) bridge.send({ type: 'idle', seq }); return; }
  // A machine that cannot keep up gets a softer picture, never a stutter.
  slow = !calm && raw > .024 && raw < .2 ? slow + 1 : Math.max(0, slow - .5);
  if (slow > 40 && view.scale > 1) { view.resize(view.width, view.height, Math.max(1, view.scale * .75)); slow = 0; }
  if (view.still && calm) { running = false; last = 0; return; }
  requestAnimationFrame(frame);
}
function wake() { if (running || paused) return; running = true; last = 0; requestAnimationFrame(frame); }
addEventListener('resize', () => { view.resize(innerWidth, innerHeight, scale()); wake(); });
// Keep the local clock, but wake earlier at a reset. A sleeping computer may
// skip several deadlines. Expired rows disappear until a new reading arrives.
let clockTimer;
function scheduleClock() {
  clearTimeout(clockTimer);
  if (paused) return;
  const now = Date.now(), deadlines = view.quotas.map(q => q.resetsAt - now).filter(ms => ms > 0);
  clockTimer = setTimeout(refreshClock, Math.min(20_000, ...deadlines));
}
function refreshClock() {
  if (view.view === 'list' && !paused) { view.refresh(); wake(); }
  scheduleClock();
}

bridge.receive(message => {
  if (message.type === 'state') data(message);
  else if (message.type === 'avatar') { const { type: _type, ...avatar } = message; view.setAvatar(avatar); wake(); }
  else if (message.type === 'place') { view.setNotch(message.notch); wake(); }
  else if (message.type === 'result') pending.get(message.id)?.(message.ok);
  else if (message.type === 'clock') refreshClock();
  else if (message.type === 'pause') { paused = message.on; last = 0; refreshClock(); wake(); }
});
bridge.send({ type: 'ready' });
