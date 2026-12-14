// The hero: BTCUSDT's order book as a field of glyphs. Time runs left to right, one column every
// 150 ms; price runs up; each cell is the size resting in its price bucket, from a dot to a block,
// bids toward cyan and asks toward red. The mid is a cyan trail, trades are prints on it, sized by
// quantity. Pointing at a cell reads its price and size.
import { feed, money, type Trade } from './feed.ts';

const $ = <T extends HTMLElement = HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
const hero = $('.hero');
const canvas = $<HTMLCanvasElement>('#field');
const pen = canvas.getContext('2d')!;
const tape = $('#tape');
const cross = $('#cross');

const SIZE = 13;
/** Columns kept for the price axis on the right: none on a phone, where text takes the width. */
let axis = 11;
let [cw, ch, cols, rows] = [8, 16, 0, 0];
let ramp = [...' .·:-=≡▒▓█'];
/** Cells kept clear so the text over the field stays readable. */
let clear = new Uint8Array(0);
let bidColors: string[] = [];
let askColors: string[] = [];

/** A column of the field: size by price bucket from `base` up, the mid, and the trades since the last. */
type Column = { base: number; qty: Float32Array; bid: number; ask: number; prints: Trade[] };
const history: Column[] = [];
let bucket = 0; // dollars per row
let top = 0; // the bucket in the first row
let norm = 0; // the size that reads as a full block, eased
let prints: Trade[] = [];
/** How many columns, from the left, are the backfilled first book rather than history. */
let ghosts = 0;

function mix(a: number[], b: number[], t: number) {
  return `rgb(${a.map((v, i) => Math.round(v + (b[i] - v) * t)).join(' ')})`;
}
function paint() {
  const [bg, steel, cyan, red] = [[11, 14, 20], [168, 172, 177], [91, 233, 245], [242, 102, 122]];
  const lv = ramp.length;
  bidColors = ramp.map((_, i) => (i < lv / 2 ? mix(bg, steel, 0.15 + (i / lv) * 0.9) : mix(steel, cyan, (i - lv / 2) / (lv / 2))));
  askColors = ramp.map((_, i) => (i < lv / 2 ? mix(bg, steel, 0.15 + (i / lv) * 0.9) : mix(steel, red, (i - lv / 2) / (lv / 2))));
}

function resize() {
  const dpr = Math.min(devicePixelRatio || 1, 2);
  const { clientWidth: w, clientHeight: h } = hero;
  canvas.width = w * dpr;
  canvas.height = h * dpr;
  pen.setTransform(dpr, 0, 0, dpr, 0, 0);
  pen.font = `${SIZE}px "JetBrains Mono", ui-monospace, "DejaVu Sans Mono", Menlo, monospace`;
  pen.textBaseline = 'top';
  cw = pen.measureText('M').width;
  ch = Math.round(SIZE * 1.25);
  // Rows are drawn as strings, so every glyph must be one cell wide.
  if (ramp.some((c) => Math.abs(pen.measureText(c).width - cw) > 0.1)) ramp = [...' .,:-=+*#@'];
  paint();
  cols = Math.ceil(w / cw);
  rows = Math.ceil(h / ch);
  clear = new Uint8Array(cols * rows);
  // The price axis down the right edge.
  axis = cols >= 120 ? 11 : 0;
  for (let y = 0; y < rows; y++) clear.fill(1, y * cols + cols - axis, (y + 1) * cols);
  const box = hero.getBoundingClientRect();
  for (const el of document.querySelectorAll('.hero .boot, .hero .title img, .hero .lede, .hero .sub, .hero .island, .hero .scroll')) {
    const r = el.getBoundingClientRect();
    if (!r.width) continue;
    for (let y = Math.max(0, Math.floor((r.top - box.top) / ch) - 1); y < Math.min(rows, Math.ceil((r.bottom - box.top) / ch) + 1); y++)
      for (let x = Math.max(0, Math.floor((r.left - box.left) / cw) - 2); x < Math.min(cols, Math.ceil((r.right - box.left) / cw) + 2); x++) clear[y * cols + x] = 1;
  }
  if (bucket) recenter(true);
  draw();
}

/** A round number of dollars per row, so the field spans about ±0.3% of the price. */
function niceBucket(mid: number) {
  const raw = (mid * 0.006) / Math.max(rows, 20);
  const p = 10 ** Math.floor(Math.log10(raw));
  return [1, 2, 2.5, 5, 10].map((m) => m * p).find((b) => b >= raw)!;
}

/** Keeps the mid in the middle half of the rows, moving by whole buckets so history stays aligned. */
function recenter(force = false) {
  const midRow = top - feed.mid / bucket;
  if (force || midRow < rows * 0.25 || midRow > rows * 0.75) top = Math.round(feed.mid / bucket + rows / 2);
}

function capture() {
  if (!(feed.bestBid > 0 && feed.bestAsk < Infinity) || cols <= axis) return;
  if (!bucket) {
    bucket = niceBucket(feed.mid);
    recenter(true);
  }
  recenter();
  const base = top - rows - 4;
  const qty = new Float32Array(rows + 8);
  for (const side of [feed.bids, feed.asks])
    for (const [p, q] of side) {
      const i = Math.floor(p / bucket) - base;
      if (i >= 0 && i < qty.length) qty[i] += q;
    }
  let max = 0;
  for (const q of qty) max = Math.max(max, q);
  norm = norm ? norm + (max - norm) * 0.05 : max;
  const column = { base, qty, bid: feed.bestBid, ask: feed.bestAsk, prints };
  // Before the first column there is no history: the book as it first stood, shown faded.
  if (!history.length) {
    ghosts = cols - axis - 1;
    for (let i = 0; i < ghosts; i++) history.push({ ...column, prints: [] });
  }
  ghosts = Math.max(0, ghosts - 1);
  history.push(column);
  prints = [];
  if (history.length > cols - axis) history.splice(0, history.length - (cols - axis));
}

function draw() {
  pen.clearRect(0, 0, canvas.width, canvas.height);
  if (!history.length || !norm) return;
  const levels = ramp.length;
  const lines = Array.from({ length: levels }, () => [[] as string[], [] as string[]]);
  const offset = cols - axis - history.length;
  for (let y = 0; y < rows; y++) {
    const b = top - y; // this row's bucket
    for (const l of lines) (l[0].length = 0), (l[1].length = 0);
    for (let x = Math.max(0, offset); x < cols - axis; x++) {
      if (clear[y * cols + x]) continue;
      const c = history[x - offset];
      const q = c.qty[b - c.base] ?? 0;
      const level = Math.min(levels - 1, Math.floor((q / norm) ** 0.85 * levels));
      if (level > 0) lines[level][b * bucket < c.bid + bucket / 2 ? 0 : 1][x] = ramp[level];
    }
    for (let l = 1; l < levels; l++)
      for (const side of [0, 1]) {
        const cells = lines[l][side];
        if (!cells.length) continue;
        pen.fillStyle = (side ? askColors : bidColors)[l];
        pen.fillText(Array.from(cells, (c) => c ?? ' ').join(''), 0, y * ch);
      }
  }
  // The mid's trail, then the trades on it.
  pen.fillStyle = '#5be9f5';
  for (let x = Math.max(0, offset); x < cols - axis; x++) {
    const c = history[x - offset];
    const y = Math.round(top - (c.bid + c.ask) / 2 / bucket);
    if (y >= 0 && y < rows && !clear[y * cols + x]) pen.fillText('━', x * cw, y * ch);
  }
  for (let x = Math.max(0, offset); x < cols - axis; x++)
    for (const t of history[x - offset].prints) {
      const y = Math.round(top - t.p / bucket);
      if (y < 0 || y >= rows || clear[y * cols + x] || t.q < 0.02) continue;
      pen.fillStyle = t.sell ? '#f2667a' : '#e6e9ef';
      pen.fillText(t.q > 1 ? '●' : t.q > 0.2 ? '•' : '·', x * cw, y * ch);
    }
  // The backfilled columns fade out to the left.
  if (ghosts > 0) {
    const fade = pen.createLinearGradient(0, 0, (offset + ghosts) * cw, 0);
    fade.addColorStop(0, 'rgb(11 14 20 / .85)');
    fade.addColorStop(1, 'rgb(11 14 20 / 0)');
    pen.fillStyle = fade;
    pen.fillRect(0, 0, (offset + ghosts) * cw, rows * ch);
  }
  // Price ticks down the right edge, and the mid's.
  if (!axis) return;
  pen.fillStyle = '#8a90a2';
  pen.textAlign = 'right';
  const x = cols * cw - 8;
  for (let y = 2; y < rows - 1; y += 4) pen.fillText(money((top - y) * bucket), x, y * ch);
  const last = history[history.length - 1];
  const my = Math.round(top - (last.bid + last.ask) / 2 / bucket);
  pen.fillStyle = '#5be9f5';
  pen.fillRect(x - 10 * cw, my * ch - 1, 10 * cw + 4, ch + 1);
  pen.fillStyle = '#0b0e14';
  pen.fillText(money((last.bid + last.ask) / 2), x, my * ch);
  pen.textAlign = 'left';
}

feed.addEventListener('trade', (e) => prints.push((e as CustomEvent<Trade>).detail));
let last = 0;
let on = false;
function frame(ms: number) {
  if (!on) return;
  if (ms - last > 150) {
    last = ms;
    capture();
    draw();
    readout();
  }
  requestAnimationFrame(frame);
}
new IntersectionObserver(([e]) => {
  on = e.isIntersecting && !calm;
  if (on) requestAnimationFrame(frame);
}).observe(hero);
// With reduced motion: one still frame once the book is in.
if (calm) feed.addEventListener('book', () => history.length < 2 && (capture(), capture(), draw(), readout()));
new ResizeObserver(resize).observe(hero);
document.fonts.ready.then(resize);

// The tape over the field: what this is, and the touch.
function readout() {
  tape.dataset.state = feed.state;
  const spread = feed.bestAsk - feed.bestBid;
  $('#tape-src').textContent = feed.state === 'sim' ? 'SIMULATED BOOK · BINANCE UNREACHABLE' : feed.state === 'live' ? 'LIVE · BINANCE SPOT · BTCUSDT · FULL DEPTH · 100 MS' : 'CONNECTING TO BINANCE…';
  if (feed.bestBid > 0 && Number.isFinite(spread)) {
    $('#tape-bid').textContent = money(feed.bestBid);
    $('#tape-ask').textContent = money(feed.bestAsk);
    $('#tape-bucket').textContent = `${bucket} $/row`;
  }
}

// Pointing at the field reads the price and size under the pointer.
hero.addEventListener('pointermove', (e) => {
  const box = hero.getBoundingClientRect();
  const [x, y] = [Math.floor((e.clientX - box.left) / cw), Math.floor((e.clientY - box.top) / ch)];
  const c = history[x - (cols - axis - history.length)];
  if (!c || clear[y * cols + x] || !bucket) return void (cross.hidden = true);
  const b = top - y;
  const q = c.qty[b - c.base] ?? 0;
  cross.hidden = false;
  cross.style.left = `${e.clientX - box.left}px`;
  cross.style.top = `${e.clientY - box.top}px`;
  cross.textContent = `${money(b * bucket)} · ${q.toFixed(3)} BTC · ${b * bucket < c.bid + bucket / 2 ? 'bid' : 'ask'}`;
});
hero.addEventListener('pointerleave', () => (cross.hidden = true));

// The prompt above the title types itself.
const boot = $('#boot');
const words = 'quantika-cli live sma_cross --symbols binance:BTCUSDT --paper';
boot.textContent = calm ? `❯ ${words}` : '❯ ';
if (!calm) [...words].forEach((c, i) => setTimeout(() => (boot.textContent += c), 400 + i * 45));
