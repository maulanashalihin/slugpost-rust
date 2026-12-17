/**
 * SlugpostHost: BuilderHost backed by Slugpost post rows + JSON endpoints.
 *
 * Two modes (from the template's data attributes):
 * - edit: token-gated post editor (/:slug/builder/:token). saveDraft POSTs
 *   {doc, page} (cheap, no snapshot); publish renders a static snapshot in
 *   the browser (renderStaticAsync, same as pursae's exportStandaloneHtml)
 *   and POSTs {doc, page, html, css} then redirects to the edit URL.
 * - studio: anonymous creation (/elementor). Drafts stay in localStorage
 *   (standalone behaviour); publish POSTs the snapshot and redirects to
 *   /success?slug=&token= like the API publish flow.
 *
 * Must load BEFORE the builder modules (locale strings translate at module
 * load via t()). builder.tsx imports this file first.
 */
import type { BuilderHost, DocState, MediaAsset, PageSettings } from './vendor/builder/builder/host'
import { buildSeedDoc, seedPage } from './builder-seed'
import { pickController } from './media-dialog'

export interface StudioBootstrap {
  mode: 'edit' | 'studio'
  doc: DocState | null
  page: Partial<PageSettings> | null
  title: string
  siteUrl: string
  saveUrl: string | null
  publishUrl: string
  exitUrl: string
  status: string
  hasUser: boolean
  hasProvider: boolean
}

function readBootstrap(): StudioBootstrap {
  const el = document.getElementById('builder-data')
  const get = (k: string) => el?.getAttribute(`data-${k}`) ?? ''
  const parse = <T>(raw: string): T | null => {
    if (!raw) return null
    try {
      return JSON.parse(raw) as T
    } catch {
      return null
    }
  }
  const mode = get('mode') === 'studio' ? 'studio' : 'edit'
  return {
    mode,
    doc: parse<DocState>(get('doc')),
    page: parse<Partial<PageSettings>>(get('page')),
    title: get('title'),
    siteUrl: get('site-url') || location.origin,
    saveUrl: get('save-url') || null,
    publishUrl: get('publish-url'),
    exitUrl: get('exit-url') || '/',
    status: get('status') || 'draft',
    hasUser: get('has-user') === '1',
    hasProvider: get('has-provider') === '1',
  }
}

export const boot: StudioBootstrap = readBootstrap()

const NS = 'slugpost-builder:'

function lsGet<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(NS + key)
    return raw ? (JSON.parse(raw) as T) : fallback
  } catch {
    return fallback
  }
}

function lsSet(key: string, value: unknown) {
  try {
    localStorage.setItem(NS + key, JSON.stringify(value))
  } catch {
    /* storage full: keep working in memory */
  }
}

async function postJson(url: string, body: unknown): Promise<{ ok: boolean; [k: string]: unknown }> {
  const csrf = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content ?? ''
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...(csrf ? { 'x-csrf-token': csrf } : {}) },
    body: JSON.stringify(body),
  })
  const data = (await res.json().catch(() => ({}))) as { ok?: boolean; error?: string; [k: string]: unknown }
  if (!res.ok || data.ok === false) throw new Error((data.error as string) || `save failed (${res.status})`)
  return { ok: true, ...data }
}

export const slugpostHost: BuilderHost = {
  // Stored doc first; studio also resumes a same-browser draft. The seed is
  // the fallback — the vendored pursae defaults (initialDoc) must never
  // surface. Edit mode never reads studio drafts (no cross-post leaks).
  loadDoc: () =>
    boot.doc ?? (boot.mode === 'studio' ? lsGet<DocState | null>('draft-doc', null) ?? buildSeedDoc() : buildSeedDoc()),
  loadPage: () => boot.page ?? (boot.mode === 'studio' ? seedPage() : null),
  saveDraft(doc: DocState, page: PageSettings) {
    if (boot.mode === 'studio' || !boot.saveUrl) {
      lsSet('draft-doc', doc)
      lsSet('draft-page', page)
      return
    }
    return postJson(boot.saveUrl, { doc, page }).then((out) => {
      // Immediate Address rename: keep drafting on the new address instead
      // of 404ing the next autosave against the stale URL.
      const slug = typeof out['slug'] === 'string' ? (out['slug'] as string) : ''
      const token = boot.saveUrl?.match(/^\/[^/]+\/builder\/([^/]+)\/(save|publish)$/)?.[1] ?? ''
      const urlSlug = boot.saveUrl?.split('/')[1] ?? ''
      if (slug && token && slug !== urlSlug) {
        boot.saveUrl = `/${slug}/builder/${token}/save`
        if (boot.publishUrl) boot.publishUrl = `/${slug}/builder/${token}/publish`
        try {
          window.history.replaceState(null, '', `/${slug}/builder/${token}`)
        } catch {
          /* non-history context (tests): keep working in memory */
        }
      }
    })
  },
  autosaveDelay: 800,
  async publish(input) {
    const live = await import('./vendor/builder/builder/live/renderStatic')
    const render = await live.renderStaticAsync(input.doc, {
      postId: 1,
      formAction: () => '#',
      siteUrl: boot.siteUrl,
    })
    const page = { ...input.page, title: input.page.title || boot.title || 'Untitled' }
    const out = await postJson(boot.publishUrl, { doc: input.doc, page, html: render.html, css: render.css, fonts: render.fonts })
    // Studio is a creation flow: hand off to the success page. The token
    // editor persists in place instead (Preview shows the result).
    if (boot.mode === 'studio') {
      const dest = (out['redirect'] as string) || (out['edit_url'] as string) || ''
      if (typeof dest === 'string' && dest) {
        window.location.href = dest
        return { message: 'Published — opening your post…' }
      }
    }
    return { message: 'Published' }
  },
  storage: {
    get: <T>(key: string, fallback: T): T => lsGet(key, fallback),
    set: (key: string, value: unknown) => lsSet(key, value),
  },
  media: {
    async upload(file: File): Promise<MediaAsset> {
      const fd = new FormData()
      fd.append('file', file)
      const res = await fetch('/api/assets/upload', { method: 'POST', body: fd })
      const data = (await res.json().catch(() => ({}))) as {
        success?: boolean
        error?: string
        asset?: { url: string }
      }
      if (!res.ok || !data.asset?.url) {
        throw new Error(data.error || (res.status === 401 ? 'Sign in to upload images' : `upload failed (${res.status})`))
      }
      return { url: data.asset.url }
    },
    /** Media library: pick a previous upload (or null on cancel). */
    async pick(): Promise<MediaAsset | null> {
      const out = await pickController.select()
      return out ? { url: out.url } : null
    },
    async readSvg(file: File): Promise<string> {
      return file.text()
    },
  },
  fontsCss: 'https://fonts.googleapis.com/css2',
  siteUrl: boot.siteUrl,
  exitUrl: boot.exitUrl,
  submitForm: async () => ({ ok: true, message: '' }),
  locale: 'en_US',
  pageStatus: boot.status,
  // Vendor AI agent (chat + tools that edit the doc live). Keys stay on
  // the server: the agent calls our OpenAI-compatible proxy at
  // /api/ai/llm, which resolves <provider>/<model> to the signed-in
  // user's stored OpenAI-driver providers. Three states:
  // - signed in WITH a usable provider: AI fully on;
  // - signed in WITHOUT one: pill visible but locked — picking it opens
  //   the add-a-provider guide (login alone must not masquerade as
  //   "Connected" over an empty model list);
  // - signed out: pill visible but locked — sign-in guide whose `next`
  //   lands returning users on the AI providers page.
  // Locked states make no AI requests.
  ai: boot.hasUser && boot.hasProvider
    ? { enabled: true, serverKeys: true, llmBase: '/api/ai/llm', allowCode: false, cloneEndpoint: null }
    : boot.hasUser
      ? {
          enabled: true,
          locked: true,
          serverKeys: true,
          llmBase: '/api/ai/llm',
          allowCode: false,
          cloneEndpoint: null,
          guide: { loginUrl: '/setting/ai', providersUrl: '/setting/ai' },
        }
      : {
          enabled: true,
          locked: true,
          serverKeys: true,
          llmBase: '/api/ai/llm',
          allowCode: false,
          cloneEndpoint: null,
          guide: { loginUrl: '/login?next=/setting/ai', registerUrl: '/register?next=/setting/ai' },
        },
}

window.__WEB_BUILDER_HOST__ = slugpostHost
