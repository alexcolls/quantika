// Microstructure: BTCUSDT's top ten levels a side, live, and one simulated limit order that waits
// in the queue the way quantika's simulated venue fills a limit on ticks: it reaches the book after
// the latency, takes the touch if it crosses, else waits behind the size already showing at its
// price; trades at its price use up the queue ahead, and it fills at its own price when its turn
// comes, or when the market trades or quotes through it.
import { feed, money, type Trade } from './feed.ts';

const $ = <T extends HTMLElement = HTMLElement>(sel: string) => document.querySelector<T>(sel)!;
const asks = $('#asks');
const bids = $('#bids');
const spread = $('#spread');
const printsEl = $('#prints');
const latency = $<HTMLInputElement>('#latency');
const stateEl = $('#ostate');
const facts = $('#ofacts');
const qbar = $('#qbar');

type Order = {
  side: 'buy' | 'sell';
  price: number;
  qty: number;
  sent: number;
  arrives: number;
  ahead: number | null; // size in front once queued
  first: number; // ahead on arrival
  traded: number; // volume printed at its price since arrival
  fill: { price: number; at: number; how: string } | null;
};
let order: Order | null = null;

const level = (side: Map<number, number>, best: number, n: number, down: boolean) => {
  const ps = [...side.keys()].filter((p) => (down ? p <= best && p > best * 0.995 : p >= best && p < best * 1.005)).sort((a, b) => (down ? b - a : a - b));
  return ps.slice(0, n).map((p) => [p, side.get(p)!] as const);
};
const row = (cls: string, p: number, q: number, max: number, mine: boolean) =>
  `<div class="lrow ${cls}${mine ? ' mine' : ''}" style="--w:${Math.min(100, (q / max) * 100).toFixed(1)}%"><i></i>${mine ? '<span class="tag">◀ you</span>' : ''}<span class="px">${money(p)}</span><span>${q.toFixed(5)}</span><span>${(p * q).toLocaleString('en-US', { maximumFractionDigits: 0 })}</span></div>`;

let shown = 0;
function ladder() {
  const now = performance.now();
  if (now - shown < 120 || !(feed.bestBid > 0)) return;
  shown = now;
  const a = level(feed.asks, feed.bestAsk, 10, false);
  const b = level(feed.bids, feed.bestBid, 10, true);
  const max = Math.max(...a.map(([, q]) => q), ...b.map(([, q]) => q), 1e-9);
  const mine = (p: number, side: string) => !!order && !order.fill && order.ahead !== null && order.price === p && order.side === side;
  asks.innerHTML = a.reverse().map(([p, q]) => row('ask', p, q, max, mine(p, 'sell'))).join('');
  bids.innerHTML = b.map(([p, q]) => row('bid', p, q, max, mine(p, 'buy'))).join('');
  const s = feed.bestAsk - feed.bestBid;
  spread.textContent = `spread ${money(s)} · ${((s / feed.mid) * 10_000).toFixed(2)} bp · mid ${money(feed.mid)}`;
  step(Date.now());
}

/** The order's life on each book update and trade. */
function step(now: number, t?: Trade) {
  const o = order;
  if (!o || o.fill) return;
  if (o.ahead === null) {
    if (now < o.arrives) return;
    // Arrived: a limit that crosses the touch takes it.
    const touch = o.side === 'buy' ? feed.bestAsk : feed.bestBid;
    if (o.side === 'buy' ? touch <= o.price : touch >= o.price) return done(touch, now, 'crossed the touch on arrival');
    const better = o.side === 'buy' ? o.price > feed.bestBid : o.price < feed.bestAsk;
    o.ahead = o.first = better ? 0 : ((o.side === 'buy' ? feed.bids : feed.asks).get(o.price) ?? 0);
  }
  // The market quotes through it.
  if (o.side === 'buy' ? feed.bestAsk <= o.price : feed.bestBid >= o.price) return done(o.price, now, 'the market quoted through it');
  if (t) {
    // A sell into the bids is a trade a resting buy can be hit by, and the other way round.
    if (t.sell !== (o.side === 'buy')) return;
    if (o.side === 'buy' ? t.p < o.price : t.p > o.price) return done(o.price, now, 'the market traded through it');
    if (t.p === o.price) {
      o.traded += t.q;
      o.ahead! -= t.q;
      if (o.ahead! < 0) return done(o.price, now, 'its turn came in the queue');
    }
  }
  show(now);
}

function done(price: number, at: number, how: string) {
  order!.fill = { price, at, how };
  show(at);
}

function show(now: number) {
  const o = order;
  if (!o) {
    stateEl.textContent = 'No order';
    stateEl.className = 'state';
    facts.innerHTML = '<dt>try</dt><dd>Join the bid or the offer, then watch the queue in front of you trade away.</dd>';
    qbar.style.setProperty('--q', '0%');
    return;
  }
  const secs = (ms: number) => `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
  const queued = o.ahead !== null;
  stateEl.className = `state${o.fill ? ' filled' : ''}`;
  stateEl.textContent = o.fill ? `Filled · ${o.side}` : queued ? `Resting · ${o.side}` : `In flight · ${o.arrives - o.sent} ms`;
  const rows: [string, string][] = [
    ['limit', `${o.side} ${o.qty} BTC @ ${money(o.price)}`],
    ['latency', `${o.arrives - o.sent} ms, placed → venue`],
  ];
  if (queued) rows.push(['queue ahead', `${Math.max(o.ahead!, 0).toFixed(5)} of ${o.first.toFixed(5)} BTC`], ['traded at price', `${o.traded.toFixed(5)} BTC`]);
  if (o.fill) rows.push(['fill', `${money(o.fill.price)} after ${secs(o.fill.at - o.sent)}`], ['because', o.fill.how]);
  else if (queued) rows.push(['resting', secs(now - o.arrives)]);
  facts.innerHTML = rows.map(([k, v]) => `<dt>${k}</dt><dd>${v}</dd>`).join('');
  qbar.style.setProperty('--q', `${o.fill ? 100 : queued && o.first ? (1 - Math.max(o.ahead!, 0) / o.first) * 100 : 0}%`);
}

function place(side: 'buy' | 'sell') {
  if (!(feed.bestBid > 0)) return;
  const now = Date.now();
  const ms = Number(latency.value);
  order = {
    side,
    price: side === 'buy' ? feed.bestBid : feed.bestAsk,
    qty: 0.01,
    sent: now,
    arrives: now + ms,
    ahead: null,
    first: 0,
    traded: 0,
    fill: null,
  };
  show(now);
}
$('#join-bid').addEventListener('click', () => place('buy'));
$('#join-ask').addEventListener('click', () => place('sell'));
$('#cancel').addEventListener('click', () => ((order = null), show(Date.now())));
latency.addEventListener('input', () => ($('#latency-out').textContent = `${latency.value} ms`));

const recent: Trade[] = [];
feed.addEventListener('trade', (e) => {
  const t = (e as CustomEvent<Trade>).detail;
  step(Date.now(), t);
  recent.unshift(t);
  recent.length = Math.min(recent.length, 12);
});
setInterval(() => {
  printsEl.innerHTML = recent
    .map((t) => `<li><span>${new Date(t.t).toISOString().slice(14, 23)}</span><span class="${t.sell ? 's' : 'b'}">${money(t.p)}</span><span>${t.q.toFixed(5)}</span></li>`)
    .join('');
  if (order && !order.fill) show(Date.now());
}, 250);
// Only while the section is on screen: the book changes ten times a second.
let visible = false;
new IntersectionObserver(([e]) => (visible = e.isIntersecting)).observe($('#desk'));
feed.addEventListener('book', () => visible && ladder());
show(Date.now());
