// node --test src/lib/*.test.ts: the lab's math against the engine's own test cases.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { YEAR, buyHold, expectedMaxSharpe, format, metrics, path, probit, sma, smaCross } from './lab.ts';

const none = { trades: [], fees: 0, traded: 0, exposure: 0 };
const close = (a: number, b: number, eps = 1e-9) => assert.ok(Math.abs(a - b) < eps, `${a} ≠ ${b}`);

test('metrics: drawdown, return and trades on a known curve (stats.rs)', () => {
  const m = metrics([100, 120, 90, 110, 130].map((v, day) => [day, v]), { trades: [10, -5, 15], fees: 2, traded: 0, exposure: 0.5 });
  close(m.total_return, 0.3);
  close(m.max_drawdown, 0.25);
  assert.equal(m.max_drawdown_days, 3);
  assert.equal(m.trades, 3);
  close(m.win_rate, 2 / 3);
  assert.equal(m.profit_factor, 5);
  assert.equal(m.final_equity, 130);
});

test('metrics: daily Sharpe annualizes by the returns per year (stats.rs)', () => {
  let value = 100;
  const curve: [number, number][] = [[0, value]];
  for (let day = 1; day <= 365; day++) curve.push([day, (value *= day % 2 ? 1.01 : 0.995)]);
  const m = metrics(curve, none);
  const r = curve.slice(1).map(([, v], i) => v / curve[i][1] - 1);
  const mean = r.reduce((s, x) => s + x, 0) / r.length;
  const sd = Math.sqrt(r.reduce((s, x) => s + (x - mean) ** 2, 0) / 364);
  close(m.sharpe, (mean / sd) * Math.sqrt(365 / (365 / YEAR)));
  assert.ok(Number.isNaN(m.profit_factor));
  assert.equal(format('profit_factor', m.profit_factor), '—');
  assert.equal(format('cagr', 0.1234), '12.34%');
});

test('metrics: several points a day count as one return (stats.rs)', () => {
  const m = metrics([[0, 100], [0.5, 50], [1, 110], [1 + 1e-9, 121]], none);
  close(m.max_drawdown, 0.5);
  close(m.total_return, 0.21);
});

test('sma fills after n values', () => {
  assert.deepEqual(sma([1, 2, 3, 4], 2), [null, 1.5, 2.5, 3.5]);
});

test('smaCross: decides on a close, fills on the next open, pays fees both ways', () => {
  // fast(1) > slow(2) on bar 1's close: it buys on bar 2's open, then sells on bar 3's.
  const bars = [100, 110, 120, 90, 90].map((open, i, all) => ({ open, close: all[i + 1] ?? 90 }));
  const run = smaCross(bars, 1, 2, 10);
  assert.deepEqual(run.long, [false, false, true, false, false]);
  const qty = 100_000 / (120 * 1.001);
  close(run.fees, qty * 120 * 0.001 + qty * 90 * 0.001, 1e-6);
  assert.equal(run.trades.length, 1);
  close(run.equity.at(-1)![1], qty * 90 * 0.999, 1e-6);
  close(run.exposure, 1 / 5);
});

test('buyHold and path are seeded and sane', () => {
  const bars = path(7, 365, 0.1, 0.5);
  assert.deepEqual(bars, path(7, 365, 0.1, 0.5));
  assert.equal(bars[1].open, bars[0].close);
  close(buyHold(bars, 0)[364][1], (100_000 / bars[0].open) * bars[364].close, 1e-6);
});

test('probit and the deflated-Sharpe benchmark', () => {
  close(probit(0.975), 1.959963985, 1e-6);
  close(probit(0.5), 0);
  close(probit(0.001), -3.090232306, 1e-6);
  assert.ok(expectedMaxSharpe(500, 0.1) > expectedMaxSharpe(10, 0.1));
});
