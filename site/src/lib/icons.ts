// The site's icons: 24×24 line drawings in currentColor. Paths with class "d" draw themselves as
// their card rises into view (see "Icons" in site.css). Several are kalipso.sh's.

const d = (path: string, i = 0) => `<path class="d" pathLength="1"${i ? ` style="--i:${i}"` : ''} d="${path}"/>`;

const ICONS = {
  bolt: d('M13 2L4 14h7l-1 8 9-12h-7z'),
  book: `<path d="M12 6.5c-2-1.5-5-2-8-1.5v13c3-.5 6 0 8 1.5 2-1.5 5-2 8-1.5V5c-3-.5-6 0-8 1.5z"/><path d="M12 6.5V20"/>`,
  depth: `${d('M3 20V14h3v-3h3V8h3')}${d('M21 20v-6h-3v-3h-3V8h-3', 1)}<path d="M3 20h18"/>`,
  ticks: `${d('M3 12h3l2-6 3 12 3-9 2 3h5')}`,
  chart: `<path d="M3 3v18h18"/>${d('M6 15l4-5 4 3 6-7')}`,
  layers: `<path d="M12 3l9 5-9 5-9-5z"/><path d="M3 12.5l9 5 9-5"/><path d="M3 16.5l9 5 9-5"/>`,
  shield: `<path d="M12 3l8 3v6c0 4.5-3.4 8-8 9-4.6-1-8-4.5-8-9V6z"/>${d('M8.5 12l2.5 2.5 4.5-5')}`,
  plug: `<path d="M9 3v5M15 3v5"/><path d="M6 8h12v3a6 6 0 0 1-12 0z"/>${d('M12 17v4')}`,
  sigma: d('M18 5H6l6 7-6 7h12'),
  users: `<circle cx="9" cy="8" r="3"/><path d="M3.5 19c0-3 2.5-5 5.5-5s5.5 2 5.5 5"/><circle cx="17" cy="9" r="2.5"/><path d="M16 14.2c2.6-.3 4.5 1.6 4.5 4.3"/>`,
  sparkle: `<path d="M11 3c.6 4.2 1.8 5.4 6 6-4.2.6-5.4 1.8-6 6-.6-4.2-1.8-5.4-6-6 4.2-.6 5.4-1.8 6-6z"/><path d="M18.5 14.5c.2 1.4.6 1.8 2 2-1.4.2-1.8.6-2 2-.2-1.4-.6-1.8-2-2 1.4-.2 1.8-.6 2-2z"/>`,
  terminal: `<rect x="3" y="4" width="18" height="16" rx="1.5"/><path d="M7 9.5l3 2.5-3 2.5"/><path d="M12.5 15H17"/>`,
  cpu: `<rect x="7" y="7" width="10" height="10" rx="1"/><path d="M10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4"/>`,
  disk: `<ellipse cx="12" cy="6" rx="8" ry="3"/><path d="M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6"/>${d('M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3')}`,
  scale: `<path d="M12 3v18M8 21h8M5 7h14"/><path d="M6 7l-3 6.5a3 3 0 0 0 6 0zM18 7l-3 6.5a3 3 0 0 0 6 0z"/>`,
  lock: `<rect x="5" y="10" width="14" height="10" rx="1.5"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/><path d="M12 14v2"/>`,
  eyeoff: `<path d="M3 3l18 18"/><path d="M10.6 6.1L12 6c6.4 0 10 6 10 6a17 17 0 0 1-3.1 3.6M6.6 6.6C3.7 8.3 2 12 2 12s3.6 6 10 6c1.8 0 3.3-.4 4.6-1.1"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2"/>`,
  linux: `<path d="M12 3c-2.2 0-3.2 1.8-3.2 4 0 1.6-.6 2.6-1.6 4S5 14.5 5.5 16.5c.5 2 3 3.5 6.5 3.5s6-1.5 6.5-3.5-.7-4.1-1.7-5.5-1.6-2.4-1.6-4c0-2.2-1-4-3.2-4z"/><circle cx="10.5" cy="7.5" r=".6" fill="currentColor"/><circle cx="13.5" cy="7.5" r=".6" fill="currentColor"/>`,
  github: `<path fill="currentColor" stroke="none" d="M12 2C6.48 2 2 6.58 2 12.25c0 4.53 2.87 8.37 6.84 9.73.5.09.68-.22.68-.49l-.01-1.73c-2.78.62-3.37-1.37-3.37-1.37-.45-1.18-1.11-1.5-1.11-1.5-.91-.64.07-.62.07-.62 1 .07 1.53 1.06 1.53 1.06.89 1.57 2.34 1.12 2.91.85.09-.66.35-1.12.63-1.37-2.22-.26-4.56-1.14-4.56-5.07 0-1.12.39-2.04 1.03-2.76-.1-.26-.45-1.3.1-2.71 0 0 .84-.28 2.75 1.05A9.4 9.4 0 0 1 12 6.97c.85 0 1.71.12 2.51.34 1.91-1.33 2.75-1.05 2.75-1.05.55 1.41.2 2.45.1 2.71.64.72 1.03 1.64 1.03 2.76 0 3.94-2.34 4.81-4.57 5.06.36.32.68.94.68 1.9l-.01 2.81c0 .27.18.59.69.49A10.2 10.2 0 0 0 22 12.25C22 6.58 17.52 2 12 2z"/>`,
  download: `<path d="M12 4v11"/><path d="M7 10.5l5 5 5-5"/><path d="M5 20h14"/>`,
  play: `<circle cx="12" cy="12" r="9"/><path d="M10 8.5v7l6-3.5z"/>`,
  check: d('M5 12.5l4.5 4.5L19 7'),
  tag: `<path d="M3 12V4h8l10 10-8 8z"/><circle cx="7.5" cy="8.5" r="1.2"/>`,
  options: `${d('M3 18c4 0 5-12 9-12s5 12 9 12')}<path d="M12 3v18" stroke-dasharray="2 2"/>`,
};
export type Icon = keyof typeof ICONS;

/** An icon, hidden from screen readers: the text beside it says what it means. */
export const icon = (name: Icon) =>
  `<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">${ICONS[name]}</svg>`;
