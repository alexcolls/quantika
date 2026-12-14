// What every page does: the footer's live quotes and feed state, the latest release, copy buttons,
// cards that rise into view, and the search palette.
import { SYMBOLS, feed, money } from './feed.ts';

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector<T>(sel);
const $$ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => [...root.querySelectorAll<T>(sel)];
const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);

// ---- The status bar: the feed's state and live quotes ----

const state = $('#feedstate')!;
const LABEL = { connecting: 'connecting', live: 'live · binance', sim: 'simulated' };
const showState = () => {
  state.dataset.state = feed.state;
  $('span', state)!.textContent = LABEL[feed.state];
};
feed.addEventListener('state', showState);
const ticker = $('#ticker')!;
// Redrawn at most twice a second, always with the latest quotes.
let due = 0;
feed.addEventListener('quote', () => {
  due ||= window.setTimeout(() => {
    due = 0;
    ticker.innerHTML = SYMBOLS.map((s) => feed.quotes.get(s))
      .filter((q) => !!q)
      .map((q) => `<span>${q.s.replace('USDT', '')}<b>${money(q.c)}</b><i class="${q.pct < 0 ? 'down' : 'up'}">${q.pct < 0 ? '▼' : '▲'}${Math.abs(q.pct * 100).toFixed(2)}%</i></span>`)
      .join('');
  }, 500);
});
feed.start(document.body.dataset.book !== undefined);
showState();

// ---- The latest release, from GitHub: kept 15 minutes, as anonymous visitors get 60 requests an hour ----

const RELEASE = 'quantika.release';
(async () => {
  try {
    const hit = JSON.parse(localStorage.getItem(RELEASE) ?? 'null');
    const tag: string =
      hit && Date.now() - hit.t < 15 * 60_000
        ? hit.v
        : await fetch('https://api.github.com/repos/alexcolls/quantika/releases/latest').then((r) => (r.ok ? r.json() : Promise.reject())).then((r) => r.tag_name);
    localStorage.setItem(RELEASE, JSON.stringify({ t: Date.now(), v: tag }));
    for (const el of $$('#ver, [data-release]')) el.textContent = el.id === 'ver' ? `${tag} ▴` : tag;
  } catch {}
})();

// ---- Copy buttons on commands ----

for (const block of $$('.code')) {
  const b = document.createElement('button');
  b.className = 'copy';
  b.textContent = 'copy';
  b.addEventListener('click', async () => {
    const text = [...block.querySelectorAll('code')].map((c) => c.textContent ?? '').join('\n').replace(/^\$ /gm, '');
    await navigator.clipboard.writeText(text.trim()).catch(() => {});
    b.textContent = 'copied ✓';
    setTimeout(() => (b.textContent = 'copy'), 1400);
  });
  block.append(b);
}

// ---- Cards that rise into view ----

const rise = new IntersectionObserver(
  (seen) => {
    for (const e of seen)
      if (e.isIntersecting) {
        e.target.classList.add('in');
        rise.unobserve(e.target);
      }
  },
  { rootMargin: '0px 0px -6% 0px' },
);
for (const el of $$('[data-reveal]')) rise.observe(el);

// ---- The search palette: Ctrl+K, Ctrl+P or / ----

type Entry = { title: string; url: string; where: string; text?: string };
const palette = $('#palette')!;
const input = $<HTMLInputElement>('#pal-input')!;
const list = $('#pal-list')!;
let entries: Promise<Entry[]> | null = null;
let shown: Entry[] = [];
let at = 0;
/** How well q's letters match s in order, favoring runs and word starts; null if they don't. */
function score(s: string, q: string) {
  [s, q] = [s.toLowerCase(), q.toLowerCase()];
  let [i, total, run] = [0, 0, 0];
  for (const c of q) {
    const j = s.indexOf(c, i);
    if (j < 0) return null;
    run = j === i ? run + 1 : 0;
    total += 1 + run * 2 + (j === 0 || s[j - 1] === ' ' ? 3 : 0) - (j - i) * 0.05;
    i = j + 1;
  }
  return total - s.length * 0.01;
}
async function render() {
  const all = await (entries ??= fetch('/search.json').then((r) => r.json() as Promise<Entry[]>, (): Entry[] => []));
  const q = input.value.trim();
  // A title that matches comes first; then sections whose text says it.
  const rank = (e: Entry) => {
    const s = score(`${e.title} ${e.where}`, q);
    return s !== null ? s + 100 : e.text?.includes(q.toLowerCase()) ? 0 : null;
  };
  shown = (q ? all.map((e) => ({ e, s: rank(e) })).filter((x) => x.s !== null).sort((a, b) => b.s! - a.s!).map((x) => x.e) : all).slice(0, 40);
  at = Math.min(at, Math.max(shown.length - 1, 0));
  list.innerHTML = shown.length
    ? shown.map((e, i) => `<li role="option" aria-selected="${i === at}" data-i="${i}"><span>${esc(e.title)}</span><small>${esc(e.where)}</small></li>`).join('')
    : '<li class="none">Nothing matches</li>';
  list.children[at]?.scrollIntoView({ block: 'nearest' });
}
const open = () => {
  palette.hidden = false;
  input.value = '';
  at = 0;
  input.focus();
  render();
};
const close = () => (palette.hidden = true);
const go = (i: number) => shown[i] && (location.href = shown[i].url);
input.addEventListener('input', () => ((at = 0), render()));
list.addEventListener('click', (e) => go(Number((e.target as Element).closest<HTMLElement>('[data-i]')?.dataset.i)));
palette.addEventListener('click', (e) => e.target === palette && close());
for (const b of $$('[data-cmd="find"]')) b.addEventListener('click', open);
document.addEventListener('keydown', (e) => {
  const typing = e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement;
  if (!palette.hidden) {
    if (e.key === 'Escape') close();
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      at = Math.max(0, Math.min(shown.length - 1, at + (e.key === 'ArrowDown' ? 1 : -1)));
      render();
    } else if (e.key === 'Enter') go(at);
    return;
  }
  if (((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'p')) || (e.key === '/' && !typing)) {
    e.preventDefault();
    open();
  }
});
