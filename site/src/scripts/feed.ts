// Live market data for the page: BTCUSDT's whole order book and its trades, and 24-hour quotes for
// the footer, from Binance's public market-data stream (no key, no account). The book is kept as
// Binance documents it: a REST snapshot, then every diff after it, in sequence. If the stream
// can't be reached, a simulated book takes its place, labeled as such, so the page still moves.

export type Trade = { p: number; q: number; sell: boolean; t: number };
export type Quote = { s: string; c: number; pct: number };
export type State = 'connecting' | 'live' | 'sim';

const WS = 'wss://data-stream.binance.vision/stream?streams=';
const REST = 'https://data-api.binance.vision/api/v3/depth?symbol=BTCUSDT&limit=5000';
export const SYMBOLS = ['BTCUSDT', 'ETHUSDT', 'SOLUSDT', 'BNBUSDT', 'XRPUSDT', 'DOGEUSDT'];

/** A price as the page shows it: cents, or four places under 10. */
export const money = (n: number) => n.toLocaleString('en-US', { minimumFractionDigits: n < 10 ? 4 : 2, maximumFractionDigits: n < 10 ? 4 : 2 });

type Diff = { U: number; u: number; b: [string, string][]; a: [string, string][] };

class Feed extends EventTarget {
  state: State = 'connecting';
  bids = new Map<number, number>();
  asks = new Map<number, number>();
  bestBid = 0;
  bestAsk = 0;
  quotes = new Map<string, Quote>();
  private ws: WebSocket | null = null;
  private book = false;
  private last = 0; // the last diff's u, once synced
  private buffer: Diff[] | null = null;
  private watchdog = 0;
  private sim = 0;

  /** Starts streaming: the book too only where a page shows it. */
  start(book: boolean) {
    this.book = book;
    this.connect();
    document.addEventListener('visibilitychange', () => (document.hidden ? this.stop() : this.connect()));
  }

  get mid() {
    return (this.bestBid + this.bestAsk) / 2;
  }

  private set(state: State) {
    if (this.state === state) return;
    this.state = state;
    this.dispatchEvent(new Event('state'));
  }

  private stop() {
    const ws = this.ws;
    this.ws = null;
    ws?.close();
    clearTimeout(this.watchdog);
    clearInterval(this.sim);
    this.sim = 0;
  }

  private connect() {
    if (this.ws || document.hidden) return;
    this.set('connecting');
    const streams = SYMBOLS.map((s) => `${s.toLowerCase()}@miniTicker`);
    if (this.book) streams.unshift('btcusdt@depth@100ms', 'btcusdt@aggTrade');
    const ws = (this.ws = new WebSocket(WS + streams.join('/')));
    this.last = 0;
    this.buffer = this.book ? [] : null;
    // Nothing within 4 s: simulate, and keep listening in case the stream comes after all.
    this.watchdog = window.setTimeout(() => this.simulate(), 4000);
    ws.onmessage = (e) => {
      const { stream, data } = JSON.parse(e.data);
      clearTimeout(this.watchdog);
      if (stream.endsWith('@miniTicker')) {
        const c = Number(data.c);
        const q = { s: data.s, c, pct: c / Number(data.o) - 1 };
        this.quotes.set(q.s, q);
        if (!this.book) this.set('live');
        this.dispatchEvent(new CustomEvent<Quote>('quote', { detail: q }));
      } else if (this.sim) {
        // Once simulated, the book stays so until the page is shown again: real trades would
        // land on a made-up book.
      } else if (stream.endsWith('@aggTrade')) {
        this.dispatchEvent(new CustomEvent<Trade>('trade', { detail: { p: Number(data.p), q: Number(data.q), sell: data.m, t: data.T } }));
      } else this.diff(data);
    };
    ws.onerror = () => this.simulate();
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      window.setTimeout(() => this.connect(), 3000);
    };
    if (this.book) this.snapshot();
  }

  private async snapshot() {
    try {
      const r = await fetch(REST);
      if (!r.ok) throw new Error(`Binance said ${r.status}`);
      const snap: { lastUpdateId: number; bids: [string, string][]; asks: [string, string][] } = await r.json();
      this.bids = new Map(snap.bids.map(([p, q]) => [Number(p), Number(q)]));
      this.asks = new Map(snap.asks.map(([p, q]) => [Number(p), Number(q)]));
      this.last = snap.lastUpdateId;
      const queued = this.buffer ?? [];
      this.buffer = null;
      for (const d of queued) this.diff(d);
      this.touch();
    } catch {
      this.simulate();
    }
  }

  /** One depth diff: buffered until the snapshot is in, dropped if the snapshot has it, a resync on a gap. */
  private diff(d: Diff) {
    if (this.buffer) return void this.buffer.push(d);
    if (!this.last || d.u <= this.last) return;
    if (d.U > this.last + 1) {
      this.buffer = [d];
      this.last = 0;
      return void this.snapshot();
    }
    for (const [p, q] of d.b) Number(q) ? this.bids.set(Number(p), Number(q)) : this.bids.delete(Number(p));
    for (const [p, q] of d.a) Number(q) ? this.asks.set(Number(p), Number(q)) : this.asks.delete(Number(p));
    this.last = d.u;
    this.touch();
  }

  private touch() {
    let [bid, ask] = [0, Infinity];
    for (const p of this.bids.keys()) if (p > bid) bid = p;
    for (const p of this.asks.keys()) if (p < ask) ask = p;
    [this.bestBid, this.bestAsk] = [bid, ask];
    // Levels far from the touch never matter here: let them go.
    if (Math.random() < 0.01) for (const side of [this.bids, this.asks]) for (const p of side.keys()) if (Math.abs(p / bid - 1) > 0.04) side.delete(p);
    if (this.state !== 'live' && !this.sim) this.set('live');
    this.dispatchEvent(new Event('book'));
  }

  /**
   * A stand-in book: a random-walk mid, sizes decaying away from it with walls at round prices,
   * and trades at the touch. It says SIMULATED wherever the state shows.
   */
  private simulate() {
    if (this.sim || this.state === 'live') return;
    this.set('sim');
    const r = Math.random;
    let mid = this.mid > 0 && Number.isFinite(this.mid) ? this.mid : 90_000;
    const step = 0.5;
    const base = new Map<number, number>();
    const size = (p: number) => {
      if (!base.has(p)) base.set(p, -Math.log(1 - r()) * (p % 100 === 0 ? 9 : p % 25 === 0 ? 3 : 1));
      return base.get(p)!;
    };
    const tick = () => {
      mid += (r() - 0.5) * 6;
      const bid = Math.floor(mid / step) * step;
      this.bids.clear();
      this.asks.clear();
      for (let i = 0; i < 600; i++) {
        const [b, a] = [bid - i * step, bid + (i + 1) * step];
        const decay = 0.15 + 2.5 * Math.exp(-i / 60);
        this.bids.set(b, size(b) * decay);
        this.asks.set(a, size(a) * decay);
      }
      this.touch();
      if (r() < 0.6) {
        const sell = r() < 0.5;
        this.dispatchEvent(new CustomEvent<Trade>('trade', { detail: { p: sell ? this.bestBid : this.bestAsk, q: -Math.log(1 - r()) * 0.08, sell, t: Date.now() } }));
      }
    };
    // Set first: touch() reads it, and would call the stand-in live.
    this.sim = window.setInterval(tick, 100);
    tick();
    if (!this.quotes.size)
      for (const [s, c] of [['BTCUSDT', mid], ['ETHUSDT', 3100], ['SOLUSDT', 140], ['BNBUSDT', 600], ['XRPUSDT', 0.6], ['DOGEUSDT', 0.12]] as const) {
        const q = { s, c, pct: (r() - 0.5) * 0.06 };
        this.quotes.set(s, q);
        this.dispatchEvent(new CustomEvent<Quote>('quote', { detail: q }));
      }
  }
}

export const feed = new Feed();
