// quantika.trade: static pages, built from this folder and from the repo around it (the docs,
// CHANGELOG.md, LICENSE, install.sh and facts read from the Rust code). `npm run deploy` ships it.
import { satteri } from '@astrojs/markdown-satteri';
import { defineConfig } from 'astro/config';

const GITHUB = 'https://github.com/alexcolls/quantika';

/** Links in docs/*.md, as the site serves them: other docs to their pages, the rest of the repo to GitHub. */
const docLinks = {
  name: 'quantika-doc-links',
  link(node, ctx) {
    if (/^([a-z]+:|#|\/)/.test(node.url)) return;
    const [path, hash] = node.url.split('#');
    const doc = path.match(/^\.\/([\w-]+)\.md$/);
    const to = doc
      ? `/docs/${doc[1] === 'README' ? '' : `${doc[1]}/`}`
      : `${GITHUB}/blob/main${new URL(path, 'https://x/docs/').pathname}`;
    ctx.setProperty(node, 'url', to + (hash ? `#${hash}` : ''));
  },
};

export default defineConfig({
  site: 'https://quantika.trade',
  trailingSlash: 'always',
  // The repo's own files sit outside this folder.
  vite: { server: { fs: { allow: ['..'] } }, build: { assetsInlineLimit: 0 } },
  markdown: {
    processor: satteri({ mdastPlugins: [docLinks] }),
    shikiConfig: { theme: 'css-variables' },
  },
});
