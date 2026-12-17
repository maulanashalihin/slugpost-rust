import { useEffect, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { AnimatePresence, motion } from 'motion/react'
import { BookmarkPlus, Globe, Keyboard, RotateCcw, Sparkles, X } from 'lucide-react'
import { defaultPageLayout, findSection } from './data'
import { getHost, hostAi, hostTemplate, hostThemeParts, siteLabel } from './host'
import { useB } from './store'
import type { PageLayout } from './types'
import { Segmented, Toggle, cn, ease } from './ui'
import { t } from './i18n'

export function Modal({ open, onClose, children, width = 520, top }: { open: boolean; onClose: () => void; children: ReactNode; width?: number; top?: boolean }) {
  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className={cn('fixed inset-0 z-[80] flex justify-center bg-black/55 p-6 backdrop-blur-[2px]', top ? 'items-start pt-[12vh]' : 'items-center')}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.18 }}
          onMouseDown={onClose}
        >
          <motion.div
            role="dialog"
            aria-modal="true"
            initial={{ opacity: 0, y: 12, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.98 }}
            transition={{ duration: 0.24, ease }}
            onMouseDown={(e) => e.stopPropagation()}
            style={{ width }}
            className="max-h-[80vh] max-w-full overflow-hidden rounded-2xl border border-white/10 bg-ink-850 text-ink-100 shadow-[0_40px_120px_-20px_rgba(0,0,0,.8)]"
          >
            {children}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  )
}

function Head({ icon: I, title, sub, onClose }: { icon: typeof Globe; title: string; sub?: string; onClose: () => void }) {
  return (
    <div className="flex items-start gap-3 border-b border-white/[0.07] px-5 py-4">
      <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-accent/15 text-accent-soft">
        <I size={17} />
      </span>
      <div className="min-w-0 flex-1">
        <h2 className="text-[15px] font-semibold">{title}</h2>
        {sub && <p className="mt-0.5 text-[12.5px] text-ink-400">{sub}</p>}
      </div>
      <button type="button" aria-label={t('Close')} onClick={onClose} className="grid size-8 place-items-center rounded-lg text-ink-400 hover:bg-white/[0.06] hover:text-white">
        <X size={16} />
      </button>
    </div>
  )
}

const field = 'w-full rounded-[10px] border border-white/[0.08] bg-ink-800 px-3 py-2.5 text-[14px] text-ink-100 outline-none transition placeholder:text-ink-500 focus:border-accent focus:ring-4 focus:ring-accent/20'

function slugify(t: string) {
  const map: Record<string, string> = { ç: 'c', ğ: 'g', ı: 'i', ö: 'o', ş: 's', ü: 'u' }
  return t
    .toLowerCase()
    .replace(/[çğıöşü]/g, (c) => map[c])
    .replace(/[^a-z0-9-]+/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-|-$/g, '')
}

/** While typing: lowercase + map invalid chars to '-', but keep hyphens as
 * typed (no trim/collapse) so a '-' keystroke is never swallowed. */
function sanitizeSlugInput(t: string) {
  const map: Record<string, string> = { ç: 'c', ğ: 'g', ı: 'i', ö: 'o', ş: 's', ü: 'u' }
  return t
    .toLowerCase()
    .replace(/[çğıöşü]/g, (c) => map[c])
    .replace(/[^a-z0-9-]+/g, '-')
}

function slugError(slug: string): string | null {
  if (!slug) return null
  if (!/^[a-z0-9-]+$/.test(slug)) return 'Only lowercase letters, numbers, and hyphens.'
  if (slug.length < 2) return 'Address is too short (min 2 characters).'
  return null
}

/** Template mode: a template has a name only; its address, SEO and layout come from the pages it shows on. */
function TemplateSettingsDialog() {
  const b = useB()
  const p = b.page
  const [saving, setSaving] = useState(false)
  const [saveErr, setSaveErr] = useState<string | null>(null)
  const close = () => b.setDialog(null)
  const saveAndClose = async () => {
    setSaving(true)
    setSaveErr(null)
    try {
      await getHost().saveDraft(b.doc, p)
      b.notify(t('Settings saved'))
      close()
    } catch (e) {
      setSaveErr(e instanceof Error && e.message ? e.message : t('Changes could not be saved'))
    } finally {
      setSaving(false)
    }
  }
  return (
    <>
      <Head icon={Globe} title={t('Template settings')} sub={t('The name of the template in the Theme Builder.')} onClose={close} />
      <div className="px-5 py-5">
        <label className="block">
          <span className="mb-1.5 block text-[12.5px] font-medium text-ink-300">{t('Template name')}</span>
          <input value={p.title} onChange={(e) => b.setPage({ ...p, title: e.target.value })} className={field} />
        </label>
        {saveErr && (
          <p role="alert" className="mt-3 rounded-lg bg-red-500/10 px-3 py-2 text-[12.5px] text-red-300">
            {saveErr}
          </p>
        )}
      </div>
      <div className="flex justify-end border-t border-white/[0.07] px-5 py-3">
        <button type="button" onClick={saveAndClose} disabled={saving} className="h-9 rounded-lg bg-accent px-4 text-[13px] font-semibold text-white hover:bg-[#6b89ff] disabled:opacity-60">
          {saving ? t('Saving…') : t('OK')}
        </button>
      </div>
    </>
  )
}

/** PageSettings.layout while the theme draws the header and footer templates (contract §11.4). */
function LayoutField() {
  const b = useB()
  const value: PageLayout = b.page.layout ?? defaultPageLayout(b.doc)
  return (
    <div className="block">
      <span className="mb-1.5 block text-[12.5px] font-medium text-ink-300">{t('Header & footer')}</span>
      <Segmented<PageLayout>
        id="page-layout"
        value={value}
        onChange={(v) => b.setPage({ ...b.page, layout: v })}
        options={[
          { value: 'site', label: t('Site templates') },
          { value: 'canvas', label: t('This page only (canvas)') },
        ]}
      />
      <p className="mt-1.5 text-[12px] text-ink-500">
        {value === 'site' ? t('The header and footer templates of the site show around this page.') : t('The page shows only its own sections, without the header and footer of the site.')}
      </p>
    </div>
  )
}

function PageSettingsDialog() {
  const b = useB()
  const p = b.page
  const set = (patch: Partial<typeof p>) => b.setPage({ ...p, ...patch })
  const [saving, setSaving] = useState(false)
  const [saveErr, setSaveErr] = useState<string | null>(null)
  const close = () => b.setDialog(null)
  const site = siteLabel()
  const url = `${site}/${p.slug || ''}`
  const addrErr = slugError(p.slug)
  if (hostTemplate()) return <TemplateSettingsDialog />
  const saveAndClose = async () => {
    const finalSlug = slugify(p.slug)
    const next = finalSlug !== p.slug ? { ...p, slug: finalSlug } : p
    if (finalSlug !== p.slug) b.setPage(next)
    const err = slugError(finalSlug)
    if (err) {
      setSaveErr(err)
      return
    }
    setSaving(true)
    setSaveErr(null)
    try {
      // Everything persists now, including a renamed Address (the editor
      // URL follows the rename, so drafting continues uninterrupted).
      await getHost().saveDraft(b.doc, next)
      b.notify(t('Settings saved'))
      close()
    } catch (e) {
      setSaveErr(e instanceof Error && e.message ? e.message : t('Changes could not be saved'))
    } finally {
      setSaving(false)
    }
  }
  return (
    <>
      <Head icon={Globe} title={t('Page settings')} sub={t('How should your page look on Google and when shared?')} onClose={close} />
      <div className="scroll-thin max-h-[60vh] space-y-4 overflow-y-auto px-5 py-5">
        <label className="block">
          <span className="mb-1.5 flex justify-between text-[12.5px] font-medium text-ink-300">
            {t('Page title')} <span className={cn(p.title.length > 60 ? 'text-amber-300' : 'text-ink-500')}>{p.title.length}/60</span>
          </span>
          <input value={p.title} onChange={(e) => set({ title: e.target.value })} className={field} />
        </label>
        <div className="block">
          <span className="mb-1.5 block text-[12.5px] font-medium text-ink-300">{t('Address')}</span>
          <div className="flex items-center rounded-[10px] border border-white/[0.08] bg-ink-800 pl-3 focus-within:border-accent">
            <span className="shrink-0 text-[14px] text-ink-500">{site}/</span>
            <input
              value={p.slug}
              placeholder={t('leave empty for the home page')}
              onChange={(e) => set({ slug: sanitizeSlugInput(e.target.value) })}
              onBlur={(e) => {
                const f = slugify(e.target.value)
                if (f !== e.target.value) set({ slug: f })
              }}
              aria-invalid={!!addrErr}
              className="w-full bg-transparent px-1 py-2.5 text-[14px] outline-none placeholder:text-ink-500"
            />
          </div>
          <p className="mt-1.5 text-[12px] text-ink-500">{t('Lowercase letters, numbers, and hyphens. Saving updates the address immediately.')}</p>
          {addrErr && (
            <p role="alert" className="mt-1.5 text-[12px] text-amber-300">
              {addrErr}
            </p>
          )}
        </div>
        <label className="block">
          <span className="mb-1.5 flex justify-between text-[12.5px] font-medium text-ink-300">
            {t('Description')} <span className={cn(p.description.length > 160 ? 'text-amber-300' : 'text-ink-500')}>{p.description.length}/160</span>
          </span>
          <textarea rows={3} value={p.description} onChange={(e) => set({ description: e.target.value })} className={cn(field, 'resize-none')} />
        </label>
        <div className="flex items-center justify-between rounded-[10px] bg-white/[0.03] px-3 py-2.5 ring-1 ring-white/[0.06]">
          <div>
            <div className="text-[13px] font-medium">{t('Show in search engines')}</div>
            <div className="text-[12px] text-ink-500">{t('When off, Google does not list this page.')}</div>
          </div>
          <Toggle label={t('Show in search engines')} on={p.indexable} onChange={(v) => set({ indexable: v })} />
        </div>
        {hostThemeParts() && <LayoutField />}
        <div>
          <div className="mb-2 text-[11px] font-semibold uppercase tracking-[.1em] text-ink-500">{t('Google preview')}</div>
          <div className="rounded-xl bg-white p-4 font-[Arial,sans-serif]">
            <div className="text-[12px] text-[#4d5156]">{url}</div>
            <div className="mt-0.5 truncate text-[18px] leading-snug text-[#1a0dab]">{p.title || t('Untitled page')}</div>
            <div className="mt-1 line-clamp-2 text-[13px] leading-[1.5] text-[#4d5156]">{p.description || t('No description yet.')}</div>
          </div>
        </div>
        {saveErr && (
          <p role="alert" className="rounded-lg bg-red-500/10 px-3 py-2 text-[12.5px] text-red-300">
            {saveErr}
          </p>
        )}
      </div>
      <div className="flex justify-end border-t border-white/[0.07] px-5 py-3">
        <button type="button" onClick={saveAndClose} disabled={saving || !!addrErr} className="h-9 rounded-lg bg-accent px-4 text-[13px] font-semibold text-white hover:bg-[#6b89ff] disabled:opacity-60">
          {saving ? t('Saving…') : t('OK')}
        </button>
      </div>
    </>
  )
}

export const SHORTCUTS: [string, string][] = [
  ['⌘ K', t('Command palette: search everything')],
  ['⌘ Z  /  ⇧ ⌘ Z', t('Undo / Redo')],
  ['⌘ C  /  ⌘ V', t('Copy section / paste below')],
  ['⌘ D', t('Duplicate section')],
  ['⌥ ↑  /  ⌥ ↓', t('Move section up / down')],
  ['⌫', t('Delete the selected section')],
  [t('Double-click'), t('Edit text on the page')],
  [t('Right-click'), t('Element and section menu')],
  ['P', t('Toggle preview')],
  ['/', t('Search widgets (Studio)')],
  ['Esc', t('Clear selection / close')],
  [t('Shift + drag'), t('Adjust spacing in 1px steps')],
  ['?', t('Open this list')],
]

function ShortcutsDialog() {
  const b = useB()
  return (
    <>
      <Head icon={Keyboard} title={t('Keyboard shortcuts')} sub={t('On Windows, use Ctrl instead of ⌘.')} onClose={() => b.setDialog(null)} />
      <div className="grid gap-px p-3">
        {SHORTCUTS.map(([k, d]) => (
          <div key={k} className="flex items-center justify-between rounded-lg px-3 py-2 hover:bg-white/[0.03]">
            <span className="text-[13px] text-ink-200">{d}</span>
            <kbd className="rounded-md bg-white/[0.07] px-2 py-1 font-mono text-[11px] text-ink-300">{k}</kbd>
          </div>
        ))}
      </div>
    </>
  )
}

function SaveDialog({ sectionId }: { sectionId: string }) {
  const b = useB()
  const s = findSection(b.doc, sectionId)
  const [name, setName] = useState(s ? t('{name} · custom', { name: s.name }) : '')
  useEffect(() => setName(s ? t('{name} · custom', { name: s.name }) : ''), [s?.id]) // eslint-disable-line react-hooks/exhaustive-deps
  const close = () => b.setDialog(null)
  const save = () => {
    b.saveComponent(sectionId, name.trim())
    close()
  }
  return (
    <>
      <Head icon={BookmarkPlus} title={t('Save as component')} sub={t('You can add the saved section, with all its settings, anywhere again.')} onClose={close} />
      <div className="px-5 py-5">
        <input autoFocus value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && save()} className={field} placeholder={t('Component name')} />
      </div>
      <div className="flex justify-end gap-2 border-t border-white/[0.07] px-5 py-3">
        <button type="button" onClick={close} className="h-9 rounded-lg px-4 text-[13px] font-medium text-ink-300 hover:bg-white/[0.06]">
          {t('Cancel')}
        </button>
        <button type="button" onClick={save} className="h-9 rounded-lg bg-accent px-4 text-[13px] font-semibold text-white hover:bg-[#6b89ff]">
          {t('Save')}
        </button>
      </div>
    </>
  )
}

function ResetDialog() {
  const b = useB()
  const close = () => b.setDialog(null)
  const reset = () => {
    close()
    b.resetPage()
  }
  return (
    <>
      <Head icon={RotateCcw} title={t('Reset the page?')} sub={t('All changes on this page are removed and the page returns to its starting state.')} onClose={close} />
      <div className="flex justify-end gap-2 px-5 py-3">
        <button type="button" autoFocus onClick={close} className="h-9 rounded-lg px-4 text-[13px] font-medium text-ink-300 hover:bg-white/[0.06]">
          {t('Cancel')}
        </button>
        <button type="button" onClick={reset} className="h-9 rounded-lg bg-red-500/90 px-4 text-[13px] font-semibold text-white hover:bg-red-500">
          {t('Reset the page')}
        </button>
      </div>
    </>
  )
}

/**
 * Locked AI: the AI pill stays visible, and picking it lands here instead
 * of in AI mode. Two variants follow the host's guide shape: signed-out
 * visitors get the sign-in path (sign in → add a provider → come back);
 * signed-in users without a usable provider get the shorter
 * add-a-provider path (Settings → AI → come back).
 */
function AiGuideDialog() {
  const b = useB()
  const close = () => b.setDialog(null)
  const guide = hostAi().guide
  const providersUrl = guide?.providersUrl
  const loginUrl = guide?.loginUrl ?? '/login'
  const backStep: [string, string] = [
    t('Come back and pick AI'),
    t('Open this builder again, switch to AI, and describe the change — the assistant edits the page live, and every change can be undone.'),
  ]
  const steps: [string, string][] = providersUrl
    ? [
        [
          t('Add a provider in Settings → AI'),
          t('OpenRouter is recommended — a free account key works with its built-in free models. Any OpenAI-compatible provider works too.'),
        ],
        [
          t('Paste your key and save'),
          t('The key lives on the server — never in the page. Keep “Set as default provider” on.'),
        ],
        backStep,
      ]
    : [
        [
          t('Sign in or create an account'),
          t('Provider keys are stored per account on the server, so the AI Assistant needs a signed-in session. Your draft on this page stays in this browser.'),
        ],
        [
          t('Add a provider in Settings → AI'),
          t('Paste an OpenAI-compatible base URL and your API key, pick the models you want, and set a default. The key lives on the server — never in the page.'),
        ],
        backStep,
      ]
  return (
    <>
      <Head
        icon={Sparkles}
        title={t('Turn on the AI Assistant')}
        sub={providersUrl ? t('Add a provider first — it takes a minute.') : t('Edit the page by chatting — after a one-time setup.')}
        onClose={close}
      />
      <div className="scroll-thin max-h-[60vh] space-y-3 overflow-y-auto px-5 py-5">
        {steps.map(([title, desc], i) => (
          <div key={title} className="flex gap-3 rounded-xl bg-white/[0.03] px-3.5 py-3 ring-1 ring-white/[0.06]">
            <span className="grid size-8 shrink-0 place-items-center rounded-full bg-accent/15 text-[13px] font-semibold text-accent-soft">{i + 1}</span>
            <div className="min-w-0">
              <div className="text-[13px] font-medium text-ink-100">{title}</div>
              <p className="mt-0.5 text-[12px] leading-relaxed text-ink-500">{desc}</p>
            </div>
          </div>
        ))}
      </div>
      <div className="flex justify-end gap-2 border-t border-white/[0.07] px-5 py-3">
        {guide?.registerUrl && (
          <a href={guide.registerUrl} className="inline-flex h-9 items-center rounded-lg px-4 text-[13px] font-medium text-ink-300 hover:bg-white/[0.06]">
            {t('Create account')}
          </a>
        )}
        <button type="button" onClick={close} className="h-9 rounded-lg px-4 text-[13px] font-medium text-ink-300 hover:bg-white/[0.06]">
          {t('Cancel')}
        </button>
        <a href={providersUrl ?? loginUrl} autoFocus className="inline-flex h-9 items-center rounded-lg bg-accent px-4 text-[13px] font-semibold text-white hover:bg-[#6b89ff]">
          {providersUrl ? t('Open AI settings') : t('Sign in to continue')}
        </a>
      </div>
    </>
  )
}

export function Dialogs() {
  const b = useB()
  const d = b.dialog
  return (
    <Modal open={!!d} onClose={() => b.setDialog(null)} width={d === 'shortcuts' ? 460 : 520}>
      {d === 'settings' && <PageSettingsDialog />}
      {d === 'shortcuts' && <ShortcutsDialog />}
      {d === 'reset' && <ResetDialog />}
      {d === 'ai-guide' && <AiGuideDialog />}
      {d && typeof d === 'object' && <SaveDialog sectionId={d.save} />}
    </Modal>
  )
}
