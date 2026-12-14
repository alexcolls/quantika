// What the search palette searches: the pages, and every section of the docs.
import { render } from 'astro:content';
import { docs } from '../lib/docs.ts';

const plain = (md: string) =>
  md
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/[`*_>|#]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .toLowerCase();

export async function GET() {
  const entries: { title: string; url: string; where: string; text?: string }[] = [
    { title: 'Home', url: '/', where: 'quantika.trade' },
    { title: 'Tour: quantika-cli at work', url: '/#tour', where: 'home' },
    { title: 'Engine: one loop for backtests and live runs', url: '/#engine', where: 'home' },
    { title: 'Microstructure: the order book and the queue', url: '/#desk', where: 'home' },
    { title: 'Research lab: sma_cross and the deflated Sharpe', url: '/#lab', where: 'home' },
    { title: 'Capabilities', url: '/#features', where: 'home' },
    { title: 'Coding agents', url: '/#agents', where: 'home' },
    { title: 'Venues and data', url: '/#venues', where: 'home' },
    { title: 'Install', url: '/install/', where: 'install' },
    { title: 'Changelog', url: '/changelog/', where: 'changelog' },
    { title: 'Privacy', url: '/privacy/', where: 'privacy' },
    { title: 'License', url: '/license/', where: 'license' },
  ];
  for (const d of await docs()) {
    // Each section's words, as plain lowercase text, so a search finds what a section says.
    const sections = (d.entry.body ?? '').replace(/```[\s\S]*?```/g, ' ').split(/^#{1,3} .*$/m).map(plain);
    const { headings } = await render(d.entry);
    const shown = headings.filter((h) => h.depth <= 3);
    entries.push({ title: d.title, url: d.url, where: `docs/${d.file}`, text: sections[1] ?? '' });
    shown.forEach((h, i) => h.depth > 1 && entries.push({ title: h.text, url: `${d.url}#${h.slug}`, where: `docs/${d.file} › ${d.title}`, text: sections[i + 1] ?? '' }));
  }
  return new Response(JSON.stringify(entries), { headers: { 'content-type': 'application/json' } });
}
