/**
 * Slugpost seed for the builder studio (and any builder post with an empty
 * doc). Built LAZILY from the vendored `createSection` so the shape always
 * matches the vendor release — only the copy/brand is ours. Never import
 * this at module top level for its side effects; call the builders from the
 * host (after the host + locale are installed, so t() resolves English).
 *
 * No vendor files are edited: overrides go through createSection's
 * content parameter + item replacement.
 */
import { createSection, uid } from './vendor/builder/builder/data'
import type { DocState, PageSettings } from './vendor/builder/builder/types'

const DESK =
  'https://images.unsplash.com/photo-1575318634028-6a0cfcb60c59?auto=format&fit=crop&w=1400&q=80'

function item(title: string, text = '', icon?: string) {
  return { id: uid('i'), title, text, icon }
}

function section(kind: Parameters<typeof createSection>[0], content: Record<string, string>, items?: ReturnType<typeof item>[]) {
  const s = createSection(kind, content)
  if (items) s.items = items as typeof s.items
  return s
}

/** Editable landing doc a new Slugpost page starts from. */
export function buildSeedDoc(): DocState {
  const sections = [
    section('nav', { logo: 'S', brand: 'Slugpost', primary: 'Start writing' }, [
      item('Features'),
      item('Builder'),
      item('Domains'),
      item('FAQ'),
    ]),
    section('banner', {
      text: 'The visual builder is here — design landing pages without writing code.',
      link: 'Try it now.',
    }),
    section(
      'hero',
      {
        eyebrow: 'Free · No account needed',
        title: 'Publish on the',
        accent: 'web in seconds.',
        body: 'Slugpost is instant publishing: write in Markdown or HTML, design landing pages visually, or point your own domain at your words. No dashboard, no setup, no waiting.',
        primary: 'Start writing',
        secondary: 'See how it works',
        visual: 'image',
        image: DESK,
      },
      [item('Anonymous by default'), item('Markdown + HTML'), item('Custom domains'), item('GPL-2.0')],
    ),
    section(
      'features',
      {
        eyebrow: 'Why Slugpost',
        title: 'Everything publishing needs. Nothing it doesn\u2019t.',
        body: 'One binary, one database file, zero ceremony — from first draft to public URL.',
      },
      [
        item('Instant publish', 'Write, hit publish, share the link. Your post is live in under a second.', 'zap'),
        item('No account needed', 'Anonymous by default. Claim your posts to an account whenever you like.', 'fingerprint'),
        item('Markdown + HTML', 'Code blocks, tables, images — or paste raw HTML for full control.', 'code'),
        item('Visual builder', 'Drag sections, change text inline, publish landing pages without code.', 'layout'),
        item('Custom domains', 'Serve posts from your own domain with automatic verification.', 'globe'),
        item('AI rewrite', 'Rewrite and polish drafts with your own AI provider key.', 'sparkles'),
      ],
    ),
    section('media', {
      eyebrow: 'Your domain',
      title: 'Your words, your address.',
      body: 'Point any domain you own at Slugpost and serve posts from it — verified in a click, no duplicate-content surface.',
      primary: 'Connect a domain',
      image: DESK,
      imageSide: 'right',
    }),
    section('steps', { eyebrow: 'How it works', title: 'Live in three steps.' }, [
      item('Write', 'Markdown, HTML, or the visual builder — pick whatever fits the page.'),
      item('Publish', 'One click (or one API call). No build step, no deploy queue.'),
      item('Share', 'A short public URL plus an edit link only you know.'),
    ]),
    section('quote', {
      quote: 'I pasted a link and my essay was live before my coffee cooled. No account, no dashboard.',
      author: 'Dini',
      role: 'Newsletter writer',
    }),
    section('faq', { eyebrow: 'FAQ', title: 'Frequently asked questions' }, [
      item('What does it cost?', 'Reading and publishing are free. Bring your own domain and AI keys if you want them.'),
      item('Do I need an account?', 'No. Posts publish anonymously with a private edit link. Register later to claim and manage them.'),
      item('Can I use my own domain?', 'Yes — verify it once, then publish or move posts to it.'),
      item('Who owns my words?', 'You do. Your posts, your edit links, your domain.'),
    ]),
    section('cta', {
      title: 'Your words deserve a URL.',
      body: 'Write your first post — it takes less than a minute.',
      primary: 'Start writing',
      secondary: 'Read the docs',
    }),
    section('footer', {
      logo: 'S',
      brand: 'Slugpost',
      note: '\u00a9 2026 Slugpost. Free software under the GPL-2.0 license.',
    }, [item('About'), item('Docs'), item('API'), item('Contact')]),
  ]
  return {
    site: { brand: '#2563eb', fontPair: 'elegant', corners: 'soft' },
    sections,
  }
}

/** Page settings a new studio page starts from. */
export function seedPage(): PageSettings {
  return {
    title: 'Welcome to Slugpost',
    slug: '',
    description: 'Instant publishing: Markdown, HTML, and a visual builder. No account needed.',
    indexable: true,
  }
}
