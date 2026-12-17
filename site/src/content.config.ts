import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';

// The repo's own Markdown, untouched: docs/*.md (each page's title is its first heading), and
// CHANGELOG.md, which semantic-release writes.
export const collections = {
  docs: defineCollection({ loader: glob({ base: '../docs', pattern: '*.md' }) }),
  changelog: defineCollection({ loader: glob({ base: '..', pattern: 'CHANGELOG.md' }) }),
};
