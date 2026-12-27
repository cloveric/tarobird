// Draws the black tab. Springs move one shape and the Bots; a shader paints the
// black body and its light. Every text goes in as a text node.
import { cardFor, elapsed, fill, listLayout, needsYou, orderRows, pillSummary, quotaCountdown, rowKey } from './island-model.mjs';

const SVG = 'http://www.w3.org/2000/svg';
const clamp = (x, a = 0, b = 1) => Math.max(a, Math.min(b, x));
const FEET = .945; // where a standing Bot's feet rest inside its slot

class Spring {
  constructor(x, k = 300, c = 30) { this.x = x; this.v = 0; this.to = x; this.k = k; this.c = c; }
  step(dt) {
    const n = Math.max(1, Math.ceil(dt / .004)), h = dt / n;
    for (let i = 0; i < n; i++) { this.v += (this.k * (this.to - this.x) - this.c * this.v) * h; this.x += this.v * h; }
    if (Math.abs(this.to - this.x) < .001 && Math.abs(this.v) < .01) { this.x = this.to; this.v = 0; }
    return this.x;
  }
  jump(x) { this.x = this.to = x; this.v = 0; }
  get still() { return Math.abs(this.to - this.x) < .02 && Math.abs(this.v) < .4; }
}

function el(tag, attributes, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes ?? {})) {
    if (value === undefined || value === false) continue;
    if (name === 'class') node.className = value; else node.setAttribute(name, value === true ? '' : String(value));
  }
  node.append(...children.flat(Infinity).filter(child => child !== undefined && child !== null && child !== false));
  return node;
}
function svg(viewBox, className, shapes) {
  const node = document.createElementNS(SVG, 'svg'); node.setAttribute('viewBox', viewBox); node.setAttribute('aria-hidden', 'true');
  if (className) node.setAttribute('class', className);
  for (const [tag, attributes, ...children] of shapes) node.append(shape(tag, attributes, children));
  return node;
}
function shape(tag, attributes, children = []) {
  const node = document.createElementNS(SVG, tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  for (const [childTag, childAttributes, ...rest] of children) node.append(shape(childTag, childAttributes, rest));
  return node;
}
const line = { fill: 'none', stroke: 'currentColor', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' };
const icons = {
  up: () => svg('0 0 24 24', 'i16', [['path', { ...line, 'stroke-width': 2.2, d: 'M12 19V5M5.5 11.5 12 5l6.500 6.500' }]]),
  tick: () => svg('0 0 24 24', 'tick', [['path', { ...line, 'stroke-width': 2.6, d: 'M5 12.800 9.800 17.400 19 7.600' }]]),
};
// The same three marks as the App's own avatars.
const badges = {
  done: () => svg('0 0 24 24', '', [['path', { ...line, 'stroke-width': 3.4, d: 'M6.2 12.6 10.2 16.4 17.8 8.4' }]]),
  failed: () => svg('0 0 24 24', '', [['rect', { x: 10.3, y: 5, width: 3.4, height: 10, rx: 1.7, fill: 'currentColor' }], ['circle', { cx: 12, cy: 18.6, r: 1.9, fill: 'currentColor' }]]),
  ask: () => svg('0 0 24 24', '', [['path', { ...line, 'stroke-width': 3, d: 'M8.9 9.2a3.2 3.2 0 1 1 4.6 2.9c-1 .5-1.5 1.2-1.5 2.3v.4' }], ['circle', { cx: 12, cy: 18.7, r: 1.7, fill: 'currentColor' }]]),
};
const slot = (key, className = '') => el('span', { class: `slot ${className}`, 'data-slot': key });
const button = (act, className, label, extra) => el('button', { type: 'button', class: className, 'data-act': act, ...extra }, label);

/** The picture's own eyes redrawn over its eye-free copy, exactly as in the App. */
function portrait(avatar) {
  if (!avatar) return el('span', { class: 'profile-avatar blank' });
  const box = el('span', { class: `profile-avatar${avatar.round ? ' round' : ''}${avatar.eyes ? ' has-agent-face' : ''}` });
  if (!avatar.eyes) { box.append(el('img', { src: avatar.src, alt: '', draggable: 'false' })); return box; }
  const [l, r] = avatar.eyes.map(e => ({ cx: (e.x + e.w / 2) * 100, cy: (e.y + e.h / 2) * 100, w: e.w * 100, h: e.h * 100 })), w = Math.min(l.w, r.w), ink = avatar.ink ?? '#222222';
  const arc = e => `M${e.cx - e.w * .62} ${e.cy + e.h * .18}Q${e.cx} ${e.cy + e.h * .18 - e.h * 1.24} ${e.cx + e.w * .62} ${e.cy + e.h * .18}`;
  const chevron = (e, side) => `M${e.cx - side * e.w * .45} ${e.cy - e.h * .33}L${e.cx + side * e.w * .4} ${e.cy}L${e.cx - side * e.w * .45} ${e.cy + e.h * .33}`;
  const stroke = { fill: 'none', stroke: ink, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' };
  const plain = el('span', { class: 'agent-face-plain' }); plain.style.backgroundImage = `url("${avatar.src}")`;
  const face = el('span', { class: 'agent-face' }, plain, svg('0 0 100 100', '', [
    ['g', { class: 'agent-eyes-open', fill: ink }, ...[l, r].map(e => ['g', { class: 'agent-eye-look' }, ['ellipse', { class: 'agent-eye', cx: e.cx, cy: e.cy, rx: e.w / 2, ry: e.h / 2 }]])],
    ['g', { class: 'agent-eyes-happy', ...stroke, 'stroke-width': w * .34 }, ['path', { d: arc(l) }], ['path', { d: arc(r) }]],
    ['g', { class: 'agent-eyes-pain', ...stroke, 'stroke-width': w * .3 }, ['path', { d: chevron(l, 1) }], ['path', { d: chevron(r, -1) }]],
  ]));
  face.style.setProperty('--eye-dx', `${w * .2}px`); face.style.setProperty('--eye-dy', `${Math.min(l.h, r.h) * .1}px`);
  box.append(face); return box;
}

const FRAG = `precision highp float;
uniform vec2 uRes,uCam;uniform float uTop,uK,uR,uS,uT,uVis;uniform vec3 uBox,uState,uLead,uMouse;uniform vec4 uPulse,uWave;
float hash(vec2 p){p=fract(p*vec2(123.34,456.21));p+=dot(p,p+45.32);return fract(p.x*p.y);}
float rbox(vec2 p,vec2 c,vec2 b,float r){vec2 q=abs(p-c)-b+r;return length(max(q,0.))+min(max(q.x,q.y),0.)-r;}
void main(){
  vec2 p=vec2(gl_FragCoord.x,uRes.y-gl_FragCoord.y)/uK;p.y-=uTop;float cx=uBox.x,w=uBox.y,H=uBox.z;
  float bx=rbox(p,vec2(cx,(H-90.)*.5),vec2(w*.5,(H+90.)*.5),min(uR,w*.5)),d=bx;
  if(uTop>0.)d=bx=rbox(p,vec2(cx,H*.5),vec2(w,H)*.5,min(uR,min(w,H)*.5));
  if(bx>110.){gl_FragColor=vec4(0.);return;}
  if(uTop==0.&&bx<uS*1.6){vec2 u=max(vec2(uS-bx,uS-p.y),0.);float un=max(uS,min(bx,p.y))-length(u);d=mix(un,bx,smoothstep(uS*.5,uS*1.6,bx));}
  float aa=.75/uK,fill=1.-smoothstep(-aa,aa,d),dd=max(d,0.);
  float ask=uState.x,done=uState.y,bad=uState.z,any=max(ask,max(done,bad));
  float side=smoothstep(-.15,.95,p.y/max(H,1.)),core=exp(-dd/.85),near=exp(-dd/4.8),far=exp(-dd/16.8)*(1.-smoothstep(34.,84.,dd));
  // light that runs along the rim from where something happened
  vec2 q0=vec2(clamp(p.x,cx-w*.5,cx+w*.5),clamp(p.y,0.,H));
  float along=abs(q0.x-uPulse.x)+abs(q0.y-uPulse.y),ring=uPulse.w*exp(-pow((along-uPulse.z)/(16.+uPulse.z*.10),2.));
  // one thin rim; all of its light gathers under whoever needs you
  vec3 c=mix(mix(mix(vec3(.62,.80,1.),vec3(1.,.62,.20),ask),vec3(.32,1.,.62),done),vec3(1.,.36,.30),bad);
  vec3 hot=mix(mix(mix(vec3(.86,.93,1.),vec3(1.,.90,.72),ask),vec3(.86,1.,.92),done),vec3(1.,.86,.82),bad);
  float sg=mix(w*.26+8.,24.6+w*.06,any),g=exp(-pow((p.x-uLead.x)/sg,2.)),I0=side*(.20+uLead.z*g);
  float flare=exp(-length((p-vec2(uLead.x,H))*vec2(.42,1.))/8.4)*uLead.z*any;
  vec3 L=hot*core*I0*1.5+c*near*I0*.62+c*c*far*I0*.42+c*flare*.42*step(0.,d);
  L+=mix(c,hot,.5)*ring*(core*1.5+near*.7+far*.25);
  vec3 I=c*exp(d/5.)*.13*I0;
  // it leans toward the pointer; a press sends a wave through the glass to the rim
  vec2 mv=p-uMouse.xy;float m=uMouse.z*exp(-dot(mv,mv)/6200.);L+=mix(c,vec3(1.),.45)*m*(core*1.25+near*.36+far*.13);I+=c*m*.075;
  float wr=length(q0-uWave.xy),wv=uWave.w*exp(-pow((wr-uWave.z)/(11.+uWave.z*.11),2.)),wk=uWave.w*.22*(1.-smoothstep(uWave.z*.4,uWave.z+1.,wr));
  vec3 wc=vec3(.55,.78,1.);I+=wc*(wv*.40+wk*.30);L+=mix(wc,vec3(1.),.35)*wv*(core*1.9+near*.9+far*.42);
  // pure black around Apple's island, so its outline never shows
  if(uTop>0.)I*=smoothstep(1.,20.,rbox(p,vec2(cx,uCam.y+1.),uCam,uCam.y));
  L=(1.-exp(-L*1.35))*uVis;float ga=clamp(max(L.r,max(L.g,L.b)),0.,1.);
  float sh=.42*exp(-max(d-1.,0.)/11.2)*smoothstep(0.,20.,H)*uVis;
  vec4 o=vec4(L,1.-(1.-ga)*(1.-sh));o=mix(o,vec4(1.-exp(-I*1.25),1.),fill*min(1.,uVis*4.));
  float dn=(hash(gl_FragCoord.xy*.7+fract(uT)*17.)-.5)/255.*1.6;o.rgb=clamp(o.rgb+dn*step(.004,o.a),0.,1.);
  o.a=max(o.a,max(o.r,max(o.g,o.b)));gl_FragColor=o;}`;
const UNIFORMS = ['uCam', 'uTop', 'uRes', 'uK', 'uBox', 'uR', 'uS', 'uT', 'uVis', 'uState', 'uLead', 'uPulse', 'uWave', 'uMouse'];
const tone = row => needsYou(row) ? 'ask' : row.state;
const PILL_BOTS = 5, PILL_BOTS_NOTCH = 3;

export class IslandView {
  constructor(root, { width, height, scale = 2 }) {
    this.root = root; this.width = width; this.height = height;
    this.rows = []; this.quotas = []; this.more = 0; this.labels = {}; this.avatars = new Map(); this.bots = new Map(); this.dying = []; this.drafts = new Map();
    this.t = 0; this.view = 'none'; this.key = undefined; this.notch = null; this.still = false;
    root.className = 'isl';
    this.canvas = el('canvas', { class: 'gl' });
    this.hit = el('div', { class: 'isl-hit' }); this.clip = el('div', { class: 'isl-clip' }); this.layer = el('div', { class: 'isl-bots' });
    root.append(this.canvas, this.hit, this.clip, this.layer);
    this.w = new Spring(96, 300, 27); this.h = new Spring(0, 300, 27); this.r = new Spring(12, 300, 30); this.vis = new Spring(0, 60, 15);
    this.ask = new Spring(0, 70, 16); this.done = new Spring(0, 70, 16); this.bad = new Spring(0, 70, 16);
    this.lx = new Spring(0, 90, 15); this.lp = new Spring(.9, 60, 14); this.mx = new Spring(0, 260, 30); this.my = new Spring(0, 260, 30); this.ms = new Spring(0, 90, 19);
    this.pulse = { x: 0, y: 0, t: -9 }; this.wave = { x: 0, y: 0, t: -9 };
    this.canvas.addEventListener('webglcontextlost', event => { event.preventDefault(); this.g = undefined; root.classList.add('flat'); });
    this.canvas.addEventListener('webglcontextrestored', () => this.#gl());
    this.resize(width, height, scale);
  }
  resize(width, height, scale) {
    Object.assign(this, { width, height, scale }); Object.assign(this.canvas.style, { width: `${width}px`, height: `${height}px`, left: `${-width / 2}px` });
    this.canvas.width = Math.round(width * scale); this.canvas.height = Math.round(height * scale); if (!this.g) this.#gl();
  }
  /** Without WebGL the tab is a plain black shape with a CSS light. */
  #gl() {
    const g = this.canvas.getContext('webgl', { premultipliedAlpha: true, antialias: false, alpha: true, powerPreference: 'low-power' });
    this.root.classList.toggle('flat', !g); if (!g) return;
    const compile = (type, source) => { const shader = g.createShader(type); g.shaderSource(shader, source); g.compileShader(shader); return shader; }, program = g.createProgram();
    g.attachShader(program, compile(g.VERTEX_SHADER, 'attribute vec2 a;void main(){gl_Position=vec4(a,0.,1.);}')); g.attachShader(program, compile(g.FRAGMENT_SHADER, FRAG)); g.linkProgram(program);
    if (!g.getProgramParameter(program, g.LINK_STATUS)) { this.root.classList.add('flat'); return; }
    g.useProgram(program); g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), g.STATIC_DRAW);
    const at = g.getAttribLocation(program, 'a'); g.enableVertexAttribArray(at); g.vertexAttribPointer(at, 2, g.FLOAT, false, 0, 0); g.enable(g.SCISSOR_TEST);
    this.U = Object.fromEntries(UNIFORMS.map(name => [name, g.getUniformLocation(program, name)])); this.g = g;
  }
  /** Above 0 the shape floats that far below the screen edge, around Apple's own island. */
  get top() { return this.notch?.top ?? 0; }
  /** Apple's island at rest, inside `notch`. */
  get camera() { return [this.notch.width - 8, this.notch.height - 2]; }
  setNotch(notch) {
    this.notch = notch; this.root.toggleAttribute('data-notch', !!notch); this.root.toggleAttribute('data-float', this.top > 0);
    for (const [name, value] of [['--hole', notch?.width], ['--bar', notch?.height], ['--top', this.top]]) this.root.style.setProperty(name, `${value ?? 0}px`);
    if (this.view === 'none') this.h.jump(0); else this.show(this.view, this.key, { quiet: true, force: true });
  }
  setAvatar(avatar) { this.avatars.set(avatar.key, avatar); for (const bot of this.bots.values()) if (bot.avatar === avatar.key) this.#dress(bot, avatar.key); }
  row(key) { return this.rows.find(row => rowKey(row) === key); }

  /** New facts. Whatever is on screen keeps its elements where it can. */
  setData({ rows, more = this.more, quotas = this.quotas, labels = this.labels }) {
    Object.assign(this, { rows, more, quotas, labels });
    for (const row of rows) {
      const key = rowKey(row); let bot = this.bots.get(key); if (!bot) this.bots.set(key, bot = this.#bot(key));
      if (bot.avatar !== row.avatar || !bot.dressed) this.#dress(bot, row.avatar);
      this.#mood(bot, row.state);
    }
    for (const bot of this.bots.values()) bot.gone = !this.row(bot.key);
    for (const key of this.drafts.keys()) if (!this.row(key)) this.drafts.delete(key);
  }
  #bot(key) {
    const badge = el('i', { class: 'agent-badge' }), typing = svg('0 0 64 40', 'agent-typing', [['rect', { class: 'agent-typing-shape', x: 8, y: 2, width: 54, height: 28, rx: 14 }],
      ...[22, 35, 48].map(x => ['circle', { class: 'agent-typing-dot', cx: x, cy: 16, r: 4.6 }])]);
    typing.querySelectorAll('.agent-typing-dot').forEach((dot, i) => { dot.style.animationDelay = `${i * .32}s`; });
    const node = el('div', { class: 'bot' }, portrait(undefined), badge, typing); node.style.visibility = 'hidden'; this.layer.append(node);
    return { key, node, badge, foot: FEET, sx: new Spring(0, 210, 21), sy: new Spring(-40, 230, 17), ss: new Spring(0, 240, 20), sb: new Spring(0, 420, 20), st: new Spring(0, 260, 32), wait: 0, in: false };
  }
  #dress(bot, key) { const avatar = this.avatars.get(key); bot.avatar = key; bot.dressed = !!avatar; bot.foot = avatar?.foot ?? FEET; bot.node.querySelector('.profile-avatar').replaceWith(portrait(avatar)); }
  #mood(bot, state) {
    if (bot.state === state) return;
    const before = bot.state; bot.state = state; const mood = state === 'approval' || state === 'question' ? 'ask' : state;
    bot.node.dataset.agentState = mood; bot.node.dataset.agentMotion = this.still ? 'off' : 'on'; delete bot.node.dataset.agentEnter;
    if (badges[mood]) { bot.badge.dataset.kind = mood; bot.badge.replaceChildren(badges[mood]()); } bot.sb.to = badges[mood] ? 1 : 0;
    if (mood === 'done' && before) this.#cheer(bot);
  }
  #cheer(bot) {
    if (this.still) return;
    bot.node.querySelector('.agent-spark')?.remove(); bot.node.dataset.agentEnter = 'done'; bot.cheerUntil = this.t + 1.4;
    bot.node.append(svg('-30 -30 160 160', 'agent-spark', [-158, -124, -90, -56, -22].map(deg => { const r = deg * Math.PI / 180; return ['line', { x1: 50 + Math.cos(r) * 48, y1: 55 + Math.sin(r) * 48, x2: 50 + Math.cos(r) * 64, y2: 55 + Math.sin(r) * 64 }]; })));
  }
  setStill(still) { this.still = still; this.root.toggleAttribute('data-still', still); for (const bot of this.bots.values()) bot.node.dataset.agentMotion = still ? 'off' : 'on'; }

  // ---- contents -----------------------------------------------------------
  #status(row) { return this.labels[row.state] ?? ''; }
  #others(key, limit = 4) {
    const others = orderRows(this.rows).filter(row => rowKey(row) !== key).slice(0, limit);
    return others.length ? button('list', 'others', others.map(row => slot(rowKey(row))), { 'aria-label': this.labels.all }) : undefined;
  }
  #build(view, key, readable = true) {
    const t = this.labels, hole = this.notch && el('span', { class: 'hole' }), row = key && this.row(key);
    if (view === 'hello') return { node: el('div', { class: 'v v-pill hello' }, hole, el('b', {}, t.hello)) };
    if (view === 'pill') {
      const all = orderRows(this.rows), { label, count } = pillSummary(this.rows);
      const slots = all.slice(0, this.notch ? PILL_BOTS_NOTCH : PILL_BOTS).map(item => slot(rowKey(item)));
      // Only a lone conversation makes the count redundant. One working
      // conversation can still share the pill with finished replies.
      const notchSlots = this.notch && !this.top && !this.more ? slots.length : undefined;
      return { node: el('div', { class: 'v v-pill', 'data-notch-slots': notchSlots },
        el('span', { class: 'row' }, slots), hole, el('b', {}, t[label], notchSlots !== 1 && el('i', {}, String(count)))) };
    }
    if (view === 'peek') {
      const title = el('b', {}, row.title), status = el('em', {}, this.#status(row));
      return { node: this.notch
        ? el('div', { class: 'v v-peek', 'data-kind': tone(row) }, el('span', { class: 'side' }, slot(key, 'lead'), title), hole, el('span', { class: 'side r' }, status))
        : el('div', { class: 'v v-peek', 'data-kind': tone(row) }, slot(key, 'lead'), title, status, this.#others(key)) };
    }
    if (view === 'ask' || view === 'reply') {
      const body = el(view === 'ask' ? 'p' : 'div', { class: view === 'ask' ? '' : 'bubble', 'data-l': true }, row.text), error = el('p', { class: 'err', role: 'alert', hidden: true }, t.actionFailed);
      const head = el('div', { class: 'head' }, slot(key, 'lead'), el('div', { class: 'txt' },
        el('div', { class: 'ttl', 'data-l': true }, el('b', { title: row.title }, row.title), el('small', {}, [row.botName, row.hostName].filter(Boolean).join(' · ')), this.#others(key)), body));
      const spacer = el('span', { class: 'sp' }), patch = next => { if (body.textContent !== next.text) body.textContent = next.text; };
      if (view === 'ask') {
        // A request that cannot be shown in full is never approved from here.
        const allow = row.allow && readable, deny = row.deny && button('deny', 'sec', t.deny), unread = row.state === 'approval' && !allow;
        const actions = allow ? [button('open', 'txtb', t.open), spacer, deny, button('allow', 'pri', t.allow)] : [spacer, deny, button('open', 'pri', row.state === 'question' ? t.answer : t.open)];
        return { patch, error, node: el('div', { class: 'v v-ask' }, head,
          row.detail && el('pre', { class: 'cmd', 'data-l': true, tabindex: '0' }, row.detail), unread && el('p', { class: 'hint', 'data-l': true }, t.readFirst), error,
          el('div', { class: 'foot', 'data-l': true }, actions)) };
      }
      const input = row.reply && el('input', { placeholder: t.replyPlaceholder, 'aria-label': t.reply, maxlength: '8000', autocomplete: 'off' }), draft = this.drafts.get(key); if (input && draft) input.value = draft;
      return { patch, error, input, node: el('div', { class: 'v v-reply' }, head,
        input && el('div', { 'data-l': true }, el('div', { class: 'field' }, input, button('send', draft?.trim() ? 'send on' : 'send', icons.up(), { 'aria-label': t.send }))), error,
        el('div', { class: 'foot', 'data-l': true }, button('open', 'txtb', t.open), spacer, button('read', 'txtb', t.read))) };
    }
    // everybody, then what is left of each quota until it resets
    const now = Date.now(), quotas = this.quotas.filter(q => q.resetsAt > now);
    const { groups, more } = listLayout(this.rows, quotas.length, this.more), lines = new Map();
    const summary = (q, time) => [quotaCountdown(q.resetsAt, time, t), fill(t.left, Math.round(q.left))].filter(Boolean).join(' · ');
    const summaries = quotas.map(q => el('span', {}, summary(q, now)));
    const side = item => item.state === 'working' ? elapsed(item.since, Date.now(), t) : this.#status(item);
    const sub = item => (item.state === 'approval' ? item.detail?.split('\n', 1)[0] : undefined) || item.text;
    // Keep the width stable across ticks, including weekday forecasts. The
    // list and quota insets together take 14 px on each side of the track.
    const listWidth = document.documentElement.lang.startsWith('ja') ? 368 : 336;
    const node = el('div', { class: 'v v-list' }, groups.map(group => [group.name && el('div', { class: 'host', 'data-l': true }, group.name), group.rows.map(item => {
      const key = rowKey(item), text = el('span', {}, sub(item)), status = el('span', { class: 'st' }, side(item)); lines.set(key, { text, status });
      return el('button', { type: 'button', class: 'item', 'data-l': true, 'data-act': 'pick', 'data-key': key, 'data-state': tone(item) }, slot(key), el('span', { class: 'mid' }, el('b', {}, item.title), text), status);
    })]), more > 0 && el('div', { class: 'more', 'data-l': true }, fill(t.more, more)), quotas.length > 0 && el('div', { class: 'quota', 'data-l': true }, this.#tracks(listWidth - 28, quotas, summaries, now)));
    if (quotas.length) node.style.width = listWidth + 'px';
    const shapeOf = rows => orderRows(rows).map(item => `${rowKey(item)}|${item.state}|${item.title}`).join('\n'), before = shapeOf(this.rows), quota = JSON.stringify([this.quotas, t]), extra = this.more;
    return { node, patchAll: () => {
      const time = Date.now();
      if (shapeOf(this.rows) !== before || JSON.stringify([this.quotas, this.labels]) !== quota || this.more !== extra || quotas.some(q => q.resetsAt <= time)) return false;
      // A tick should not replay the entry animation or disturb the hovered row.
      summaries.forEach((part, i) => {
        const next = summary(quotas[i], time);
        if (part.textContent !== next) part.textContent = next;
      });
      for (const item of this.rows) { const at = lines.get(rowKey(item)); if (!at) continue; for (const [part, next] of [[at.text, sub(item)], [at.status, side(item)]]) if (part.textContent !== next) part.textContent = next; }
      return true;
    } };
  }
  /** One time axis for every quota: the solid line is how long it lasts at the
   * present pace, the ring is the reset, dots are the time you would go without. */
  #tracks(width, quotas, summaries, now) {
    const span = Math.max(1, ...quotas.map(quota => quota.resetsAt - now)), at = time => clamp((time - now) / span) * width;
    return quotas.map((quota, i) => {
      const end = Math.max(16, at(quota.resetsAt)), low = quota.emptyAt !== null && quota.emptyAt < quota.resetsAt, run = clamp(low ? at(quota.emptyAt) : end, 6, end), stroke = { 'stroke-linecap': 'round' };
      return el('div', { class: 'qq' }, el('div', { class: 'q' }, el('b', { title: quota.name }, quota.name), summaries[i], quota.note && el('em', { class: low ? 'warn' : '', title: quota.note }, quota.note)),
        svg(`0 0 ${width} 14`, 'trk', [
          low ? ['path', { ...stroke, class: 'gap', d: `M${Math.min(run + 8, end - 7)} 7H${end - 7}`, 'stroke-width': 3, 'stroke-dasharray': '0 7' }] : ['path', { ...stroke, class: 'rest', d: `M2 7H${end - 3}`, 'stroke-width': 4 }],
          ['path', { ...stroke, class: 'run', d: `M2 7H${Math.max(3, run - 2)}`, 'stroke-width': 4, 'data-length': Math.max(1, run - 4), 'data-i': i }],
          ['circle', { class: low ? 'end low' : 'end', cx: end - 5, cy: 7, r: 4, 'stroke-width': 2.2 }]]));
    });
  }
  #signature() {
    const row = this.key && this.row(this.key), { label, count } = pillSummary(this.rows);
    return JSON.stringify([row ? [row.title, row.state, this.#status(row)] : [label, count, this.labels[label], !!this.more], orderRows(this.rows).map(rowKey).slice(0, PILL_BOTS), !!this.notch]);
  }
  /** Rows changed under the current view. False when it no longer applies. */
  refresh() {
    const cur = this.cur, row = this.key && this.row(this.key);
    if (this.view === 'none' || this.view === 'hello') return true;
    if (this.view === 'ask' || this.view === 'reply') {
      if (!row || row.state === 'working' || cardFor(row) !== this.view || cur.requestId !== row.requestId || cur.state !== row.state) return false;
      cur.patch(row); return true;
    }
    if (this.view === 'peek' && (!row || row.state === 'working')) return false;
    if (this.view === 'list') { if (!this.rows.length) return false; if (cur.patchAll()) return true; }
    else if (cur.signature === this.#signature()) return true;
    this.show(this.view, this.key, { quiet: true, force: true });
    return true;
  }

  // ---- movement -----------------------------------------------------------
  show(view, key, { quiet = false, force = false } = {}) {
    if (!force && view === this.view && key === this.key) return;
    const prev = this.view, row = key && this.row(key); this.view = view; this.key = key;
    if (this.cur) { const old = this.cur; old.o.to = 0; old.o.k = 1100; old.o.c = 66; old.dead = this.t + .28; this.dying.push(old); old.node.inert = true; this.cur = undefined; }
    const mood = row ? tone(row) : ''; this.ask.to = mood === 'ask' ? 1 : 0; this.done.to = mood === 'done' ? 1 : 0; this.bad.to = mood === 'failed' ? 1 : 0;
    this.vis.to = view === 'none' ? 0 : 1; this.vis.k = view === 'none' ? 40 : 70;
    // A floating shape comes out of Apple's island and goes back into it.
    const rest = this.top ? this.camera : [this.notch?.width ?? 96, 0];
    if (view === 'none') { [this.w.to, this.h.to] = rest; this.r.to = 12; for (const bot of this.bots.values()) { bot.sy.to = -50; bot.st.to = 0; bot.in = false; } return; }
    if (prev === 'none' && this.vis.x < .1) { this.w.jump(rest[0]); this.h.jump(rest[1]); }
    let built = this.#build(view, key); this.clip.append(built.node);
    // Text that needs scrolling has a part nobody has seen yet: offer to open it instead.
    if (view === 'ask' && row.allow && [...built.node.querySelectorAll('.cmd,.head p')].some(part => part.scrollHeight > part.clientHeight + 1)) { built.node.remove(); built = this.#build(view, key, false); this.clip.append(built.node); }
    const node = built.node;
    const W = node.offsetWidth, H = node.offsetHeight, small = view === 'pill' || view === 'peek' || view === 'hello';
    this.cur = { ...built, signature: this.#signature(), requestId: row?.requestId, state: row?.state, o: new Spring(quiet ? .6 : 0, 260, 32), t0: this.t - (quiet ? 9 : 0), hold: view === 'pill' && !['none', 'pill', 'hello'].includes(prev) ? .17 : .04, lines: [...node.querySelectorAll('[data-l]')], runs: [...node.querySelectorAll('.run')] };
    node.style.width = `${W}px`; node.style.marginLeft = `${-W / 2}px`; this.w.to = W; this.h.to = H; this.r.to = this.top ? small ? Math.min(20, H / 2) : 24 : small ? view === 'peek' ? 13 : 12 : 17;
    // Opening: width leads, height follows with a touch of overshoot. Closing: both snap back.
    if (small) { const back = !['pill', 'peek', 'none', 'hello'].includes(prev); this.w.k = back ? 210 : 300; this.w.c = back ? 24 : 25; this.h.k = back ? 250 : 320; this.h.c = 27; } else { this.w.k = 230; this.w.c = 22; this.h.k = 150; this.h.c = 17; }
    const places = new Map();
    for (const mark of node.querySelectorAll('[data-slot]')) { let x = 0, y = 0, e = mark; while (e && e !== node) { x += e.offsetLeft; y += e.offsetTop; e = e.offsetParent; } places.set(mark.dataset.slot, { x: x + mark.offsetWidth / 2 - W / 2, y: y + mark.offsetHeight / 2, s: mark.offsetWidth / 100 }); }
    let n = 0; const free = view === 'list';
    for (const item of orderRows(this.rows)) {
      const bot = this.bots.get(rowKey(item)), place = bot && places.get(bot.key); if (!bot) continue;
      if (!place) { this.#dismiss(bot); continue; }
      const y = place.y + (free ? 0 : (FEET - bot.foot) * place.s * 100), far = Math.abs(bot.sx.x - place.x);
      if (!bot.in) { bot.sx.jump(place.x); if (free) { bot.sy.jump(y + 8); bot.ss.jump(0); } else { bot.sy.jump(-30); bot.ss.jump(place.s * .8); } bot.wait = this.t + .10 + n * .10; bot.in = true; }
      else { bot.wait = this.t + (quiet || bot.key === key || view === 'pill' ? 0 : .02 + n * .022); if (far > 60) bot.sy.v -= Math.min(430, far * 1.5); }
      n++; bot.sx.to = place.x; bot.sy.to = y; bot.ss.to = place.s; bot.st.to = free ? 1 : 0;
    }
    for (const bot of this.bots.values()) if (bot.gone) this.#dismiss(bot);
    if (view === 'peek' && !quiet) this.pulse = { x: places.get(key).x, y: H, t: this.t };
  }
  #dismiss(bot) { bot.ss.to = 0; bot.sy.to = 14; bot.st.to = 0; if (bot.in) bot.sx.to = bot.sx.x * .3; bot.in = false; }
  #center(node) { let x = node.offsetWidth / 2, y = node.offsetHeight / 2, e = node; while (e && e !== this.cur.node) { x += e.offsetLeft; y += e.offsetTop; e = e.offsetParent; } return { x: x - this.cur.node.offsetWidth / 2, y }; }
  press(node) { if (this.cur && node && this.cur.node.contains(node)) this.wave = { ...this.#center(node), t: this.t }; }
  /** The Host accepted "allow": draw the tick where the press was. */
  allowed() {
    const press = this.cur?.node.querySelector('[data-act=allow]'); if (!press) return;
    press.replaceChildren(icons.tick(), this.labels.allowed ?? ''); press.classList.add('ok');
    const bot = this.bots.get(this.key); if (bot) { this.#mood(bot, 'working'); this.#cheer(bot); } this.ask.to = 0;
  }
  fail() { const error = this.cur?.error; if (!error || !error.hidden) return; error.hidden = false; const node = this.cur.node; node.style.width = `${node.offsetWidth}px`; this.h.to = node.offsetHeight; }
  pointer(x, y) {
    const on = x !== undefined && Math.abs(x) < this.w.x / 2 + 46 && y < this.h.x + 46; this.ms.to = on ? 1 : 0;
    if (on) { if (this.ms.x < .03) { this.mx.jump(x); this.my.jump(y); } this.mx.to = x; this.my.to = y; }
  }
  /** Whether a point belongs to the island: the black shape, plus the Bot that stands over its lower edge. */
  contains(x, y) {
    if (this.view === 'none' || x === undefined) return false;
    if (Math.abs(x) <= this.w.x / 2 + 1 && y <= this.h.x + 1) return true;
    const bot = this.view === 'peek' && this.bots.get(this.key); return !!bot && Math.hypot(x - bot.sx.x, y - bot.sy.x) < bot.ss.x * 46;
  }

  step(dt) {
    this.t += dt; const lead = this.key && ['peek', 'ask', 'reply'].includes(this.view) && this.bots.get(this.key);
    this.lx.to = lead ? lead.sx.x : this.still ? 0 : Math.sin(this.t * .62) * this.w.x * .46; this.lp.to = lead ? 1.25 + (this.still ? .2 : .45 * (.5 + .5 * Math.sin(this.t * 2.24))) * this.ask.x : 1.05;
    for (const spring of [this.w, this.h, this.r, this.vis, this.ask, this.done, this.bad, this.lx, this.lp, this.mx, this.my, this.ms]) spring.step(dt);
    if (this.cur) { if (this.t - this.cur.t0 > this.cur.hold) this.cur.o.to = 1; this.cur.o.step(dt); }
    for (const old of this.dying) old.o.step(dt);
    for (const bot of this.bots.values()) { if (!(bot.wait > this.t)) { bot.sx.step(dt); bot.sy.step(dt); bot.ss.step(dt); } bot.sb.step(dt); bot.st.step(dt); }
  }
  /** Nothing but the slow drift of the light is left to draw. */
  get calm() {
    return this.t - (this.cur?.t0 ?? 0) > 2.2 && !this.dying.length && this.t - this.pulse.t > 1.5 && this.t - this.wave.t > 1.1 && [this.w, this.h, this.r, this.vis, this.ask, this.done, this.bad, this.ms, this.mx, this.my].every(s => s.still)
      && [...this.bots.values()].every(bot => !(bot.wait > this.t) && !bot.cheerUntil && [bot.sx, bot.sy, bot.ss, bot.sb, bot.st].every(s => s.still));
  }
  get empty() { return this.view === 'none' && (this.top > 0 || this.h.x < .5) && this.vis.x < .02; }
  paint() {
    const T = this.t, w = Math.max(2, this.w.x), H = Math.max(0, this.h.x), r = Math.min(this.r.x, H * .5);
    for (const node of [this.clip, this.hit]) Object.assign(node.style, { width: `${w}px`, height: `${node === this.hit ? H + this.top : H}px`, marginLeft: `${-w / 2}px` }); this.clip.style.borderRadius = this.top ? `${r}px` : `0 0 ${r}px ${r}px`;
    const fade = item => { const o = clamp(item.o.x); item.node.style.opacity = o; item.node.style.visibility = o > .01 ? 'visible' : 'hidden'; };
    if (this.cur) {
      const cur = this.cur, age = T - cur.t0; fade(cur);
      if (!cur.landed) {
        cur.landed = age > .53 + cur.lines.length * .042;
        cur.lines.forEach((node, i) => { const p = clamp((age - .07 - i * .042) / .46), q = 1 - (1 - p) ** 4; Object.assign(node.style, p < 1 ? { opacity: clamp(p * 2.2), transform: `translateY(${(1 - q) * 16}px)`, filter: `blur(${((1 - q) * 7).toFixed(2)}px)` } : { opacity: '', transform: '', filter: '' }); });
      }
      if (!cur.drawn) {
        cur.drawn = age > 1.6;
        for (const run of cur.runs) { const p = cur.drawn ? 1 : clamp((age - .34 - run.dataset.i * .12) / .9), e = 1 - (1 - p) ** 3; run.style.strokeDasharray = p < 1 ? `${run.dataset.length * e} 999` : ''; run.style.opacity = p > 0 ? 1 : 0; const gap = run.parentNode.querySelector('.gap'); if (gap) gap.style.opacity = clamp((p - .7) / .3); }
      }
    }
    this.dying = this.dying.filter(old => { fade(old); if (T > old.dead) { old.node.remove(); return false; } return true; });
    for (const bot of this.bots.values()) {
      const s = Math.max(0, bot.ss.x), q = clamp(bot.sy.v / 3000, -.16, .16), lean = clamp(bot.sx.v / 60, -14, 14), style = bot.node.style, limit = Math.max(0, w / 2 - 6 - s * 46);
      if (bot.gone && (s < .02 || this.empty)) { bot.node.remove(); this.bots.delete(bot.key); continue; }
      style.visibility = s < .02 || bot.sy.x < -28 ? 'hidden' : 'visible'; style.transform = `translate(${clamp(bot.sx.x, -limit, limit)}px,${bot.sy.x}px) rotate(${lean}deg) scale(${s * (1 - q * .7)},${s * (1 + q)})`; style.zIndex = Math.round(s * 100);
      style.setProperty('--badge', Math.max(0, bot.sb.x) * (s > .18 ? Math.min(1, 20 / (36 * s)) : 0)); style.setProperty('--bi', clamp((s - .5) * 30, 0, 15)); style.setProperty('--typing', bot.state === 'working' ? clamp(bot.st.x) : 0);
      if (bot.cheerUntil && T > bot.cheerUntil) { delete bot.node.dataset.agentEnter; bot.node.querySelector('.agent-spark')?.remove(); bot.cheerUntil = 0; }
    }
    const g = this.g; this.clip.style.opacity = g ? '' : clamp(this.vis.x * 4); if (!g) { this.root.style.setProperty('--glow', this.ask.x > .5 ? '#ffa51f' : this.bad.x > .5 ? '#ff5d4d' : this.done.x > .5 ? '#52ff9e' : '#9ecbff'); return; }
    const U = this.U, k = this.scale, o = this.width / 2, reach = 112, pulse = T - this.pulse.t, live = pulse >= 0 && pulse < 1.5, wave = T - this.wave.t, waving = wave >= 0 && wave < 1.1;
    // Only the part the light can reach is shaded; the rest stays clear.
    const left = Math.max(0, Math.floor((o - w / 2 - reach) * k)), right = Math.min(this.canvas.width, Math.ceil((o + w / 2 + reach) * k)), tall = Math.min(this.canvas.height, Math.ceil((this.top + H + reach) * k));
    g.viewport(0, 0, this.canvas.width, this.canvas.height); g.scissor(left, this.canvas.height - tall, right - left, tall);
    g.uniform1f(U.uTop, this.top); if (this.top) g.uniform2f(U.uCam, this.camera[0] / 2, this.camera[1] / 2); g.uniform2f(U.uRes, this.canvas.width, this.canvas.height); g.uniform1f(U.uK, k); g.uniform3f(U.uBox, o, w, H); g.uniform1f(U.uR, r); g.uniform1f(U.uS, Math.max(.01, Math.min(7, H * .4))); g.uniform1f(U.uT, T % 1000); g.uniform1f(U.uVis, clamp(this.vis.x));
    g.uniform3f(U.uState, clamp(this.ask.x), clamp(this.done.x), clamp(this.bad.x)); g.uniform3f(U.uLead, o + this.lx.x, 0, this.lp.x);
    g.uniform4f(U.uPulse, o + this.pulse.x, this.pulse.y, live ? pulse * 520 : 0, live ? 1.1 * (1 - pulse / 1.5) ** 1.8 : 0);
    g.uniform4f(U.uWave, o + this.wave.x, this.wave.y, waving ? wave * 470 : 0, waving ? (1 - wave / 1.1) ** 1.5 * Math.min(1, wave / .04) : 0); g.uniform3f(U.uMouse, o + this.mx.x, this.my.x, clamp(this.ms.x));
    g.drawArrays(g.TRIANGLES, 0, 3);
  }
}
