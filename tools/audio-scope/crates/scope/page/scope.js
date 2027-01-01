"use strict";
// Nothing in here knows a phone: what there is, and what the stock system's name is, comes with the hello.
// Every millisecond of the last ten minutes is here, in rings; each picture is drawn anew from them. Times are seconds since
// the phone's first hello.
const $ = id => document.getElementById(id);
const el = (tag, props = {}, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids); return e; };
const KEEP = 600, BINS = KEEP * 1000, SPECTRA = KEEP * 50, BANDS = 240, FOLD = 16;
const HELLO = 0, VALUES = 2, STATE = 3, EVENT = 4, GRAPH = 5, STATS = 6, BIN = 32, SPECTRUM = 33;
const dbOf = x => x > 1e-7 ? 20 * Math.log10(x) : -140;
const show = (x, n = 1) => x == null || !Number.isFinite(x) ? "\u2013" : x.toFixed(n).replace("-", "\u2212");
const bandDb = b => b * 0.6 - 140;
const bandHz = b => 20 * 1200 ** ((b + 0.5) / BANDS);

// a colour stays with its place in the hello; an eighth and later ones are grey
const slot = k => k < 7 ? "s" + (k + 1) : "ink2";
const swatch = c => { const i = el("i"); i.style.background = `var(--${c})`; return i; };

let hello, origin = 0, sources = [], signals = [], controls = [], tracks = [], states = {}, graph = { nodes: [], links: [] }, stats = {}, events = [], history = {};
let changed = false, came = 0, live = true, span = 10, end = 0, lag = 0.05, newest = 0, offset = null, ways = [], cursor = null, dirty = true;

// ---------------------------------------------------------------- what comes in

// lowest, highest, RMS per ms, and the same of every 16 ms
class Sound {
  constructor(s) {
    Object.assign(this, s);
    this.last = -1;
    this.ch = s.channels.map(() => ({ lo: new Float32Array(BINS), hi: new Float32Array(BINS), rms: new Float32Array(BINS), lo2: new Float32Array(BINS / FOLD), hi2: new Float32Array(BINS / FOLD), pw2: new Float32Array(BINS / FOLD), bands: new Uint8Array(SPECTRA * BANDS) }));
    this.at = new Int32Array(BINS).fill(-1);
    this.at2 = new Int32Array(BINS / FOLD).fill(-1);
    this.atS = new Int32Array(SPECTRA).fill(-1);
    this.lastS = -1;
  }
  bins(t, v) {
    let k = Math.round(t * 1000);
    const c = this.ch.length;
    for (let i = 0; i + 3 * c <= v.length; i += 3 * c, k++) {
      const p = k % BINS, q = Math.floor(k / FOLD), p2 = q % (BINS / FOLD), fresh = this.at2[p2] !== q;
      if (k < 0) continue;
      // a place set anew leaves up to 3 ms out: the clock's correction, not a gap
      if (k > this.last + 1 && k <= this.last + 4) for (let g = this.last + 1; g < k; g++) {
        this.at[g % BINS] = g;
        for (const ch of this.ch) for (const a of [ch.lo, ch.hi, ch.rms]) a[g % BINS] = a[this.last % BINS];
      }
      this.at[p] = k;
      this.at2[p2] = q;
      this.ch.forEach((ch, j) => {
        const lo = v[i + 3 * j], hi = v[i + 3 * j + 1], rms = v[i + 3 * j + 2];
        ch.lo[p] = lo; ch.hi[p] = hi; ch.rms[p] = rms;
        ch.lo2[p2] = fresh ? lo : Math.min(ch.lo2[p2], lo);
        ch.hi2[p2] = fresh ? hi : Math.max(ch.hi2[p2], hi);
        ch.pw2[p2] = (fresh ? 0 : ch.pw2[p2]) + rms * rms / FOLD;
      });
      this.last = Math.max(this.last, k);
    }
  }
  spectrum(t, b) {
    const k = Math.floor(t * 50 + 0.5), p = k % SPECTRA;
    if (k < 0) return;
    this.atS[p] = k;
    this.lastS = Math.max(k, this.lastS);
    this.ch.forEach((ch, j) => ch.bands.set(b.subarray(j * BANDS, (j + 1) * BANDS), p * BANDS));
  }
  // over ms from a to b: [lowest, highest, RMS], null: nothing there
  over(j, a, b) {
    const ch = this.ch[j];
    let lo = Infinity, hi = -Infinity, pw = 0, n = 0;
    if (b - a > 4 * FOLD) {
      for (let q = Math.floor(a / FOLD), to = Math.ceil(b / FOLD); q < to; q++) {
        const p = ((q % (BINS / FOLD)) + BINS / FOLD) % (BINS / FOLD);
        if (this.at2[p] !== q) continue;
        lo = Math.min(lo, ch.lo2[p]); hi = Math.max(hi, ch.hi2[p]); pw += ch.pw2[p]; n++;
      }
    } else {
      for (let k = Math.max(0, a); k < b; k++) {
        const p = k % BINS;
        if (this.at[p] !== k) continue;
        lo = Math.min(lo, ch.lo[p]); hi = Math.max(hi, ch.hi[p]); pw += ch.rms[p] ** 2; n++;
      }
    }
    return n ? [lo, hi, Math.sqrt(pw / n)] : null;
  }
}

// some values over time, newest last
class Signal {
  constructor(s) { Object.assign(this, s); this.clear(); }
  clear() { this.t = []; this.v = this.series.map(() => []); }
  put(t, v) {
    this.t.push(t);
    this.v.forEach((a, i) => a.push(v[i]));
    if (this.t[0] < t - KEEP - 60) { const n = this.find(t - KEEP); this.t.splice(0, n); this.v.forEach(a => a.splice(0, n)); }
  }
  // the first one at or after t
  find(t) { let a = 0, b = this.t.length; while (a < b) { const m = (a + b) >> 1; if (this.t[m] < t) a = m + 1; else b = m; } return a; }
}

const text = new TextDecoder();
function take(buf) {
  const d = new DataView(buf);
  for (let at = 0; at + 16 <= buf.byteLength;) {
    const n = d.getUint32(at, true), kind = d.getUint8(at + 4), i = d.getUint16(at + 6, true), t = (Number(d.getBigInt64(at + 8, true)) - origin) / 1e9, p = at + 16;
    at = p + n;
    const floats = () => new Float32Array(buf.slice(p, p + n)), json = () => JSON.parse(text.decode(new Uint8Array(buf, p, n)));
    if (kind === HELLO) { start(json()); continue; }
    if (kind !== STATS) newest = Math.max(newest, t);
    came = Math.max(came, t);
    if (kind === BIN) sources[i]?.bins(t, floats());
    else if (kind === SPECTRUM) sources[i]?.spectrum(t, new Uint8Array(buf, p, n));
    else if (kind === VALUES) signals[i]?.put(t, floats());
    else if (kind === STATE) { const s = json(); state(t, s.key, s.value); }
    else if (kind === GRAPH) volumesChanged(t, json());
    else if (kind === EVENT) event({ ...json(), t });
    else if (kind === STATS) { stats = json(); buttons(); }
  }
  // a picture of the past stays as it is
  if (live || end > newest - 1) dirty = true;
}

function state(t, key, value) {
  const before = states[key];
  states[key] = value;
  const h = history[key] ??= [];
  h.push([t, value]);
  if (h.length > 4000) h.splice(0, 1000);
  if (key.startsWith("gain:")) {
    const c = controls.find(c => c.key === key);
    if (before !== undefined && before !== value) event({ type: "volume", level: "info", t, text: `${nameOf(c?.of)} ${c?.label}: ${show(before)} \u2192 ${show(value)} ${c?.unit ?? ""}` });
    changed = true;
  }
  if (key === "protection" && before !== undefined && before !== value) event({ type: "state", level: value === "Off" ? "error" : "info", t, text: `speaker protection: ${before} \u2192 ${value}` });
  buttons();
}

const nameOf = id => sources.find(s => s.id === id)?.name ?? id ?? "";
const nodeDb = n => n?.volumes?.length ? (n.mute ? -Infinity : dbOf(n.volumes[0])) : null;
function volumesChanged(t, g) {
  for (const n of g.nodes) {
    const b = graph.nodes.find(x => x.id === n.id && x.name === n.name), a = nodeDb(b), c = nodeDb(n);
    if (!b) { if (n.class.startsWith("Stream") && graph.nodes.length && n.name !== "audio-scope.test") event({ type: "graph", level: "info", t, text: `${n.whose} is there` }); continue; }
    if (a !== c && a != null && c != null && n.name !== "audio-scope.test") event({ type: "volume", level: "info", t, text: `${nodeName(n)}: ${a === -Infinity ? "muted" : show(a) + " dB"} \u2192 ${c === -Infinity ? "muted" : show(c) + " dB"}` });
  }
  for (const b of graph.nodes) if (b.class.startsWith("Stream") && b.name !== "audio-scope.test" && !g.nodes.some(n => n.id === b.id)) event({ type: "graph", level: "info", t, text: `${b.whose} is gone` });
  graph = g;
  changed = true;
  buttons();
}
const nodeName = n => sources.find(s => s.node && s.node === n.name)?.name ?? n.whose;

function event(e) {
  events.push(e);
  if (events.length > 3000) events.shift();
  const li = el("li", { className: e.level, title: "Show it in the graphs" }, el("time", { textContent: show(e.t, 2) + " s" }), e.text);
  li.onclick = () => { go(false); end = e.t + span / 2; dirty = true; };
  $("events").prepend(li);
  if ($("events").children.length > 300) $("events").lastChild.remove();
}

let socket;
function connect() {
  socket = new WebSocket(`ws://${location.host}/ws`);
  socket.binaryType = "arraybuffer";
  socket.onmessage = m => {
    if (typeof m.data !== "string") return take(m.data);
    const p = JSON.parse(m.data), back = performance.now();
    ways.push([back - p.pong, p.t - (p.pong + back) / 2000]);
    if (ways.length > 20) ways.shift();
    // the shortest way tells the clocks' difference best
    offset = ways.reduce((a, b) => b[0] < a[0] ? b : a)[1];
  };
  socket.onclose = () => { notice("The program on this PC isn't running, or this page was too slow for it. Trying again."); setTimeout(connect, 1000); };
  socket.onopen = () => { notice(""); ways = []; };
}
setInterval(() => { if (socket?.readyState === 1) socket.send(String(performance.now())); }, 500);
function notice(s) { $("notice").textContent = s; $("notice").hidden = !s; }

async function post(path, body) {
  const r = await fetch("/api/" + path, { method: "POST", headers: { "X-Audio-Scope": "1" }, body: JSON.stringify(body) }).then(r => r.json()).catch(e => ({ error: String(e) }));
  notice(r.error ?? "");
  return r;
}
const order = v => post("command", v);

// ---------------------------------------------------------------- set up for one phone

function start(h) {
  const same = hello && JSON.stringify([hello.origin_ns, hello.sources, hello.signals]) === JSON.stringify([h.origin_ns, h.sources, h.signals]) && socket.known;
  hello = h;
  socket.known = true;
  if (same) return;
  origin = h.origin_ns;
  sources = (h.sources ?? []).map(s => new Sound(s));
  // an output and a microphone of one device can have the same name
  for (const s of sources) if (h.sources.filter(o => o.name === s.name).length > 1) s.name += s.kind === "mic" ? ", microphone" : ", output";
  signals = (h.signals ?? []).map(s => new Signal(s));
  controls = h.controls ?? [];
  [states, history, events, newest, came] = [{}, {}, [], 0, 0];
  graph = { nodes: [], links: [] };
  $("events").replaceChildren();
  $("phone").textContent = h.phone;
  document.title = h.phone + " \u2013 audio-scope";
  setUp();
  $("spectra").replaceChildren(...sources.map(s => { s.now = new Spectrum(s); return s.now.box; }));
  const outs = sources.filter(s => s.kind === "output"), mics = sources.length > outs.length, old = $("test").source.value;
  $("test").source.replaceChildren(...outs.map(s => el("option", { value: s.id, textContent: s.name })));
  if (outs.some(s => s.id === old)) $("test").source.value = old;
  $("test").sound.querySelector("[value=clip]").hidden = !h.clip;
  if (!h.clip && $("test").sound.value === "clip") $("test").sound.value = "tone";
  // what can't have anything in it isn't shown, but named
  $("loudness").hidden = !sources.length && !controls.length;
  $("testing").hidden = !outs.length;
  $("spectrum").hidden = !sources.length;
  $("mics").hidden = !mics;
  const without = [[outs.length, "outputs"], [mics, "microphones"], [controls.length, "volume controls of the sound card"], [signals.some(s => s.group === "protection"), "data of the speaker protection"]].filter(w => !w[0]).map(w => w[1]);
  $("missing").textContent = `Not described for this phone: ${without.join(", ")}.`;
  $("missing").hidden = !without.length;
  volumes();
  buttons();
}

const css = n => getComputedStyle(document.documentElement).getPropertyValue(n).trim();
let ink = {};
function inks() { ink = Object.fromEntries(["surface", "ink", "ink2", "grid", "line", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "bad", "good", "warn"].map(k => [k, css("--" + k)])); ramp = null; dirty = true; }
matchMedia("(prefers-color-scheme: dark)").onchange = inks;

// a canvas that is as sharp as the screen
function fit(c, h) {
  const r = devicePixelRatio || 1, w = c.clientWidth;
  if (c.width !== Math.round(w * r) || c.height !== Math.round(h * r)) { c.width = Math.round(w * r); c.height = Math.round(h * r); c.style.height = h + "px"; }
  const g = c.getContext("2d", { alpha: false });
  g.setTransform(r, 0, 0, r, 0, 0);
  g.fillStyle = ink.surface;
  g.fillRect(0, 0, w, h);
  g.font = "11px system-ui, sans-serif";
  g.textBaseline = "alphabetic";
  return [g, w];
}

// ---------------------------------------------------------------- over time

// how this phone's graphs were left: heights, ways, pinned, hidden, order; by their names
let view = {};
const viewKey = () => "view " + hello.phone;
function keep() { try { localStorage.setItem(viewKey(), JSON.stringify(view)); } catch { /* full or forbidden: then only until the page is closed */ } }
function setUp(fresh = false) {
  const kept = k => { try { return JSON.parse(localStorage.getItem(k)); } catch { return null; } };
  const v = (fresh ? null : kept(viewKey())) ?? {}, list = a => Array.isArray(a) ? a : [];
  // "heights": from before there was one view for each phone
  view = { heights: v.heights ?? (fresh ? null : kept("heights")) ?? {}, ways: v.ways ?? {}, pinned: list(v.pinned), hidden: list(v.hidden), order: list(v.order) };
  tracks.forEach(t => t.watch.disconnect());
  axis?.watch.disconnect();
  $("list").replaceChildren();
  $("axis").replaceChildren();
  tracks = [];
  tracks.push(new Track("Events and streams", 40, drawStates));
  for (const s of sources) s.channels.forEach((c, j) => tracks.push(new SoundTrack(s, j)));
  for (const s of signals) tracks.push(new SignalTrack(s));
  // one that wasn't there when the order was made stays behind its neighbour
  const usual = [...tracks];
  tracks = view.order.map(n => usual.find(t => t.name === n)).filter(Boolean);
  usual.forEach((t, i) => { if (!tracks.includes(t)) tracks.splice(i ? tracks.indexOf(usual[i - 1]) + 1 : 0, 0, t); });
  $("list").append(...tracks.map(t => t.box));
  axis = new Track("Time", 22, drawAxis);
  $("axis").append(axis.box);
  shows();
  dirty = true;
}
const flip = (list, name, on) => { const i = list.indexOf(name); if (on && i < 0) list.push(name); else if (!on && i >= 0) list.splice(i, 1); };

let axis = null;
class Track {
  constructor(name, h, draw) {
    // names are the keys of what is kept
    for (let n = 2, plain = name; tracks.some(t => t.name === name); n++) name = `${plain} (${n})`;
    this.name = name;
    this.usual = h;
    this.sized = h > 50;
    this.h = this.sized && view.heights[name] || h;
    if (draw) this.draw = draw;
    this.canvas = el("canvas");
    this.canvas.setAttribute("aria-label", name);
    this.canvas.style.height = h + "px";
    this.n = el("div", { className: "n" });
    this.tools = el("div", { className: "tools" });
    this.side = el("div", {}, el("b", { textContent: name, title: name }), this.n);
    this.box = el("div", { className: "track" }, this.side, this.canvas);
    this.thin = false;
    this.judged = -1e9;
    if (this.sized) this.grip();
    this.seen = true;
    this.watch = new IntersectionObserver(e => { this.seen = e.at(-1).isIntersecting; dirty = true; });
    this.watch.observe(this.box);
    hands(this);
    if (draw === drawAxis) return;
    this.side.append(this.tools);
    this.holds();
    this.pin = el("button", { className: "own", textContent: "pin", title: "Keep it open when nothing is in it" });
    this.pin.onclick = () => this.pinned(!view.pinned.includes(name));
    const hide = el("button", { className: "own", textContent: "hide", title: "Get it back under Graphs" });
    hide.onclick = () => this.hidden(true);
    this.tools.append(...(this.sized ? [this.pin] : []), hide);
    this.pin.setAttribute("aria-pressed", view.pinned.includes(name));
    this.box.hidden = view.hidden.includes(name);
    this.box.addEventListener("click", e => { if (this.thin && !e.target.closest("button")) this.pinned(true); });
  }
  values() { return []; }
  something() { return true; }
  pinned(on) {
    flip(view.pinned, this.name, on);
    keep();
    this.pin.setAttribute("aria-pressed", on);
    if (on) this.fold(false);
    this.judged = -1e9;
  }
  hidden(on) {
    flip(view.hidden, this.name, on);
    keep();
    this.box.hidden = on;
    shows();
    dirty = true;
  }
  // thin while nothing is in it. It opens at once; it closes only live, and not under the mouse
  judge(now, resting) {
    if (!this.sized || now - this.judged < (this.thin ? 100 : 500)) return;
    this.judged = now;
    const open = view.pinned.includes(this.name) || this.something(live ? Math.min(end - span, end - 10) : end - span, end);
    if (open ? this.thin : !this.thin && resting) this.fold(!open);
  }
  fold(on) {
    if (this.thin === on) return;
    this.thin = on;
    this.box.classList.toggle("thin", on);
    this.box.title = on ? "Nothing in it now. Click: keep it open" : "";
    dirty = true;
  }
  height(h) {
    this.h = Math.round(Math.max(40, Math.min(900, h)));
    if (this.h === this.usual) delete view.heights[this.name]; else view.heights[this.name] = this.h;
    keep();
    dirty = true;
  }
  // the lower edge: drag for the height (with Shift all graphs), double click: large and back
  grip() {
    const g = el("div", { className: "grip", title: "Drag: height. With Shift: all graphs. Double click: large, and back" });
    let from = null;
    g.onpointerdown = e => { from = [e.clientY, this.h]; g.setPointerCapture(e.pointerId); e.preventDefault(); };
    g.onpointermove = e => {
      if (!from) return;
      const h = from[1] + e.clientY - from[0];
      if (e.shiftKey) tracks.filter(t => t.sized).forEach(t => t.height(h)); else this.height(h);
    };
    g.onpointerup = g.onpointercancel = () => { from = null; };
    g.ondblclick = () => this.height(this.h > this.usual * 1.5 ? this.usual : 320);
    this.box.append(g);
  }
  // the dots: drag, or arrow up and down, for the order
  holds() {
    const b = el("button", { className: "hold", title: "Drag: the order. Or arrow up and down" });
    b.setAttribute("aria-label", "Move " + this.name);
    b.onpointerdown = e => {
      e.preventDefault();
      this.box.classList.add("moving");
      const move = e => {
        const l = $("list").getBoundingClientRect();
        if (e.clientY < l.top + 24) $("list").scrollTop -= 12; else if (e.clientY > l.bottom - 24) $("list").scrollTop += 12;
        const to = tracks.find(t => { const r = t.box.getBoundingClientRect(); return !t.box.hidden && e.clientY >= r.top && e.clientY < r.bottom; });
        if (!to || to === this) return;
        // past the middle, or two of different height would change places again and again
        const r = to.box.getBoundingClientRect(), down = tracks.indexOf(to) > tracks.indexOf(this);
        if (down ? e.clientY > r.bottom - Math.min(r.height / 2, this.box.offsetHeight) : e.clientY < r.top + Math.min(r.height / 2, this.box.offsetHeight)) this.move(tracks.indexOf(to));
      };
      const over = () => { removeEventListener("pointermove", move); removeEventListener("pointerup", over); removeEventListener("pointercancel", over); this.box.classList.remove("moving"); };
      addEventListener("pointermove", move); addEventListener("pointerup", over); addEventListener("pointercancel", over);
    };
    b.onkeydown = e => {
      const by = { ArrowUp: -1, ArrowDown: 1 }[e.key];
      if (!by) return;
      e.preventDefault();
      let i = tracks.indexOf(this) + by;
      while (tracks[i]?.box.hidden) i += by;
      if (tracks[i]) { this.move(i); b.focus(); this.box.scrollIntoView({ block: "nearest" }); }
    };
    this.side.firstChild.prepend(b);
  }
  move(i) {
    const at = tracks.indexOf(this), to = tracks[i].box;
    if (i > at) to.after(this.box); else to.before(this.box);
    tracks.splice(i, 0, tracks.splice(at, 1)[0]);
    view.order = tracks.map(t => t.name);
    keep();
    shows();
    dirty = true;
  }
  // changes the page only when the words are others
  say(...words) {
    const k = words.map(w => w.key ?? w).join("|");
    if (k !== this.said) { this.said = k; this.n.replaceChildren(...words.map(w => w.key ? w.make() : w)); }
  }
}

// the list under "Graphs"
function shows() {
  const n = tracks.filter(t => t.box.hidden).length;
  $("which").textContent = n ? `Graphs, ${n} hidden` : "Graphs";
  $("shows").replaceChildren(...tracks.map(t => {
    const c = el("input", { type: "checkbox", checked: !t.box.hidden });
    c.onchange = () => t.hidden(!c.checked);
    return el("label", {}, c, t.name);
  }));
}

// A graph's ground, waves and lines are written pixel by pixel into one picture: thousands of rectangles and long paths take
// a computer without a graphics chip ten times as long.
class Pixels {
  // empty, for this canvas
  over(canvas) {
    const { width, height } = canvas;
    if (this.w !== width || this.h !== height) {
      [this.w, this.h, this.image] = [width, height, new ImageData(width, height)];
      this.px = new Uint32Array(this.image.data.buffer);
      this.lo = new Float32Array(width);
      this.hi = new Float32Array(width);
    }
    this.r = devicePixelRatio || 1;
    this.px.fill(solid(ink.surface));
    return this;
  }
  // whole lines from y to y
  band(a, b, color) { a = Math.max(0, Math.round(a)); b = Math.min(this.h, Math.round(b)); if (b > a) this.px.fill(color, a * this.w, b * this.w); }
  // one column
  bar(x, a, b, color) { for (let k = Math.max(0, a), o = k * this.w + x, to = Math.min(b, this.h); k < to; k++, o += this.w) this.px[o] = color; }
  // through n points in the page's units; at(k, p) puts x and y into p, or says false: nothing there; p.gap: not joined to the one before
  line(n, at, color, thick) {
    const { w, h, r, lo, hi, px } = this, p = [0, 0], half = thick * r / 2, full = solid(color), mix = [1, 3, 5].map(i => parseInt(color.slice(i, i + 2), 16));
    lo.fill(Infinity);
    hi.fill(-Infinity);
    let pen = false, x0 = 0, y0 = 0;
    for (let k = 0; k < n; k++) {
      if (!at(k, p)) { pen = false; continue; }
      if (p.gap) p.gap = pen = false;
      const x = p[0] * r, y = p[1] * r;
      // where it goes through each column; the columns reach over by what makes a steep line as thick as a flat one
      const slope = pen && x > x0 ? (y - y0) / (x - x0) : 0, more = Math.max(0, half * Math.abs(slope) / Math.hypot(1, slope) - 0.5), from = pen ? x0 : x;
      for (let c = Math.max(0, Math.floor(from - more)), to = Math.min(w - 1, Math.floor(x + more)); c <= to; c++) {
        const a = pen ? y0 + (Math.min(x, Math.max(c - more, x0)) - x0) * slope : y, b = pen ? y0 + (Math.max(x0, Math.min(c + 1 + more, x)) - x0) * slope : y;
        if (a < lo[c]) lo[c] = a; if (b < lo[c]) lo[c] = b;
        if (a > hi[c]) hi[c] = a; if (b > hi[c]) hi[c] = b;
      }
      [pen, x0, y0] = [true, x, y];
    }
    for (let x = 0; x < w; x++) {
      if (lo[x] > hi[x]) continue;
      const a = Math.max(0, lo[x] - half), b = Math.min(h, hi[x] + half);
      for (let k = Math.floor(a), o = k * w + x; k < b; k++, o += w) {
        const part = Math.min(k + 1, b) - Math.max(k, a);
        if (part >= 0.999) { px[o] = full; continue; }
        const was = px[o];
        let c = 255 << 24;
        for (let i = 0; i < 3; i++) { const v = was >> 8 * i & 255; c |= Math.round(v + (mix[i] - v) * part) << 8 * i; }
        px[o] = c >>> 0;
      }
    }
  }
  show(g) { g.putImageData(this.image, 0, 0); }
}
const pixels = new Pixels();

const x2t = (x, w) => end - span + x / w * span;
const t2x = (t, w) => (t - end + span) / span * w;

// readable on top of what is drawn
function words(g, s, x, y) {
  g.strokeStyle = ink.surface; g.lineWidth = 3; g.lineJoin = "round"; g.strokeText(s, x, y);
  g.fillStyle = ink.ink2; g.fillText(s, x, y);
}
function marks(g, w, h) {
  for (const e of events) {
    if (e.t < end - span || e.t > end) continue;
    g.fillStyle = e.level === "error" ? ink.bad : e.type === "mark" ? ink.ink : ink.line;
    g.fillRect(Math.round(t2x(e.t, w)), 0, e.level === "error" || e.type === "mark" ? 2 : 1, h);
  }
}
function cross(g, w, h) {
  if (cursor == null) return;
  g.fillStyle = ink.ink2;
  g.fillRect(Math.round(t2x(cursor, w)), 0, 1, h);
}

// below that an output has only its own rounding noise: -100 dBFS
const SILENT = 1e-5;
const WAYS = ["wave", "level", "frequencies"];
class SoundTrack extends Track {
  constructor(s, j) {
    super(`${s.name}, ${s.channels[j]}`, 56);
    Object.assign(this, { s, j, cols: [], way: Math.max(0, WAYS.indexOf(view.ways[this.name])), full: 1 });
    const size = () => { this.usual = this.way ? 90 : 56; this.h = view.heights[this.name] ?? this.usual; };
    size();
    const b = el("button", { className: "way", textContent: WAYS[this.way], title: "Change between waveform, level and frequencies over time" });
    b.onclick = () => { this.way = (this.way + 1) % 3; b.textContent = view.ways[this.name] = WAYS[this.way]; keep(); size(); dirty = true; };
    this.tools.prepend(b);
    this.color = slot(j);
  }
  something(a, b) { const v = this.s.over(this.j, Math.floor(a * 1000), Math.ceil(b * 1000)); return !!v && Math.max(v[1], -v[0]) > SILENT; }
  draw() {
    const [g, w] = fit(this.canvas, this.h);
    if (this.way === 2) this.frequencies(g, w); else this.shape(g, w);
    marks(g, w, this.h);
    cross(g, w, this.h);
  }
  shape(g, w) {
    // one column for each pixel, on a grid of time that stands still, so that nothing flickers while it moves
    const { s, j, h, cols } = this, W = this.canvas.width, per = span * 1000 / W, from = Math.round((end - span) * 1000 / per);
    let most = 0;
    cols.length = W;
    for (let i = 0; i < W; i++) {
      const a = Math.floor((from + i) * per), v = cols[i] = s.over(j, a, Math.max(a + 1, Math.floor((from + i + 1) * per)));
      if (v) most = Math.max(most, v[1], -v[0]);
    }
    this.clipped = most >= 0.9999;
    const p = pixels.over(this.canvas), H = p.h;
    if (this.way === 0) {
      // as large as it fits, in steps of 6 dB, and the same for all channels
      (s.most ??= [])[j] = most;
      const all = Math.max(...s.most.filter(Number.isFinite));
      if (all > this.full || all < this.full / 2.2) this.full = Math.min(1, Math.max(2 ** Math.ceil(Math.log2(Math.max(all, 1e-6))), 2 ** -12));
      const part = v => Math.max(-1, Math.min(1, v / this.full)), m = H >> 1, room = m - 2;
      p.band(m, m + 1, solid(ink.grid));
      if (span * 1000 < w / 12 && !live && cols.some(Boolean) && this.samples(p, w, v => h / 2 - part(v) * (h / 2 - 2))) { p.show(g); this.scale(g); return; }
      const strong = solid(ink[this.color]), pale = solid(ink[this.color], 0.45), red = solid(ink.bad);
      for (let x = 0; x < W; x++) {
        const v = cols[x];
        if (!v) continue;
        const a = m - Math.round(part(v[1]) * room), r = Math.round(part(v[2]) * room);
        p.bar(x, a, Math.max(a + 1, m - Math.round(part(v[0]) * room)), pale);
        p.bar(x, m - r, m + r, strong);
        if (v[1] >= 0.9999 || -v[0] >= 0.9999) { p.bar(x, 0, 5, red); if (x + 1 < W) p.bar(x + 1, 0, 5, red); }
      }
      p.show(g);
      this.scale(g);
    } else {
      const y = v => h - 2 - (Math.max(-90, dbOf(v)) + 90) / 90 * (h - 6), r = p.r;
      for (const d of [-60, -30, 0]) p.band(y(10 ** (d / 20)) * r, y(10 ** (d / 20)) * r + 1, solid(ink.grid));
      const line = (f, thick, color) => p.line(W, (i, at) => { const v = cols[i]; if (!v) return false; at[0] = (i + 0.5) / r; at[1] = y(f(v)); return true; }, color, thick);
      line(v => Math.max(v[1], -v[0]), 1, hex(solid(ink[this.color], 0.55)));
      line(v => v[2], 2, ink[this.color]);
      p.show(g);
      for (const d of [-60, -30, 0]) words(g, show(d, 0) + (d ? "" : " dBFS, thin: peak, thick: RMS"), 4, y(10 ** (d / 20)) + (d ? -2 : 11));
    }
  }
  scale(g) { words(g, `edge: ${show(dbOf(this.full), 0)} dBFS`, 4, 11); }
  // the samples themselves, asked for when it stands still
  samples(p, w, y) {
    const from = end - span, k = `${this.s.id} ${from.toFixed(4)} ${span}`;
    const f = this.s.fine;
    if (f?.k !== k) {
      if (!this.s.asked) {
        this.s.asked = true;
        fetch(`/api/raw?source=${encodeURIComponent(this.s.id)}&from=${Math.max(0, from)}&seconds=${Math.min(10, span)}`).then(r => r.arrayBuffer()).then(b => {
          const u = new Uint8Array(b), cut = u.indexOf(10), head = JSON.parse(text.decode(u.subarray(0, cut)));
          if (!head.error) this.s.fine = { ...head, k, v: new Int16Array(b.slice(cut + 1)) };
        }).finally(() => { this.s.asked = false; dirty = true; });
      }
      return false;
    }
    const n = f.channels;
    p.line(f.v.length / n, (i, at) => { at[0] = t2x(f.from + i / f.rate, w); at[1] = y(f.v[i * n + this.j] / 32768); return true; }, ink[this.color], 1.5);
    return true;
  }
  frequencies(g, w) {
    const { s, j, h } = this, r = devicePixelRatio || 1, W = Math.max(1, Math.round(w * r)), ch = s.ch[j], colors = ramps();
    if (this.bands?.width !== W) { this.bands = new ImageData(W, BANDS); this.own = new OffscreenCanvas(W, BANDS); }
    const px = new Uint32Array(this.bands.data.buffer), none = colors[0];
    for (let x = 0; x < W; x++) {
      const k = Math.floor(x2t(x / r, w) * 50), near = k >= 0 && s.atS[k % SPECTRA] !== k ? k + 1 : k, p = Math.max(0, near) % SPECTRA, there = near >= 0 && s.atS[p] === near;
      for (let b = 0, o = x + (BANDS - 1) * W; b < BANDS; b++, o -= W) px[o] = there ? colors[ch.bands[p * BANDS + b]] : none;
    }
    this.own.getContext("2d").putImageData(this.bands, 0, 0);
    g.imageSmoothingEnabled = false;
    g.drawImage(this.own, 0, 0, w, h);
    g.fillStyle = ink.ink;
    for (const hz of [100, 1000, 10000]) { const y = h - Math.log(hz / 20) / Math.log(1200) * h; g.fillRect(0, y, 5, 1); g.fillText(hz < 1000 ? hz + " Hz" : hz / 1000 + " kHz", 8, y + 4); }
    g.fillText("\u2212100 to 0 dBFS, light to strong", 60, 11);
  }
  label(t) {
    const k = Math.floor(t * 1000), v = this.s.over(this.j, k - 50, k + 50);
    const heard = states["listen:" + this.s.id];
    const line = live && heard != null && heard !== "on" && !hello.simulated ? `not listening: ${heard}` : !v ? "nothing there" : v[1] === 0 && v[0] === 0 ? "silent (zeros)" : `peak ${show(dbOf(Math.max(v[1], -v[0])))}  RMS ${show(dbOf(v[2]))} dBFS`;
    this.say(line, ...(this.clipped && !this.thin ? [{ key: "clip", make: () => el("span", { className: "clip", textContent: "  \u2715 clipped" }) }] : []));
  }
  values(t) {
    const k = Math.floor(t * 1000), per = Math.max(1, Math.round(span * 1000 / (this.canvas.clientWidth || 1000)));
    const v = this.s.over(this.j, k - per, k + per);
    return v ? [[this.color, `${show(dbOf(Math.max(v[1], -v[0])))} peak, ${show(dbOf(v[2]))} RMS dBFS`]] : [];
  }
}

// a colour as one number for a picture's data; a paler one is mixed with the ground
function solid(hex, part = 1) {
  const [a, b] = [ink.surface, hex].map(h => [1, 3, 5].map(i => parseInt(h.slice(i, i + 2), 16))), c = a.map((x, i) => Math.round(x + (b[i] - x) * part));
  return (255 << 24 | c[2] << 16 | c[1] << 8 | c[0]) >>> 0;
}
const hex = c => "#" + [0, 8, 16].map(i => (c >> i & 255).toString(16).padStart(2, "0")).join("");
let ramp = null;
function ramps() {
  if (ramp) return ramp;
  const dark = matchMedia("(prefers-color-scheme: dark)").matches;
  const stops = (dark ? ["191919", "0e3d7e", "1757ac", "257de0", "6aabf1", "cce3fd"] : ["ffffff", "cce3fd", "84b9f3", "338ced", "2370cd", "0e3d7e"]).map(h => [0, 2, 4].map(i => parseInt(h.slice(i, i + 2), 16)));
  ramp = new Uint32Array(256);
  for (let b = 0; b < 256; b++) {
    const x = Math.max(0, Math.min(1, (bandDb(b) + 100) / 100)) * (stops.length - 1), i = Math.min(stops.length - 2, Math.floor(x));
    const c = [0, 1, 2].map(k => Math.round(stops[i][k] + (stops[i + 1][k] - stops[i][k]) * (x - i)));
    ramp[b] = (255 << 24 | c[2] << 16 | c[1] << 8 | c[0]) >>> 0;
  }
  return ramp;
}

// the graph with the same coil's warmth: of those with the same output, the one whose name begins most alike
function warmer(s) {
  const alike = o => { let i = 0; while (i < s.name.length && s.name[i] === o.name[i]) i++; return i; };
  return signals.filter(o => o !== s && o.of === s.of && o.series[0] === "warmer").sort((a, b) => alike(b) - alike(a))[0];
}
const tidy = (lo, hi) => { const raw = (hi - lo) / 3 || 1, m = 10 ** Math.floor(Math.log10(raw)); return [1, 2, 5, 10].map(k => k * m).find(k => k >= raw * 0.999); };
class SignalTrack extends Track {
  constructor(s) {
    super(s.name, 74);
    this.s = s;
    this.far = true;
    if (!s.limits?.length) return;
    const b = el("button", { className: "way", textContent: "with limit", title: "The scale reaches to the limit, or follows the values" });
    b.onclick = () => { this.far = !this.far; b.textContent = this.far ? "with limit" : "values only"; this.lo = this.hi = null; dirty = true; };
    this.tools.prepend(b);
  }
  // values of an output that is silent are rest and noise, unless the amplifier itself measures something
  something(a, b) {
    const { s } = this, to = s.find(b), o = sources.find(o => o.id === s.of), rest = { V: 0.05, A: 0.005, dBFS: -80 }[s.unit];
    let i = s.find(a), hi = -Infinity;
    for (; i < to; i++) for (const v of s.v) if (v[i] > hi || Number.isFinite(v[i]) && hi === -Infinity) hi = v[i];
    if (hi === -Infinity) return false;
    if (rest != null) return hi > rest;
    return !o || o.kind !== "output" || o.ch.some((c, j) => { const v = o.over(j, Math.floor(a * 1000), Math.ceil(b * 1000)); return v && Math.max(v[1], -v[0]) > SILENT; });
  }
  // the marks as numbers of this graph
  limits() {
    return (this.s.limits ?? []).flatMap(m => {
      if (m.value != null) return [m];
      // a resistance: what the coil had at first, warmed up
      const w = this.warmer ??= warmer(this.s), r = this.s.v[0], d = w?.v[0];
      for (let i = r.length - 1; d && i >= 0; i--) if (Number.isFinite(r[i]) && Number.isFinite(d[i])) return [{ ...m, value: r[i] / (1 + 0.0039 * d[i]) * (1 + 0.0039 * m.warm) }];
      return [];
    });
  }
  draw() {
    const [g, w] = fit(this.canvas, this.h), { s, h } = this, a = Math.max(0, s.find(end - span) - 1), b = Math.min(s.t.length, s.find(end) + 1), t = s.t, p = pixels.over(this.canvas), { r } = p;
    let lo = Infinity, hi = -Infinity;
    for (const v of s.v) for (let i = a; i < b; i++) { const x = v[i]; if (Number.isFinite(x)) { if (x < lo) lo = x; if (x > hi) hi = x; } }
    const limits = this.limits();
    if (this.far && lo <= hi) for (const m of limits) { lo = Math.min(lo, m.value); hi = Math.max(hi, m.value); }
    if (lo <= hi) {
      if (["V", "A", "ms", "per second"].includes(s.unit)) lo = Math.min(0, lo);
      const least = { ohm: 2, degrees: 10, dB: 6, dBFS: 30, V: 0.1, A: 0.02 }[s.unit] ?? 1;
      if (hi - lo < least) { const m = (hi + lo) / 2; [lo, hi] = lo === 0 ? [0, least] : [m - least / 2, m + least / 2]; }
      // slowly to a tighter scale, at once to a wider one
      this.lo = this.lo == null || lo < this.lo || !live ? lo : this.lo + (lo - this.lo) * 0.03;
      this.hi = this.hi == null || hi > this.hi || !live ? hi : this.hi + (hi - this.hi) * 0.03;
      const y = v => h - 6 - (v - this.lo) / (this.hi - this.lo) * (h - 14), step = tidy(this.lo, this.hi);
      const edge = m => Math.max(0, Math.min(h, y(m.value)));
      // beyond the limit the ground is red; one outside the scale is named at the edge
      for (const m of limits) if (m.side === "below") p.band(edge(m) * r, p.h, solid(ink.bad, 0.1)); else p.band(0, edge(m) * r, solid(ink.bad, 0.1));
      for (let v = Math.ceil(this.lo / step) * step; v <= this.hi; v += step) p.band(y(v) * r, y(v) * r + 1, solid(ink.grid));
      s.v.forEach((v, i) => {
        let before = null;
        p.line(b - a, (k, at) => {
          k += a;
          // nothing for a second: a gap
          if (!Number.isFinite(v[k])) return false;
          at.gap = before != null && t[k] - before >= 1;
          before = t[k];
          at[0] = t2x(t[k], w); at[1] = y(v[k]);
          return true;
        }, ink[slot(i)], 2);
      });
      p.show(g);
      for (const m of limits) {
        const at = y(m.value);
        if (at >= 0 && at <= h) { g.strokeStyle = ink.bad; g.lineWidth = 1.5; g.setLineDash([6, 4]); g.beginPath(); g.moveTo(0, at); g.lineTo(w, at); g.stroke(); g.setLineDash([]); }
      }
      for (let v = Math.ceil(this.lo / step) * step; v <= this.hi; v += step) words(g, show(v, Math.max(0, -Math.floor(Math.log10(step) + 1e-9))), 4, Math.max(11, y(v) - 2));
    }
    if (lo <= hi) for (const m of limits) {
      const at = h - 6 - (m.value - this.lo) / (this.hi - this.lo) * (h - 14), s = `${at < 0 ? "\u2191 " : at > h ? "\u2193 " : ""}${m.name} ${show(m.value)} ${this.s.unit}`;
      words(g, s, w - g.measureText(s).width - 6, Math.max(11, Math.min(h - 4, at + 13)));
    }
    marks(g, w, h);
    cross(g, w, h);
  }
  near(t) { const { s } = this, i = Math.min(s.t.length - 1, s.find(t)); return i >= 0 && Math.abs(s.t[i] - t) < Math.max(1, span / 200) ? i : -1; }
  label(t) {
    if (this.thin) return this.say("nothing now");
    const i = this.near(t), { s } = this;
    this.say(...s.series.flatMap((name, k) => [{ key: "i" + k, make: () => swatch(slot(k)) }, `${s.series.length > 1 ? name + " " : ""}${show(i < 0 ? null : s.v[k][i], ["A", "V"].includes(s.unit) ? 3 : 1)}  `]), s.unit ?? "");
  }
  values(t) { const i = this.near(t); return i < 0 ? [] : this.s.series.map((n, k) => [slot(k), `${n} ${show(this.s.v[k][i], 3)} ${this.s.unit ?? ""}`]); }
}

// what each stream and the protection are doing, and the marks' notes
function drawStates() {
  const rows = Object.keys(history).filter(k => k.startsWith("pcm:") || k === "protection");
  const need = 16 + 14 * rows.length + (rows.length ? 0 : 6);
  if (this.h !== need) this.h = need;
  const [g, w] = fit(this.canvas, this.h);
  rows.forEach((k, r) => {
    const h = history[k], y = 15 + r * 14;
    h.forEach(([t, v], i) => {
      const a = Math.max(0, t2x(t, w)), b = Math.min(w, i + 1 < h.length ? t2x(h[i + 1][0], w) : w);
      if (b <= 0 || a >= w) return;
      const good = v === "RUNNING" || v === "Active", bad = v === "XRUN" || v === "Off";
      g.fillStyle = good ? ink.good : bad ? ink.bad : ink.grid;
      g.globalAlpha = good ? 0.35 : 1;
      g.fillRect(a, y, Math.max(1, b - a), 12);
      g.globalAlpha = 1;
      g.fillStyle = ink.ink;
      const s = `${k === "protection" ? "speaker protection" : nameOf(k.slice(4))}: ${String(v).toLowerCase()}`;
      if (b - a > g.measureText(s).width + 8) g.fillText(s, a + 4, y + 10);
    });
  });
  marks(g, w, this.h);
  let free = 0;
  for (const e of events) {
    const x = t2x(e.t, w);
    if (x < 0 || x > w || !(e.level === "error" || ["mark", "test", "volume"].includes(e.type)) || x < free) continue;
    const s = e.text.length > 46 ? e.text.slice(0, 45) + "\u2026" : e.text;
    g.fillStyle = e.level === "error" ? ink.bad : ink.ink;
    g.fillText(s, x + 4, 11);
    free = x + g.measureText(s).width + 12;
  }
  cross(g, w, this.h);
}
function drawAxis() {
  const [g, w] = fit(this.canvas, this.h), step = tidy(0, span / 2.5);
  g.fillStyle = ink.ink2;
  for (let t = Math.ceil((end - span) / step) * step; t <= end; t += step) {
    const x = t2x(t, w);
    g.fillRect(x, 0, 1, 5);
    if (x > 16 && x < w - 24) { g.textAlign = "center"; g.fillText(show(t, Math.max(0, -Math.floor(Math.log10(step) + 1e-9))) + " s", x, 17); g.textAlign = "left"; }
  }
}

function go(on) { live = on; $("live").setAttribute("aria-pressed", on); $("live").textContent = on ? "Live" : "Paused"; dirty = true; }
function zoom(by, at = 1) {
  const t = end - span + at * span, was = span;
  span = Math.min(KEEP, Math.max(0.005, span * by));
  if (!live) end = t + (end - t) * span / was;
  const s = $("span"), known = [...s.options].find(o => Math.abs(o.value / span - 1) < 0.01);
  s.querySelector(".own")?.remove();
  if (known) s.value = known.value; else s.append(el("option", { className: "own", value: span, textContent: span < 1 ? `${show(span * 1000, 0)} ms` : `${show(span)} s`, selected: true }));
  dirty = true;
}
function hands(track) {
  const c = track.canvas;
  let from = null;
  c.onwheel = e => {
    if (e.ctrlKey || e.metaKey) return;
    e.preventDefault();
    const at = e.offsetX / c.clientWidth;
    if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) { go(false); end += (e.deltaX || e.deltaY) / 1000 * span; } else zoom(1.0015 ** e.deltaY, live ? 1 : at);
    dirty = true;
  };
  c.onpointerdown = e => { from = [e.clientX, end]; c.setPointerCapture(e.pointerId); };
  c.onpointermove = e => {
    if (from && Math.abs(e.clientX - from[0]) > 3) { if (live) { from[1] = end; go(false); } end = from[1] - (e.clientX - from[0]) / c.clientWidth * span; }
    cursor = x2t(e.offsetX, c.clientWidth);
    pointer = [e.clientX, e.clientY, track, e.offsetX / c.clientWidth];
    dirty = true;
  };
  c.onpointerup = c.onpointercancel = () => { from = null; };
  c.onpointerleave = () => { cursor = pointer = null; $("tip").hidden = true; dirty = true; };
  c.ondblclick = () => go(true);
}
let pointer = null;
function tip() {
  if (!pointer) return;
  const [x, y, track] = pointer, near = events.filter(e => Math.abs(e.t - cursor) < span * 0.004).slice(-3), t = $("tip");
  t.replaceChildren(el("div", { textContent: `${show(cursor, span < 1 ? 4 : 2)} s` }), ...track.values(cursor).map(([c, s]) => el("div", {}, swatch(c), s)), ...near.map(e => el("div", { textContent: e.text })));
  t.hidden = false;
  t.style.left = Math.min(x + 14, innerWidth - t.offsetWidth - 8) + "px";
  t.style.top = Math.min(y + 14, innerHeight - t.offsetHeight - 8) + "px";
}

// ---------------------------------------------------------------- now

class Spectrum {
  constructor(s) {
    this.s = s;
    this.canvas = el("canvas");
    this.canvas.style.height = "96px";
    this.canvas.setAttribute("aria-label", s.name + ", spectrum now");
    const keys = s.channels.map((c, j) => el("span", {}, swatch(slot(j)), c));
    this.box = el("div", { className: "key" }, el("b", { textContent: s.name + "  " }), ...keys, el("em", { className: "none", textContent: "nothing now" }), this.canvas);
    this.seen = true;
    new IntersectionObserver(e => { this.seen = e.at(-1).isIntersecting; }).observe(this.box);
    this.canvas.onpointermove = e => { this.x = e.offsetX; this.where = [e.clientX, e.clientY]; dirty = true; };
    this.canvas.onpointerleave = () => { this.x = null; $("tip").hidden = true; dirty = true; };
  }
  draw(at, now) {
    const { s } = this;
    if (now - (this.judged ?? -1e9) > 200) {
      this.judged = now;
      this.box.classList.toggle("thin", this.thin = this.x == null && !s.ch.some((c, j) => { const v = s.over(j, Math.floor((at - 3) * 1000), Math.ceil(at * 1000)); return v && Math.max(v[1], -v[0]) > SILENT; }));
    }
    if (this.thin || !this.seen) return;
    const newest = `${s.lastS} ${at === end ? "" : at} ${this.x} ${this.canvas.clientWidth} ${ink.surface}`;
    if (newest === this.drawn) return;
    this.drawn = newest;
    const h = 96, [g, w] = fit(this.canvas, h), y = d => h - 14 - (Math.max(-110, Math.min(0, d)) + 110) / 110 * (h - 18), x = b => (b + 0.5) / BANDS * w;
    g.fillStyle = ink.grid;
    for (const d of [-90, -60, -30, 0]) g.fillRect(0, y(d), w, 1);
    g.fillStyle = ink.ink2;
    for (const d of [-60, -30]) g.fillText(show(d, 0) + (d === -30 ? " dBFS" : ""), 2, y(d) - 2);
    for (const hz of [100, 1000, 10000]) { const p = Math.log(hz / 20) / Math.log(1200) * w; g.fillRect(p, h - 14, 1, 4); g.fillText(hz < 1000 ? "100 Hz" : hz / 1000 + " kHz", p + 3, h - 3); }
    let k = Math.min(s.lastS, Math.floor(at * 50));
    while (k > 0 && s.atS[k % SPECTRA] !== k && k > at * 50 - 10) k--;
    if (k < 0 || s.atS[k % SPECTRA] !== k || k < at * 50 - 15) return;
    s.ch.forEach((ch, j) => {
      g.strokeStyle = ink[slot(j)]; g.lineWidth = 1.5; g.beginPath();
      for (let b = 0; b < BANDS; b++) { const v = y(bandDb(ch.bands[k % SPECTRA * BANDS + b])); b ? g.lineTo(x(b), v) : g.moveTo(x(b), v); }
      g.stroke();
    });
    if (this.x != null) {
      const b = Math.max(0, Math.min(BANDS - 1, Math.floor(this.x / w * BANDS)));
      g.fillStyle = ink.ink2; g.fillRect(this.x, 0, 1, h - 14);
      const t = $("tip");
      t.replaceChildren(el("div", { textContent: `${show(bandHz(b), 0)} Hz` }), ...s.ch.map((ch, j) => el("div", {}, swatch(slot(j)), `${s.channels[j]} ${show(bandDb(ch.bands[k % SPECTRA * BANDS + b]))} dBFS`)));
      t.hidden = false;
      t.style.left = Math.min(this.where[0] + 14, innerWidth - t.offsetWidth - 8) + "px";
      t.style.top = this.where[1] + 14 + "px";
    }
  }
}

// a mark for the stock system's value: it carries the name the hello gives that system, or says so itself
const isReference = m => m.reference === true || hello.reference != null && m.name === hello.reference;

// one stage of the way: a rail with where it is, and fixed marks for the stock system's value and our limit
function stage(name, value, unit, range, list, slider) {
  // no list: a program's own volume, which another system doesn't have
  const alone = !list;
  list ??= [];
  unit ??= "";
  const known = list.filter(m => m.value != null);
  if (!range || !(range[1] > range[0])) { const all = [0, ...known.map(m => m.value), ...(Number.isFinite(value) ? [value] : [])]; range = [Math.min(...all), Math.max(...all)]; if (range[0] === range[1]) range[1]++; }
  const at = v => Math.max(0, Math.min(100, (v - range[0]) / (range[1] - range[0]) * 100));
  const scale = el("div", { className: "scale" });
  if (slider) scale.append(slider);
  else {
    const now = el("div", { className: "now" });
    now.style.width = at(value ?? range[0]) + "%";
    scale.append(el("div", { className: "rail" }), now);
  }
  const use = m => m.use ? `, ${m.use}` : "";
  for (const m of [...known].sort((a, b) => a.value - b.value)) {
    const p = at(m.value), tick = el("div", { className: "m" + (isReference(m) ? "" : " limit"), title: m.source ?? "" }), word = el("div", { className: "t", textContent: `${m.name}${use(m)} ${show(m.value, Number.isInteger(m.value) ? 0 : 1)}`, title: m.source ?? "" });
    tick.style.left = `calc(${p}% - ${p > 50 ? 2 : 0}px)`;
    word.at = p / 100;
    scale.append(tick, word);
  }
  const said = [value == null ? "not known" : value === -Infinity ? "muted" : `now ${show(value)} ${unit}`.trim()], ours = list.filter(isReference);
  for (const m of ours.filter(m => m.value != null)) if (value != null && value !== -Infinity) {
    const d = value - m.value;
    said.push(Math.abs(d) < 0.05 ? `as ${m.name}${use(m)}` : `${show(Math.abs(d))} ${unit} ${d < 0 ? "below" : "above"} ${m.name}${use(m)}`);
  }
  for (const m of ours.filter(m => m.value == null)) said.push(`${m.name}${use(m)}: unknown${m.source && m.source !== "unknown" ? ` (${m.source})` : ""}`);
  if (!alone && !ours.length && hello.reference) said.push(`${hello.reference}: unknown`);
  return el("div", { className: "stage" }, el("div", { className: "name", textContent: name }), scale, el("div", { className: "said", textContent: said.join("; ") }));
}

// the marks' words under them, inside the box, on more lines where they would meet
function placeWords() {
  const all = [...$("volumes").querySelectorAll(".scale")].map(s => [s, s.clientWidth, [...s.querySelectorAll(".t")].map(t => [t, Math.ceil(t.getBoundingClientRect().width), t.offsetHeight])]);
  for (const [scale, width, words] of all) {
    const there = [];
    for (const [t, w, h] of words) {
      const left = Math.max(0, Math.min(width - w, t.at > 0.5 ? t.at * width - w : t.at * width));
      let top = 16;
      for (let o; (o = there.find(o => left < o[0] + o[2] + 6 && o[0] < left + w + 6 && top < o[1] + o[3] && o[1] < top + h));) top = o[1] + o[3];
      there.push([left, top, w, h]);
      t.style.left = left + "px"; t.style.top = top + "px";
    }
    scale.style.height = Math.max(18, ...there.map(o => o[1] + o[3] + 2)) + "px";
  }
}
let wide = 0;
new ResizeObserver(e => { const w = e[0].contentRect.width; if (w !== wide) { wide = w; placeWords(); } }).observe($("volumes"));

// a setting with named values: one button each; the next test sound starts quietly
function choice(c) {
  const row = el("div", { className: "choice" });
  c.choices.forEach((name, i) => {
    const b = el("button", { type: "button", textContent: name });
    b.setAttribute("aria-pressed", states[c.key] === i);
    b.onclick = () => { $("test").db.value = -45; $("test").db.oninput(); order({ do: "choose", control: c.name, value: i }); };
    row.append(b);
  });
  return el("div", { className: "stage" }, el("div", { className: "name", textContent: c.label }), row);
}

let holding = false, cardOpen = null;
function volumes() {
  if (!hello || holding) return;
  changed = false;
  const setting = c => c.choices?.length ? choice(c) : stage(c.label ?? c.name, states[c.key], c.unit, c.range, c.marks);
  const boxes = sources.map(s => {
    const node = s.node ? graph.nodes.find(n => n.name === s.node) : null, all = [];
    const near = graph.links.flatMap(([a, b]) => b === node?.id ? [a] : a === node?.id ? [b] : []);
    for (const n of graph.nodes.filter(n => near.includes(n.id) && n.name !== "audio-scope.test")) all.push(stage(n.whose + (n.media ? ` (${n.media})` : ""), nodeDb(n), "dB", [-60, 0], null));
    if (node) {
      let slider = null;
      if (s.kind === "output") {
        slider = el("input", { type: "range", min: -60, max: 0, step: 0.5, value: Math.max(-60, dbOf(node.volumes?.[0] ?? 0)), title: "This output's volume" });
        slider.setAttribute("aria-label", s.name + ", volume");
        slider.onpointerdown = () => { holding = true; };
        slider.oninput = () => { clearTimeout(slider.wait); slider.wait = setTimeout(() => order({ do: "volume", source: s.id, value: 10 ** (slider.value / 20) }), 60); };
        slider.onchange = () => { setTimeout(() => { holding = false; volumes(); }, 400); };
      }
      all.push(stage("PipeWire, volume of the " + (s.kind === "mic" ? "microphones" : "output"), nodeDb(node), "dB", [-60, 0], s.marks ?? [], slider));
    }
    all.push(...controls.filter(c => c.of === s.id).map(setting));
    return el("div", { className: "o" }, el("b", { textContent: s.name }), ...(all.length ? all : [el("div", { className: "said", textContent: "not there" })]));
  });
  // what belongs to no output or microphone; many of them only when asked for
  const rest = controls.filter(c => !sources.some(s => s.id === c.of));
  if (rest.length) {
    const d = el("details", { className: "o", open: cardOpen ?? rest.length <= 8 }, el("summary", { textContent: `Sound card, ${rest.length} controls` }), ...rest.map(setting));
    d.ontoggle = () => { cardOpen = d.open; placeWords(); };
    boxes.push(d);
  }
  $("volumes").replaceChildren(...boxes);
  placeWords();
}

function buttons() {
  if (!hello) return;
  const muted = graph.nodes.some(n => n.mute && sources.some(s => s.kind === "output" && s.node === n.name));
  $("stop").textContent = muted ? "Outputs on again" : "STOP";
  $("stop").classList.toggle("silent", muted);
  $("mics").setAttribute("aria-pressed", !!stats.mics);
}
$("live").onclick = () => go(!live);
$("span").onchange = () => { zoom(+$("span").value / span, 1); };
// the time is that of the key or click, not of the finished note
let markAt = 0;
$("mark").onclick = () => { if (!hello || $("note").open) return; markAt = live ? newest : cursor ?? end - span / 2; $("note").querySelector("input").value = ""; $("note").returnValue = ""; $("note").show(); $("note").querySelector("input").focus(); };
$("note").onclose = () => { if ($("note").returnValue === "set") post("mark", { note: $("note").querySelector("input").value || "mark", t: markAt }); };
const panel = (b, d) => { $(b).onclick = () => { if ($(d).open) $(d).close(); else { for (const o of document.querySelectorAll("dialog[open]")) o.close(); $(d).show(); } $(b).setAttribute("aria-expanded", $(d).open); }; $(d).onclose = () => $(b).setAttribute("aria-expanded", false); };
panel("helps", "help");
panel("which", "shown");
for (const b of document.querySelectorAll("dialog .close")) b.onclick = () => b.closest("dialog").close();
$("usual").onclick = () => { setUp(true); keep(); };
$("mics").onclick = () => order({ do: "mics", page: true, on: !stats.mics });
$("log").onclick = () => post("log", { on: $("log").getAttribute("aria-pressed") !== "true" }).then(logged);
$("record").onclick = () => post("record", { on: $("record").getAttribute("aria-pressed") !== "true" }).then(logged);
// STOP doesn't wait for anything, and works again and again
$("stop").onclick = () => order({ do: $("stop").classList.contains("silent") ? "unmute" : "stop" });
$("quiet").onclick = () => order({ do: "quiet" });
$("test").db.oninput = () => { $("test").shown.value = show(+$("test").db.value, 0) + " dB"; };
// another output or sound starts quietly again
$("test").source.onchange = $("test").sound.onchange = () => { $("test").db.value = -45; $("test").db.oninput(); };
$("test").onsubmit = e => { e.preventDefault(); const f = $("test"); order({ do: "play", page: true, source: f.source.value, sound: f.sound.value, hz: +f.hz.value, seconds: +f.seconds.value, db: +f.db.value }); };
// after a click the keys belong to the graphs again
addEventListener("click", e => { if (e.detail) e.target.closest?.("button")?.blur(); });
onkeydown = e => {
  if (e.key === "Escape") { for (const d of document.querySelectorAll("dialog[open]")) d.close(); return; }
  if (e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented || /INPUT|SELECT|TEXTAREA/.test(e.target.tagName) || e.key === " " && /BUTTON|SUMMARY/.test(e.target.tagName)) return;
  if (e.key === " ") { e.preventDefault(); go(!live); } else if (e.key === "m" || e.key === "M") { e.preventDefault(); $("mark").click(); } else if (e.key === "?") $("helps").click(); else if (e.key === "+") zoom(0.5, live ? 1 : 0.5); else if (e.key === "-") zoom(2, live ? 1 : 0.5);
  else if (e.key === "ArrowLeft" || e.key === "ArrowRight") { go(false); end += (e.key === "ArrowLeft" ? -1 : 1) * span / 10; }
};
function logged(r) {
  $("log").setAttribute("aria-pressed", !!r.log);
  $("log").textContent = r.log ? `Logging, ${show(r.log.bytes / 1e6)} MB` : "Log";
  $("log").title = r.log?.folder ?? "Writes levels, spectra, values and events to a folder on this PC";
  $("record").setAttribute("aria-pressed", !!r.log?.recording_sound);
  $("record").textContent = r.log?.recording_sound ? "\u25cf Recording sound" : "Record sound";
}
let build;
async function status() {
  const s = await fetch("/api/status").then(r => r.json()).catch(() => null);
  if (s && (build ??= s.page) !== s.page) location.reload();
  if (s) { logged(s); $("link").textContent = s.connected ? (stats.dropped ? `connected, ${stats.dropped} blocks dropped` : "connected") : `not connected: ${s.trouble}`; }
  setTimeout(status, 1000);
}

// ---------------------------------------------------------------- every picture

const ages = [], frames = [];
let told = 0;
function picture(now) {
  requestAnimationFrame(picture);
  frames.push(now);
  while (frames[0] < now - 1000) frames.shift();
  if (!hello) return;
  const phone = offset == null ? newest : performance.now() / 1000 + offset, going = live && phone - came < 3;
  if (going) {
    // when nothing plays there is nothing to wait for
    if (phone - newest < 0.5) ages.push(phone - newest);
    if (ages.length > 120) ages.shift();
    // so far behind that there is nearly always something to draw: it moves evenly then
    const want = [...ages].sort((a, b) => a - b)[Math.floor(ages.length * 0.95)] ?? lag;
    lag += (want - lag) * (want > lag ? 0.2 : 0.02);
    end = phone - lag;
  } else if (live && dirty) end = newest;
  if (changed) volumes();
  if (going || dirty) {
    dirty = false;
    if (pointer) cursor = x2t(pointer[3], 1);
    if (!pressed) { const resting = going && !$("list").matches(":hover"); for (const t of tracks) if (!t.box.hidden) t.judge(now, resting); }
    for (const t of tracks) if (t.seen && !t.thin && !t.box.hidden) t.draw();
    axis.draw();
    const at = cursor ?? end;
    for (const s of sources) s.now.draw(at, now);
    tip();
    if (now - told > 100) {
      told = now;
      for (const t of tracks) if (t.seen && !t.box.hidden) t.label?.(cursor ?? end - 0.05);
      const block = Math.max(0, ...sources.map(s => s.block / s.rate));
      $("speed").textContent = going ? (phone - newest < 0.5 ? `sound to picture ${show((lag + block) * 1000, 0)} ms, ` : "no sound, ") + `${frames.length} pictures/s` : live ? "nothing comes in" : `${frames.length} pictures/s`;
    }
  }
}
// nothing folds while something is dragged
let pressed = false;
addEventListener("pointerdown", () => { pressed = true; }, true);
for (const e of ["pointerup", "pointercancel"]) addEventListener(e, () => { pressed = false; }, true);
new ResizeObserver(() => document.documentElement.style.setProperty("--head", document.querySelector("header").offsetHeight + "px")).observe(document.querySelector("header"));
onresize = () => { dirty = true; };
inks();
connect();
status();
requestAnimationFrame(picture);
