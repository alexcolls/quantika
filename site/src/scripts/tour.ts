// The tour: quantika-cli at work, replayed in its three panes with the real keys. A step draws
// the screen as it is after it; jumping to a chapter replays every step before it instantly.
// The step engine is kalipso.sh's.
import { rng } from '../lib/lab.ts';

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector<T>(sel)!;
const $$ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => [...root.querySelectorAll<T>(sel)];
const esc = (s: string) => s.replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[c]!);
const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
const screen = $('#screen');
const panes = $$('.dp', screen);
const footEl = $('.dfoot', screen);
const popEl = $('.dpop', screen);
const keyEl = $('.dkey', screen);
const caption = $('#caption');
const VERSION = document.body.dataset.version;
const STOP = Symbol('stop');
const FOOTER = (screen.dataset.footer ?? '').split('|');
let token = 0;
let instant = false;

const wait = (ms: number) =>
  instant ? Promise.resolve() : new Promise<void>((ok, no) => {
    const mine = token;
    setTimeout(() => (mine === token ? ok() : no(STOP)), ms);
  });
const tabs = (n: number, list: string[], on = 0) =>
  ($('.dtabs', panes[n - 1]).innerHTML = list.map((t, i) => `<span${i === on ? ' class="on"' : ''}>${t}</span>`).join(''));
const body = (n: number, html: string) => ($('.dbody', panes[n - 1]).innerHTML = html);
const caret = '<span class="caret"> </span>';
let status = '';
const foot = () =>
  (footEl.innerHTML = `${FOOTER.map((b) => `<span>${b} <i>▴</i></span>`).join('')}${status}<span class="m">D1 SP500 6,912.40 <span class="g">▲0.41%</span>  BTC 46,861.02 <span class="r">▼1.72%</span></span><span class="grow"></span><span class="m">v${VERSION} ▴</span>`);
function focus(n: number) {
  panes.forEach((p, i) => p.classList.toggle('on', i === n - 1));
  foot();
}
function pop(title: string, html = '', low = false) {
  popEl.hidden = !title;
  popEl.classList.toggle('low', low);
  popEl.innerHTML = title ? `<b class="dt">${title}</b>${html}` : '';
}
async function press(combo: string) {
  keyEl.innerHTML = combo.split('+').map((k) => `<kbd>${esc(k)}</kbd>`).join('<i>+</i>');
  keyEl.classList.add('show');
  if (!instant) setTimeout(() => keyEl.classList.remove('show'), 1100);
  else keyEl.classList.remove('show');
  await wait(420);
}
async function type(set: (text: string) => void, text: string, ms = 40) {
  for (let i = 1; i <= text.length; i++) {
    set(text.slice(0, i));
    await wait(ms);
  }
}

// ---- What the panes show ----

const WATCH: [string, string, number][] = [
  ['VIX', '15.82', -0.0412], ['SP500', '6,912.40', 0.0041], ['NASDAQ', '23,118.7', 0.0072], ['DAX', '24,301.5', -0.0008],
  ['STOXX50', '5,612.20', 0.0011], ['NIKKEI', '49,870.1', 0.0153], ['US10Y', '4.1320', -0.0062], ['DXY', '98.412', 0.0019],
  ['GOLD', '4,182.30', -0.0091], ['SILVER', '51.220', -0.0204], ['OIL', '66.840', 0.0117], ['BTC', '46,861.0', -0.0172],
  ['ETH', '1,453.41', -0.0139], ['SOL', '138.920', 0.0088], ['EUR', '1.1712', -0.0021], ['JPY', '149.870', 0.0034],
];
const watchlist = (sel = -1) =>
  ' ↵ Chart  a Add  …\n           price      D1\n' +
  WATCH.map(([s, p, c], i) => {
    const line = `${s.padEnd(7)}${p.padStart(9)}  <span class="${c < 0 ? 'r' : 'g'}">${c < 0 ? '▼' : '▲'}${Math.abs(c * 100).toFixed(2)}%</span>`;
    return i === sel ? `<span class="sel">${line.replace(/<[^>]+>/g, '')} </span>` : line;
  }).join('\n');

/** Candles in cells: bodies of █, wicks of │, rising in cyan and falling in red, a price on the left. */
function candles(seed: number, n = 52, h = 15, start = 46_000) {
  const u = rng(seed);
  let p = start;
  const cs = Array.from({ length: n }, () => {
    const o = p;
    p = o * (1 + (u() - 0.5) * 0.05);
    return { o, c: p, hi: Math.max(o, p) * (1 + u() * 0.012), lo: Math.min(o, p) * (1 - u() * 0.012) };
  });
  const top = Math.max(...cs.map((c) => c.hi));
  const bot = Math.min(...cs.map((c) => c.lo));
  const row = (v: number) => Math.round(((top - v) / (top - bot)) * (h - 1));
  const lines: string[] = [];
  for (let y = 0; y < h; y++) {
    const label = y === 0 ? top : y === h - 1 ? bot : null;
    let line = label ? `${Math.round(label).toLocaleString('en-US').padStart(7)} ` : '        ';
    for (const c of cs) {
      const [bt, bb] = [row(Math.max(c.o, c.c)), row(Math.min(c.o, c.c))];
      const ch = y >= bt && y <= bb ? '█' : y >= row(c.hi) && y <= row(c.lo) ? '│' : ' ';
      line += ch === ' ' ? ' ' : `<span class="${c.c >= c.o ? 'g' : 'r'}">${ch}</span>`;
    }
    lines.push(line);
  }
  return lines.join('\n');
}
const timeframes = (on: string) => ' ' + ['1m', '5m', '15m', '30m', '1h', '4h', '1d', '1wk'].map((t) => (t === on ? `<span class="sel">${t}</span>` : t)).join('  ') + '   candles';

/** A curve in eighths of a cell: `h` rows of ▁▂▃▄▅▆▇█. */
function spark(values: number[], h: number, cls: string) {
  const [lo, hi] = [Math.min(...values), Math.max(...values)];
  const eighths = values.map((v) => Math.round(((v - lo) / (hi - lo || 1)) * (h * 8 - 1)) + 1);
  const rows: string[] = [];
  for (let y = h - 1; y >= 0; y--) rows.push(`<span class="${cls}">${eighths.map((e) => (e >= (y + 1) * 8 ? '█' : e > y * 8 ? '▁▂▃▄▅▆▇█'[e - y * 8 - 1] : ' ')).join('')}</span>`);
  return rows.join('\n');
}
const EQUITY = (() => {
  const u = rng(42);
  let v = 100_000;
  return Array.from({ length: 56 }, (_, i) => (v *= 1 + (u() - 0.46) * 0.03 + (i > 30 ? 0.002 : 0)));
})();
const DD = (() => {
  let peak = 0;
  return EQUITY.map((v) => ((peak = Math.max(peak, v)), v / peak - 1));
})();

const claudeHead = '<span class="m">claude · opus 5.5 · ~/quantika</span>\n<span class="m">──────────────────────────────────────</span>\n';
const ASK = 'write a zscore strategy: the close\'s z-score over `window` bars, long below -z, short above z, flat when it crosses 0';
const asked = `${claudeHead}<span class="a">&gt;</span> ${esc(ASK)}\n\n`;
const METRICS: [string, string][] = [
  ['total return', '18.42%'], ['cagr', '9.81%'], ['volatility', '17.36%'], ['sharpe', '0.63'],
  ['sortino', '0.91'], ['max drawdown', '11.07%'], ['max drawdown days', '64 d'], ['calmar', '0.89'],
  ['trades', '212'], ['win rate', '53.30%'], ['profit factor', '1.21'], ['exposure', '61.12%'],
  ['turnover', '96.40×/y'], ['fees', '1,384.06'], ['final equity', '118,421.77'],
];
const metricsTable = () => {
  const half = Math.ceil(METRICS.length / 2);
  return METRICS.slice(0, half)
    .map(([a, av], i) => {
      const [b, bv] = METRICS[half + i] ?? ['', ''];
      return ` <span class="m">${a.padEnd(18)}</span>${av.padStart(10)}   <span class="m">${b.padEnd(17)}</span>${bv.padStart(10)}`;
    })
    .join('\n');
};

type Step = { chapter?: string; caption: string; hold: number; run: () => Promise<void> | void };
const STEPS: Step[] = [
  {
    chapter: 'open',
    caption: '<b>quantika ~/quantika</b> opens your checkout in three panes: Explorer, Terminal and Monitor. Claude Code starts in the Terminal.',
    hold: 2200,
    run() {
      status = '';
      tabs(1, ['Watchlist', 'Data', 'Venues']);
      body(1, watchlist());
      tabs(2, ['1 claude']);
      body(2, `${claudeHead}<span class="a">&gt;</span> ${caret}`);
      tabs(3, []);
      body(3, '<span class="m">No chart open. Enter on a symbol in the\nWatchlist or Data charts it, Alt+T or Enter\nhere asks for one, and the Runs button opens\nbacktests and the live run.</span>');
      pop('');
      focus(2);
    },
  },
  {
    chapter: 'chart',
    caption: '<b>Alt+←</b> walks into the Explorer. The Watchlist streams indices, rates, commodities, crypto and FX; <b>↓</b> picks one.',
    hold: 700,
    async run() {
      await press('Alt+←');
      focus(1);
      for (let i = 0; i <= 11; i++) {
        body(1, watchlist(i));
        await wait(70);
      }
    },
  },
  {
    caption: '<b>Enter</b> charts it in the Monitor, fetched from Yahoo or Binance by its venue and kept in the catalog.',
    hold: 1800,
    async run() {
      await press('Enter');
      tabs(3, ['1 BTC-USD 1d']);
      body(3, `${timeframes('1d')}\n${candles(7)}`);
      focus(3);
    },
  },
  {
    caption: '<b>←</b> and <b>→</b> step the timeframe from 1m to 1wk; <b>c</b> flips candles and line.',
    hold: 1800,
    async run() {
      await press('←');
      tabs(3, ['1 BTC-USD 4h']);
      body(3, `${timeframes('4h')}\n${candles(11)}`);
      await press('←');
      tabs(3, ['1 BTC-USD 1h']);
      body(3, `${timeframes('1h')}\n${candles(23)}`);
    },
  },
  {
    chapter: 'build',
    caption: 'Strategies are Rust, in <b>crates/strategies</b>. Ask Claude for one, beside the chart.',
    hold: 500,
    async run() {
      await press('Alt+←');
      focus(2);
      body(2, `${claudeHead}<span class="a">&gt;</span> ${caret}`);
      await wait(300);
      await type((t) => body(2, `${claudeHead}<span class="a">&gt;</span> ${esc(t)}${caret}`), ASK, 22);
    },
  },
  {
    caption: 'Claude reads the shipped strategies, writes <b>zscore.rs</b>, registers it, tests it and installs it.',
    hold: 2600,
    async run() {
      await press('Enter');
      const lines = [
        'Read crates/strategies/src/sma_cross.rs',
        'Wrote crates/strategies/src/zscore.rs <span class="g">+71</span>',
        'Registered zscore in crates/strategies/src/lib.rs',
        'Ran cargo test -p quantika-strategies <span class="g">12 passed</span>',
        'Ran make install',
      ];
      for (let i = 0; i <= lines.length; i++) {
        body(2, asked + lines.map((l, j) => (j < i ? `<span class="g">●</span> ${l}` : j === i ? `<span class="y">●</span> ${l.replace(/<[^>]+>.*$/, '')}…` : '')).filter(Boolean).join('\n'));
        await wait(520);
      }
      body(2, `${asked}${lines.map((l) => `<span class="g">●</span> ${l}`).join('\n')}\n\n  <span class="m">zscore is in quantika-cli strategies:\n  window=100 z=2. Long and short need --short.</span>\n\n<span class="a">&gt;</span> ${caret}`);
    },
  },
  {
    chapter: 'backtest',
    caption: 'The footer’s <b>Runs</b> starts a backtest, opens a past run, or goes live.',
    hold: 1300,
    async run() {
      await press('Runs ▴');
      pop(
        'Runs: Enter opens one in the Monitor',
        `\n <span class="sel"> New backtest…${' '.repeat(52)}</span>\n  Live run…\n  #6    sma_cross       +41.20%  sharpe   0.94  dd   28.31%  BTC-USD\n  #5    buy_hold        +12.07%  sharpe   0.41  dd   33.80%  SPY,QQQ\n`,
        true,
      );
    },
  },
  {
    caption: '<b>Enter</b> asks for the run: the strategy, its symbols, interval and parameters.',
    hold: 500,
    async run() {
      await press('Enter');
      const spec = 'zscore --symbols binance:BTCUSDT --interval 1h --short --fee-bps 7.5 window=50 z=2';
      const title = 'Backtest: buy_hold|sma_cross|zscore --symbols A,B [--interval 1d] [param=value…]';
      pop(title, `\n <span class="a">&gt;</span> ${caret}\n`);
      await wait(300);
      await type((t) => pop(title, `\n <span class="a">&gt;</span> ${esc(t)}${caret}\n                                                      <span class="m">Enter ok  Esc cancel</span>`), spec, 24);
    },
  },
  {
    caption: 'The run opens in the Monitor: the engine’s fifteen metrics, the equity curve, drawdowns and every fill, kept in the catalog.',
    hold: 3200,
    async run() {
      await press('Enter');
      pop('');
      status = '<span class="y">⟳ backtest…</span>';
      foot();
      await wait(700);
      status = '';
      tabs(3, ['1 BTC-USD 1h', '2 #7 zscore'], 1);
      body(
        3,
        `<span class="m">╭ #7 · 2025-12-14 to 2026-12-14 ─────────────────────────╮</span>\n${metricsTable()}\n<span class="m">╰ e edit and run again · x delete ──────────────────────╯</span>\n <span class="m">equity</span>                                    <span class="g">+18.42%</span>\n${spark(EQUITY, 5, 'g')}\n <span class="m">drawdown</span>\n${spark(DD.map((d) => -d), 2, 'r')}`,
      );
      focus(3);
    },
  },
  {
    chapter: 'live',
    caption: '<b>Runs ▸ Live run…</b> runs the same strategy, through the same engine, against the live market.',
    hold: 500,
    async run() {
      await press('Runs ▴');
      pop('Runs: Enter opens one in the Monitor', `\n  New backtest…\n <span class="sel"> Live run…${' '.repeat(56)}</span>\n  #7    zscore          +18.42%  sharpe   0.63  dd   11.07%  BTCUSDT\n  #6    sma_cross       +41.20%  sharpe   0.94  dd   28.31%  BTC-USD\n`, true);
      await press('Enter');
      const title = 'Live: NAME --symbols binance:A,B [--interval 1m] [--paper | --mainnet] [param=value…]';
      pop(title, `\n <span class="a">&gt;</span> ${caret}\n`);
      await wait(250);
      await type((t) => pop(title, `\n <span class="a">&gt;</span> ${esc(t)}${caret}\n`), 'zscore --symbols binance:BTCUSDT --short --paper --budget 25000 --max-drawdown 1000 window=50 z=2', 24);
    },
  },
  {
    caption: 'Testnet by default, <b>--paper</b> fills on live ticks, <b>--mainnet</b> when you mean it. It trades 25,000 of the account and stops 1,000 below its best. Every tick is recorded, so <b>backtest --ticks</b> replays the run.',
    hold: 3600,
    async run() {
      await press('Enter');
      pop('');
      status = '<span class="g">● live zscore</span>';
      tabs(3, ['1 BTC-USD 1h', '2 #7 zscore', '3 live'], 2);
      const log = [
        '<span class="m">09:41:07</span> warming up on 1,000 bars of 1m',
        '<span class="m">09:41:08</span> binance feed: BTCUSDT quotes and trades',
        '<span class="m">09:41:08</span> recording BTCUSDT ticks for replay',
        '<span class="m">09:43:00</span> <span class="r">sell</span> 0.53351 BTCUSDT market',
        '<span class="m">09:43:00</span> filled 0.53351 @ 46,859.88 <span class="m">paper</span>',
      ];
      for (let i = 1; i <= log.length; i++) {
        body(
          3,
          ` <span class="m">zscore · binance:BTCUSDT · 1m · paper</span>\n <span class="m">Account · equity</span> 100,000.00 <span class="m">· P&amp;L</span> ${i < 5 ? '+0.00' : '<span class="g">+3.08</span>'}\n\n <span class="m">position</span>  ${i < 5 ? 'flat' : '<span class="r">-0.53351</span> BTCUSDT @ 46,859.88'}\n <span class="m">orders</span>    none open\n\n${spark(EQUITY.slice(0, 12 + i * 6), 3, 'g')}\n\n${log.slice(0, i).join('\n')}`,
        );
        foot();
        await wait(600);
      }
    },
  },
];

const chapterList = $('#chapters');
const chapters = STEPS.flatMap((s, i) => (s.chapter ? [{ name: s.chapter, start: i }] : []));
chapterList.innerHTML = chapters.map((c, i) => `<li><button data-chapter="${i}">${i + 1} ${c.name}</button></li>`).join('');
const chapterButtons = $$('button', chapterList);
const playButton = $('#play');
let at = 0;
let wanted = !calm;
let visible = false;

function mark(i: number) {
  const c = chapters.findLastIndex((ch) => ch.start <= i);
  const end = chapters[c + 1]?.start ?? STEPS.length;
  chapterButtons.forEach((b, j) => {
    b.classList.toggle('on', j === c);
    b.style.setProperty('--p', j < c ? '100%' : j === c ? `${((i - chapters[c].start + 1) / (end - chapters[c].start)) * 100}%` : '0%');
  });
  caption.innerHTML = STEPS[i].caption;
}
async function loop() {
  const mine = ++token;
  try {
    while (mine === token) {
      mark(at);
      await STEPS[at].run();
      await wait(STEPS[at].hold);
      at = (at + 1) % STEPS.length;
    }
  } catch (e) {
    if (e !== STOP) throw e;
  }
}
/** Rebuilds the screen as it is before step i, then plays step i, or just shows it when paused. */
async function jump(i: number) {
  const mine = ++token;
  instant = true;
  for (let j = 0; j < i; j++) await STEPS[j].run();
  instant = false;
  if (mine !== token) return;
  at = i;
  if (wanted && visible) return loop();
  instant = true;
  await STEPS[i].run();
  instant = false;
  mark(i);
}
function setPlaying(on: boolean) {
  wanted = on;
  playButton.textContent = on ? '❚❚' : '▶';
  playButton.setAttribute('aria-label', on ? 'Pause' : 'Play');
  if (on) jump(at);
  else token++;
}
playButton.addEventListener('click', () => setPlaying(!wanted));
chapterList.addEventListener('click', (e) => {
  const b = (e.target as Element).closest<HTMLElement>('[data-chapter]');
  if (b) jump(chapters[Number(b.dataset.chapter)].start);
});
new IntersectionObserver(
  ([e]) => {
    visible = e.isIntersecting;
    if (visible && wanted) jump(at);
    else token++;
  },
  { threshold: 0.35 },
).observe(screen);
setPlaying(wanted);
if (!wanted) jump(0);
