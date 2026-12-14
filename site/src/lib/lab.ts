// The research lab's math: seeded price paths, sma_cross as quantika's engine runs it, and the
// engine's metrics, ported line for line from crates/engine/src/stats.rs. Pure, so lab.test.ts
// checks it without a browser.

/** Days in a year, as quantika_core::time::YEAR. */
export const YEAR = 365.25;

/** A seeded uniform [0, 1): mulberry32. */
export function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export type Bar = { open: number; close: number };

/** Daily bars of a geometric Brownian motion: annual drift `mu` and volatility `sigma`, every day traded, as crypto is. */
export function path(seed: number, days: number, mu: number, sigma: number, start = 100): Bar[] {
  const u = rng(seed);
  const dt = 1 / YEAR;
  const bars: Bar[] = [];
  let price = start;
  for (let i = 0; i < days; i++) {
    const z = Math.sqrt(-2 * Math.log(1 - u())) * Math.cos(2 * Math.PI * u());
    const open = price;
    price = open * Math.exp((mu - (sigma * sigma) / 2) * dt + sigma * Math.sqrt(dt) * z);
    bars.push({ open, close: price });
  }
  return bars;
}

/** [time in days, value]. */
export type Point = [number, number];
export type Activity = { trades: number[]; fees: number; traded: number; exposure: number };
export type Run = Activity & { equity: Point[]; fast: (number | null)[]; slow: (number | null)[]; long: boolean[] };

/** A simple moving average over each window of `n`, null until it fills: engine::indicators::Sma. */
export function sma(values: number[], n: number): (number | null)[] {
  let sum = 0;
  return values.map((v, i) => {
    sum += v - (i >= n ? values[i - n] : 0);
    return i >= n - 1 ? sum / n : null;
  });
}

/**
 * sma_cross on one instrument: long, with all of equity, while the fast average of closes is
 * above the slow one, flat otherwise. A decision on a bar's close fills at the next bar's open,
 * as the engine's market orders do, and pays `feeBps` of the fill's value.
 */
export function smaCross(bars: Bar[], fast: number, slow: number, feeBps: number, cash = 100_000): Run {
  const fee = feeBps / 10_000;
  const closes = bars.map((b) => b.close);
  const [f, s] = [sma(closes, fast), sma(closes, slow)];
  const run: Run = { equity: [], trades: [], fees: 0, traded: 0, exposure: 0, fast: f, slow: s, long: [] };
  let [qty, basis, long, order] = [0, 0, false, 0]; // order: 1 buy, -1 sell, at the next open
  let held = 0;
  bars.forEach((bar, i) => {
    if (order === 1) {
      qty = cash / (bar.open * (1 + fee));
      const paid = qty * bar.open * fee;
      basis = qty * bar.open + paid;
      cash -= basis;
      run.fees += paid;
      run.traded += qty * bar.open;
    } else if (order === -1) {
      const value = qty * bar.open;
      const paid = value * fee;
      cash += value - paid;
      run.trades.push(value - paid - basis);
      run.fees += paid;
      run.traded += value;
      qty = 0;
    }
    order = 0;
    const [fi, si] = [f[i], s[i]];
    if (fi !== null && si !== null && fi > si !== long) {
      long = fi > si;
      order = long ? 1 : -1;
    }
    if (qty > 0) held++;
    run.long.push(qty > 0);
    run.equity.push([i + 1, cash + qty * bar.close]);
  });
  run.exposure = bars.length ? held / bars.length : 0;
  return run;
}

/** Buying on the first open and holding, the benchmark. */
export function buyHold(bars: Bar[], feeBps: number, cash = 100_000): Point[] {
  if (!bars.length) return [];
  const qty = cash / (bars[0].open * (1 + feeBps / 10_000));
  const left = cash - qty * bars[0].open * (1 + feeBps / 10_000);
  return bars.map((b, i) => [i + 1, left + qty * b.close]);
}

/** The engine's metrics, by name: crates/engine/src/stats.rs, ported. */
export function metrics(equity: Point[], a: Activity): Record<string, number> {
  if (!equity.length) return {};
  const [[start, first], [end, last]] = [equity[0], equity[equity.length - 1]];
  const years = (end - start) / YEAR;
  const daily: number[] = [];
  let day = Math.floor(start);
  for (const [ts, value] of equity) {
    if (daily.length && Math.floor(ts) === day) daily[daily.length - 1] = value;
    else daily.push(value);
    day = Math.floor(ts);
  }
  const returns: number[] = [];
  for (let i = 1; i < daily.length; i++) if (daily[i - 1] !== 0) returns.push(daily[i] / daily[i - 1] - 1);
  const perYear = years > 0 ? returns.length / years : 0;
  const n = returns.length;
  const mean = returns.reduce((s, r) => s + r, 0) / Math.max(n, 1);
  const variance = returns.reduce((s, r) => s + (r - mean) ** 2, 0) / Math.max(n - 1, 1);
  const down = Math.sqrt(returns.reduce((s, r) => s + Math.min(r, 0) ** 2, 0) / Math.max(n, 1));
  const ratio = (over: number) => (over > 0 ? (mean / over) * Math.sqrt(perYear) : 0);
  let [peak, peakAt, maxDd, longest] = [first, start, 0, 0];
  for (const [ts, value] of equity) {
    if (value >= peak) {
      longest = Math.max(longest, ts - peakAt);
      [peak, peakAt] = [value, ts];
    } else if (peak > 0) maxDd = Math.max(maxDd, 1 - value / peak);
  }
  longest = Math.max(longest, end - peakAt);
  const cagr = years > 0 && first > 0 && last > 0 ? (last / first) ** (1 / years) - 1 : 0;
  const won = a.trades.filter((p) => p > 0).reduce((s, p) => s + p, 0);
  const lost = -a.trades.filter((p) => p < 0).reduce((s, p) => s + p, 0);
  const average = equity.reduce((s, [, v]) => s + v, 0) / equity.length;
  return {
    total_return: first !== 0 ? last / first - 1 : 0,
    cagr,
    volatility: Math.sqrt(variance) * Math.sqrt(perYear),
    sharpe: ratio(Math.sqrt(variance)),
    sortino: ratio(down),
    max_drawdown: maxDd,
    max_drawdown_days: Math.floor(longest),
    calmar: maxDd > 0 ? cagr / maxDd : 0,
    trades: a.trades.length,
    win_rate: a.trades.length ? a.trades.filter((p) => p > 0).length / a.trades.length : 0,
    profit_factor: lost > 0 ? won / lost : NaN,
    exposure: a.exposure,
    turnover: years > 0 && average > 0 ? a.traded / average / years : 0,
    fees: a.fees,
    final_equity: last,
  };
}

/** How the engine prints a metric: stats::format. */
export function format(name: string, v: number) {
  if (!Number.isFinite(v)) return '—';
  if (['total_return', 'cagr', 'volatility', 'max_drawdown', 'win_rate', 'exposure'].includes(name)) return `${(v * 100).toFixed(2)}%`;
  if (name === 'max_drawdown_days') return `${v.toFixed(0)} d`;
  if (name === 'trades') return v.toFixed(0);
  if (name === 'turnover') return `${v.toFixed(2)}×/y`;
  return v.toFixed(2);
}

/** The standard normal's inverse CDF: Acklam's rational approximation, |error| < 1.2e-9. */
export function probit(p: number) {
  const a = [-39.69683028665376, 220.9460984245205, -275.9285104469687, 138.357751867269, -30.66479806614716, 2.506628277459239];
  const b = [-54.47609879822406, 161.5858368580409, -155.6989798598866, 66.80131188771972, -13.28068155288572];
  const c = [-0.007784894002430293, -0.3223964580411365, -2.400758277161838, -2.549732539343734, 4.374664141464968, 2.938163982698783];
  const d = [0.007784695709041462, 0.3224671290700398, 2.445134137142996, 3.754408661907416];
  const tail = (q: number) => (((((c[0] * q + c[1]) * q + c[2]) * q + c[3]) * q + c[4]) * q + c[5]) / ((((d[0] * q + d[1]) * q + d[2]) * q + d[3]) * q + 1);
  if (p < 0.02425) return tail(Math.sqrt(-2 * Math.log(p)));
  if (p > 1 - 0.02425) return -tail(Math.sqrt(-2 * Math.log(1 - p)));
  const q = p - 0.5;
  const r = q * q;
  return ((((((a[0] * r + a[1]) * r + a[2]) * r + a[3]) * r + a[4]) * r + a[5]) * q) / (((((b[0] * r + b[1]) * r + b[2]) * r + b[3]) * r + b[4]) * r + 1);
}

/**
 * The Sharpe ratio the best of `trials` skill-less strategies is expected to reach, given the
 * variance of their Sharpe ratios: the benchmark SR₀ of Bailey and López de Prado's deflated
 * Sharpe ratio.
 */
export function expectedMaxSharpe(trials: number, variance: number) {
  const gamma = 0.5772156649015329;
  return Math.sqrt(variance) * ((1 - gamma) * probit(1 - 1 / trials) + gamma * probit(1 - 1 / (trials * Math.E)));
}
