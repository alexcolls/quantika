// The research lab: sma_cross on a seeded random walk, in the browser, with the engine's metrics;
// and 500 parameter trials on one path, against the deflated Sharpe ratio's benchmark.
import { buyHold, expectedMaxSharpe, format, metrics, path, rng, smaCross } from '../lib/lab.ts';

const $ = <T extends HTMLElement = HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const knob = (id: string) => $<HTMLInputElement>(`#k-${id}`);
const IDS = ['mu', 'sigma', 'fast', 'slow', 'fee', 'seed'] as const;
const DAYS = 1461; // four years of every-day bars
const C = { cyan: '#5be9f5', steel: '#a8acb1', dim: '#51555c', red: '#f2667a', line: '#1d232d', muted: '#8a90a2', fg: '#e6e9ef' };

type Series = { v: (number | null)[]; color: string; width?: number; fill?: boolean };

/** Lines on a canvas, scaled to its box, with optional bands where `bands` is true. */
function plot(canvas: HTMLCanvasElement, series: Series[], bands?: boolean[], zero = false) {
  const dpr = Math.min(devicePixelRatio || 1, 2);
  const [w, h] = [canvas.clientWidth, canvas.clientHeight];
  canvas.width = w * dpr;
  canvas.height = h * dpr;
  const g = canvas.getContext('2d')!;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const all = series.flatMap((s) => s.v.filter((x): x is number => x !== null));
  let [lo, hi] = [Math.min(...all, zero ? 0 : Infinity), Math.max(...all, zero ? 0 : -Infinity)];
  if (hi === lo) hi = lo + 1;
  const pad = { l: 8, r: 62, t: 22, b: 10 };
  const n = Math.max(...series.map((s) => s.v.length));
  const X = (i: number) => pad.l + (i / (n - 1)) * (w - pad.l - pad.r);
  const Y = (v: number) => pad.t + (1 - (v - lo) / (hi - lo)) * (h - pad.t - pad.b);
  if (bands) {
    g.fillStyle = 'rgb(91 233 245 / .06)';
    bands.forEach((on, i) => on && g.fillRect(X(i), pad.t, X(i + 1) - X(i) + 0.5, h - pad.t - pad.b));
  }
  g.font = '10.5px "JetBrains Mono", monospace';
  g.textAlign = 'left';
  for (let k = 0; k <= 3; k++) {
    const v = lo + ((hi - lo) * k) / 3;
    g.strokeStyle = C.line;
    g.beginPath();
    g.moveTo(pad.l, Y(v));
    g.lineTo(w - pad.r, Y(v));
    g.stroke();
    g.fillStyle = C.muted;
    g.fillText(Math.abs(v) >= 1000 ? `${(v / 1000).toFixed(0)}k` : Math.abs(hi - lo) < 2 ? `${(v * 100).toFixed(0)}%` : v.toFixed(0), w - pad.r + 6, Y(v) - 6);
  }
  for (const s of series) {
    g.strokeStyle = s.color;
    g.lineWidth = s.width ?? 1.2;
    g.beginPath();
    let started = false;
    s.v.forEach((v, i) => {
      if (v === null) return;
      started ? g.lineTo(X(i), Y(v)) : g.moveTo(X(i), Y(v));
      started = true;
    });
    g.stroke();
    if (s.fill) {
      g.lineTo(X(n - 1), Y(0));
      g.lineTo(X(0), Y(0));
      g.fillStyle = 'rgb(242 102 122 / .14)';
      g.fill();
    }
  }
}

function read() {
  const v = Object.fromEntries(IDS.map((id) => [id, Number(knob(id).value)])) as Record<(typeof IDS)[number], number>;
  if (v.slow <= v.fast) v.slow = v.fast + 1;
  return v;
}

const SHOWN = ['total_return', 'cagr', 'volatility', 'sharpe', 'sortino', 'max_drawdown', 'calmar', 'trades', 'win_rate', 'exposure', 'fees', 'final_equity'];

function run() {
  const k = read();
  for (const id of IDS) $(`#o-${id}`).textContent = id === 'mu' || id === 'sigma' ? `${k[id]}%` : id === 'fee' ? `${k[id]} bp` : String(k[id]);
  const bars = path(k.seed, DAYS, k.mu / 100, k.sigma / 100);
  const r = smaCross(bars, k.fast, k.slow, k.fee);
  const bench = buyHold(bars, k.fee);
  const m = metrics(r.equity, r);
  const b = metrics(bench, { trades: [], fees: 0, traded: 0, exposure: 1 });
  plot($<HTMLCanvasElement>('#p-price'), [
    { v: bars.map((x) => x.close), color: C.steel },
    { v: r.fast, color: C.cyan },
    { v: r.slow, color: C.dim, width: 1.6 },
  ], r.long);
  plot($<HTMLCanvasElement>('#p-equity'), [
    { v: bench.map(([, v]) => v), color: C.dim },
    { v: r.equity.map(([, v]) => v), color: C.cyan, width: 1.5 },
  ]);
  let peak = 0;
  plot($<HTMLCanvasElement>('#p-dd'), [{ v: r.equity.map(([, v]) => ((peak = Math.max(peak, v)), v / peak - 1)), color: C.red, fill: true }], undefined, true);
  $('#metrics').innerHTML = SHOWN.map((name) => `<div><span>${name}</span><b>${format(name, m[name])}</b>${['trades', 'fees', 'exposure'].includes(name) ? '' : `<em title="buy and hold">${format(name, b[name])}</em>`}</div>`).join('');
  $('#cmd').textContent = `quantika-cli backtest sma_cross --symbols binance:BTCUSDT --fee-bps ${k.fee} fast=${k.fast} slow=${k.slow}`;
}

/** 500 random (fast, slow) pairs on this path: the best in-sample, the benchmark, and the best again on a fresh path. */
function trials() {
  const k = read();
  const N = 500;
  const bars = path(k.seed, DAYS, k.mu / 100, k.sigma / 100);
  const fresh = path(k.seed + 10_007, DAYS, k.mu / 100, k.sigma / 100);
  const u = rng(k.seed * 31 + 7);
  const tried = Array.from({ length: N }, () => {
    const fast = 2 + Math.floor(u() * 60);
    const slow = fast + 5 + Math.floor(u() * 240);
    const r = smaCross(bars, fast, slow, k.fee);
    return { fast, slow, sharpe: metrics(r.equity, r).sharpe };
  });
  const s = tried.map((t) => t.sharpe);
  const mean = s.reduce((a, x) => a + x, 0) / N;
  const variance = s.reduce((a, x) => a + (x - mean) ** 2, 0) / (N - 1);
  const best = tried.reduce((a, t) => (t.sharpe > a.sharpe ? t : a));
  const sr0 = expectedMaxSharpe(N, variance);
  const out = smaCross(fresh, best.fast, best.slow, k.fee);
  const oos = metrics(out.equity, out).sharpe;
  histogram($<HTMLCanvasElement>('#p-hist'), s, [
    [best.sharpe, C.cyan, 'best'],
    [sr0, C.fg, 'SR₀'],
    [oos, C.red, 'fresh path'],
  ]);
  $('#mc-out').innerHTML =
    `The best of ${N} pairs, <b>fast=${best.fast} slow=${best.slow}</b>, shows a Sharpe of <b>${best.sharpe.toFixed(2)}</b> in-sample. ` +
    `With no skill at all, the best of ${N} trials with this spread is expected to reach <b>SR₀ = ${sr0.toFixed(2)}</b>. ` +
    `Run on a fresh path of the same process, the winner makes <b class="${oos < 0 ? 'down' : 'up'}">${oos.toFixed(2)}</b>.`;
}

function histogram(canvas: HTMLCanvasElement, values: number[], marks: [number, string, string][]) {
  const dpr = Math.min(devicePixelRatio || 1, 2);
  const [w, h] = [canvas.clientWidth, canvas.clientHeight];
  canvas.width = w * dpr;
  canvas.height = h * dpr;
  const g = canvas.getContext('2d')!;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const lo = Math.min(...values, ...marks.map((m) => m[0])) - 0.1;
  const hi = Math.max(...values, ...marks.map((m) => m[0])) + 0.1;
  const BINS = 40;
  const counts = new Array(BINS).fill(0);
  for (const v of values) counts[Math.min(BINS - 1, Math.floor(((v - lo) / (hi - lo)) * BINS))]++;
  const top = Math.max(...counts);
  const pad = { l: 8, r: 8, t: 54, b: 22 };
  const X = (v: number) => pad.l + ((v - lo) / (hi - lo)) * (w - pad.l - pad.r);
  const bw = (w - pad.l - pad.r) / BINS;
  g.fillStyle = C.dim;
  counts.forEach((c, i) => g.fillRect(pad.l + i * bw + 1, h - pad.b - (c / top) * (h - pad.t - pad.b), bw - 2, (c / top) * (h - pad.t - pad.b)));
  g.font = '10.5px "JetBrains Mono", monospace';
  g.fillStyle = C.muted;
  for (const t of [lo, (lo + hi) / 2, hi]) g.fillText(t.toFixed(2), Math.min(X(t), w - 40), h - 6);
  marks.forEach(([v, color, label], i) => {
    g.strokeStyle = g.fillStyle = color;
    g.setLineDash(label === 'SR₀' ? [4, 3] : []);
    g.beginPath();
    g.moveTo(X(v), 24 + i * 11);
    g.lineTo(X(v), h - pad.b);
    g.stroke();
    g.setLineDash([]);
    g.fillText(label, Math.min(X(v) + 4, w - 70), 20 + i * 11);
  });
}

for (const id of IDS) knob(id).addEventListener('input', run);
$('#k-reseed').addEventListener('click', () => {
  knob('seed').value = String(1 + Math.floor(Math.random() * 999));
  run();
});
$('#mc').addEventListener('click', trials);
new ResizeObserver(() => run()).observe($('#lab'));
