import { FONT_PRESETS, presetPatch } from '../fonts'
import { FONT_PAIRS, IMAGES, KINDS, createSection, getValue, uid } from '../data'
import { toPlain } from '../rich'
import { insertBounds, type BuilderApi } from '../store'
import type { CornerId, Device, DocState, FontPairId, Section, SectionKind } from '../types'
import { jobResult, startImageJob, waitForJobs } from './images'
import { guideAnswer } from './knowledge'
import { cloneSteps, type CloneResult } from './clone'

/* ---------- Types ---------- */
export interface Target {
  sectionId: string
  el?: string
}

export type Step =
  | { kind: 'say'; text: string }
  | { kind: 'wait'; ms: number }
  | { kind: 'type'; target: Target & { el: string }; text: string; label: string }
  | { kind: 'do'; label: string; target?: Target; run: (api: AgentApi) => void }
  | { kind: 'device'; device: Device; label: string }

export type AgentApi = Pick<
  BuilderApi,
  'doc' | 'dispatch' | 'setDevice' | 'setMode' | 'setPreview' | 'select' | 'setDialog' | 'setPaletteOpen' | 'setStudioTab' | 'setBasicView' | 'page' | 'setPage' | 'publish'
>

export interface Attachment {
  id: string
  name: string
  size: number
  kind: 'image' | 'text' | 'pdf' | 'file'
  url?: string
  /** Base64 payload (no data: prefix) for sending images to a live model. */
  data?: string
  mediaType?: string
  text?: string
  pages?: number
  loading?: boolean
  error?: string
}

export interface Plan {
  steps: Step[]
  suggestions?: string[]
}

export const isAction = (s: Step): s is Extract<Step, { label: string }> => 'label' in s

/* ---------- Vocabulary ---------- */
const COLORS: [RegExp, string, string][] = [
  [/lacivert/, '#1e3a8a', 'lacivert'],
  [/mavi/, '#4058e3', 'mavi'],
  [/mor|eflatun/, '#7047eb', 'mor'],
  [/yeşil/, '#0f9b6c', 'yeşil'],
  [/turuncu/, '#e8590c', 'turuncu'],
  [/pembe/, '#d6336c', 'pembe'],
  [/kırmızı/, '#dc2626', 'kırmızı'],
  [/sarı|altın/, '#ca8a04', 'altın sarısı'],
  [/siyah|grafit|gri/, '#2b2d33', 'grafit'],
]

const KIND_WORDS: [RegExp, SectionKind][] = [
  [/sss|sık sorulan|soru/, 'faq'],
  [/özellik/, 'features'],
  [/yorum|referans|müşteri sözü/, 'quote'],
  [/adım|süreç/, 'steps'],
  [/iletişim|form/, 'form'],
  [/görsel ve yazı|hikaye|hikâye/, 'media'],
  [/duyuru|şerit/, 'banner'],
  [/çağrı|cta|harekete/, 'cta'],
  [/karşılama|hero|giriş bölüm/, 'hero'],
  [/video|büyük görsel/, 'image'],
  [/yazı bloğu|metin bloğu|paragraf bölüm/, 'text'],
  [/html|kod/, 'html'],
  [/alt bilgi|footer/, 'footer'],
]

const TITLE_FIELD: Partial<Record<SectionKind, string>> = { banner: 'text', quote: 'quote', image: 'caption', footer: 'brand', nav: 'brand' }
const mainField = (k: SectionKind) => TITLE_FIELD[k] ?? (KINDS[k].fields.some((f) => f.key === 'title') ? 'title' : KINDS[k].fields[0]?.key)

const quoted = (t: string) => t.match(/["“”«»'‘’](.+?)["“”«»'‘’]/)?.[1]?.trim()
const kindIn = (t: string) => KIND_WORDS.find(([re]) => re.test(t))?.[1]

/* ---------- Building blocks ---------- */
const say = (text: string): Step => ({ kind: 'say', text })
const type = (s: Section, el: string, text: string, label: string): Step => ({ kind: 'type', target: { sectionId: s.id, el }, text, label })

function insertSteps(doc: DocState, kind: SectionKind, title?: string, at?: number): { steps: Step[]; section: Section } {
  const section = createSection(kind)
  const field = mainField(kind)
  const index = at ?? insertBounds(doc.sections).max
  const finalTitle = title ?? (field ? getValue(section, field) : '')
  if (field) section.content[field] = ''
  const steps: Step[] = [{ kind: 'do', label: `${KINDS[kind].name} section added`, target: { sectionId: section.id }, run: (api) => api.dispatch({ type: 'insert', section, index }) }]
  if (field && finalTitle) steps.push({ kind: 'type', target: { sectionId: section.id, el: field }, text: finalTitle, label: `${KINDS[kind].name} headline written` })
  return { steps, section }
}

/* ---------- Demo ---------- */
function demoPlan(doc: DocState): Plan {
  const hero = doc.sections.find((s) => s.kind === 'hero')
  const features = doc.sections.find((s) => s.kind === 'features')
  const steps: Step[] = [say('Demo starting! You’ll see every change I make on your page live; the purple cursor shows where I’m working. Press Stop anytime.\n\n')]
  if (hero) {
    steps.push(say('First, I’m refreshing the hero headline with a clearer message.\n'))
    steps.push(type(hero, 'title', 'Your site,', 'Hero headline written'))
    steps.push(type(hero, 'accent', 'with AI in minutes.', 'Accent line written'))
    steps.push(type(hero, 'body', 'Slugpost is a single binary with one database file. The AI assistant edits your pages for you — you just say what you want.', 'Body text written'))
    steps.push(say('I’m switching the brand color to a fresher green.\n'))
    steps.push({ kind: 'do', label: 'Brand color set to green', target: { sectionId: hero.id }, run: (api) => api.dispatch({ type: 'site', patch: { brand: '#0f9b6c' } }) })
  }
  if (features) {
    const item = { id: uid('i'), title: '', text: '', icon: 'zap' }
    steps.push(say('I’m adding a new card to the features section.\n'))
    steps.push({ kind: 'do', label: 'New feature card added', target: { sectionId: features.id }, run: (api) => api.dispatch({ type: 'addItem', id: features.id, item }) })
    steps.push({ kind: 'type', target: { sectionId: features.id, el: `items.${item.id}.title` }, text: 'AI assistant', label: 'Card title written' })
    steps.push({ kind: 'type', target: { sectionId: features.id, el: `items.${item.id}.text` }, text: 'Edit your page by chatting; every change can be undone.', label: 'Card text written' })
  }
  steps.push(say('I’m switching to a more modern typeface for the headlines.\n'))
  steps.push({ kind: 'do', label: 'Font style set to Modern', target: hero ? { sectionId: hero.id, el: 'title' } : undefined, run: (api) => api.dispatch({ type: 'site', patch: presetPatch(FONT_PRESETS.find((p) => p.id === 'modern')!) }) })
  steps.push(say('I’m adding a contact form at the end of the page.\n'))
  steps.push(...insertSteps(doc, 'form', 'Let’s talk about your project.').steps)
  steps.push(say('Finally, let’s see how it looks on the phone.\n'))
  steps.push({ kind: 'device', device: 'mobile', label: 'Mobile view checked' })
  steps.push({ kind: 'wait', ms: 1800 })
  steps.push({ kind: 'device', device: 'desktop', label: 'Back to desktop' })
  steps.push(say('\nDemo complete! I changed the headline, color and typeface, and added a new feature card and contact form. To undo it all with one click, press “Undo” on this message.'))
  return { steps, suggestions: ['Make the color purple', 'Add an FAQ section', 'Dark theme', 'Round the corners'] }
}

/* ---------- "X sitesi yap": topic site with downloaded photos ---------- */
interface SiteCopy { re: RegExp; query: string; brand: string; title: string; accent: string; body: string; cta: string; mediaTitle: string; mediaBody: string; caption: string; color: string }
const SITES: SiteCopy[] = [
  { re: /veteriner|pet ?shop|hayvan/, query: 'veterinarian dog', brand: 'Paws Veterinary Clinic', title: 'Your friends', accent: 'in good hands.', body: 'Vaccination, check-ups, surgery and 24/7 emergency care. Our experienced vets look after your cats and dogs with love.', cta: 'Book a visit', mediaTitle: 'Modern clinic, caring team', mediaBody: 'From digital X-rays to our lab and operating room, everything from diagnosis to treatment under one roof. At every visit we share your pet’s health history with you.', caption: 'At our clinic, every patient is family.', color: '#0f9b6c' },
  { re: /kafe|cafe|kahve/, query: 'coffee shop', brand: 'Corner Coffee', title: 'Start the day', accent: 'with a good coffee.', body: 'Freshly roasted beans, homemade desserts and a cozy corner. Your neighborhood coffee shop is open every morning at 7:30.', cta: 'See the menu', mediaTitle: 'Care in every cup', mediaBody: 'We pick our beans from small producers and roast them ourselves every week. Filter, espresso or cold brew — always with the same care.', caption: 'A morning at the barista counter.', color: '#a16207' },
  { re: /diş|dental/, query: 'dentist clinic', brand: 'Smile Dental Clinic', title: 'Healthy smiles', accent: 'at one address.', body: 'Implants, orthodontics, cosmetic dentistry and children’s treatments. A comfortable experience with painless treatment methods.', cta: 'Book a visit', mediaTitle: 'Friendly expert team', mediaBody: 'With digital imaging and sterile treatment rooms, we walk you through every step. We build your personal treatment plan together at the first visit.', caption: 'One of our modern treatment rooms.', color: '#0e7490' },
  { re: /restoran|lokanta|yemek/, query: 'restaurant food', brand: 'Sofra', title: 'Seasonal flavors', accent: 'on your table.', body: 'Seasonal menus from fresh ingredients sourced from local producers. Book lunch or dinner with us.', cta: 'Make a reservation', mediaTitle: 'From our kitchen', mediaBody: 'Our chef picks the day’s menu from the market every morning. We await you with wood-fired bread and homemade desserts.', caption: 'A moment from evening service.', color: '#c2410c' },
]

const siteTopic = (t: string) => t.match(/^(.+?)\s+(?:web\s+)?(?:sitesi|sayfası)\s+(?:yap|oluştur|kur|hazırla|tasarla)/)?.[1]?.trim()

function sitePlan(topic: string, doc: DocState): Plan {
  const word = topic.split(/\s+/).pop() ?? topic
  const cap = word.charAt(0).toLocaleUpperCase('tr') + word.slice(1)
  const c: SiteCopy = SITES.find((x) => x.re.test(topic)) ?? {
    re: /./, query: word, brand: cap, title: `${cap}`, accent: 'your new address.', body: `Everything you are looking for about ${cap} is right here. Browse our services and reach out with your questions.`, cta: 'Get in touch',
    mediaTitle: 'Get to know us', mediaBody: `Years of experience, delivering reliable and careful work in ${word}.`, caption: `A glimpse of the world of ${cap}.`, color: '#4058e3',
  }
  const job = startImageJob({ query: c.query, count: 4, orientation: 'landscape' })
  const img = (i: number) => {
    const imgs = jobResult(job).images
    return imgs.length ? imgs[i % imgs.length].url : IMAGES[i % IMAGES.length].url
  }
  const nav = doc.sections.find((s) => s.kind === 'nav')
  const hero = doc.sections.find((s) => s.kind === 'hero')
  const media = doc.sections.find((s) => s.kind === 'media')
  const big = doc.sections.find((s) => s.kind === 'image')
  const steps: Step[] = [
    say(`Looking for openly licensed photos for the “${topic}” site (“${c.query}”)…\n`),
    {
      kind: 'say',
      get text() {
        const r = job.value
        if (!job.done) return 'Images are still downloading; continuing with stock images.\n'
        if (!r.images.length) return `I couldn’t download images${r.error ? ` (${r.error})` : ''}; continuing with stock images.\n`
        return `Downloaded ${r.images.length} images (${[...new Set(r.images.map((i) => i.license))].join(', ')}). Now I’m tailoring the page for ${topic}.\n`
      },
    },
    { kind: 'do', label: 'Brand color changed', target: hero ? { sectionId: hero.id } : undefined, run: (api) => api.dispatch({ type: 'site', patch: { brand: c.color } }) },
  ]
  if (nav) steps.push(type(nav, 'brand', c.brand, 'Site name written'))
  if (hero) {
    steps.push(type(hero, 'title', c.title, 'Hero headline written'), type(hero, 'accent', c.accent, 'Accent line written'), type(hero, 'body', c.body, 'Body text written'), type(hero, 'primary', c.cta, 'Primary button written'))
    steps.push({ kind: 'do', label: 'Hero image placed', target: { sectionId: hero.id, el: 'image' }, run: (api) => {
      api.dispatch({ type: 'content', id: hero.id, key: 'visual', value: 'image', label: 'Image changed' })
      api.dispatch({ type: 'field', id: hero.id, el: 'image', value: img(0) })
    } })
  }
  if (media) {
    steps.push(say('Writing the media section for the topic too.\n'), type(media, 'title', c.mediaTitle, 'Media headline written'), type(media, 'body', c.mediaBody, 'Media text written'))
    steps.push({ kind: 'do', label: 'Media image placed', target: { sectionId: media.id, el: 'image' }, run: (api) => api.dispatch({ type: 'field', id: media.id, el: 'image', value: img(1) }) })
  } else {
    const { steps: ins, section } = insertSteps(doc, 'media', c.mediaTitle)
    steps.push(say('Adding a media section.\n'), ...ins, { kind: 'do', label: 'Media image placed', target: { sectionId: section.id, el: 'image' }, run: (api) => api.dispatch({ type: 'field', id: section.id, el: 'image', value: img(1) }) })
  }
  if (big) {
    steps.push({ kind: 'do', label: 'Large image changed', target: { sectionId: big.id, el: 'image' }, run: (api) => api.dispatch({ type: 'field', id: big.id, el: 'image', value: img(2) }) })
    steps.push(type(big, 'caption', c.caption, 'Caption written'))
  }
  steps.push({
    kind: 'say',
    get text() {
      const imgs = (job.done ? job.value.images : []).slice(0, big ? 3 : 2)
      return `\nDone! I updated the headlines, color and photos for the ${topic} site.${imgs.length ? ` Photos are Creative Commons licensed; credits are in public/ai-images/credits.json (${[...new Set(imgs.map((i) => i.credit.split(' · ')[0]))].slice(0, 3).join(', ')}).` : ''} If you don’t like it, press “Undo”.`
    },
  })
  return { steps: waitForJobs(steps, 1, [job]), suggestions: ['Add an FAQ section', 'Dark theme', 'Show mobile view', 'Round the corners'] }
}

/* ---------- Attachments ---------- */
function attachmentPlan(text: string, doc: DocState, files: Attachment[]): Step[] {
  const steps: Step[] = []
  for (const f of files) {
    if (f.kind === 'image' && f.url) {
      const url = f.url
      const hero = doc.sections.find((s) => s.kind === 'hero')
      if (/arka ?plan/.test(text)) {
        const target = hero ?? doc.sections[1]
        if (!target) continue
        steps.push(say(`Setting “${f.name}” as the background of the ${target.name} section.\n`))
        steps.push({ kind: 'do', label: 'Background photo set', target: { sectionId: target.id }, run: (api) => api.dispatch({ type: 'bg', id: target.id, patch: { type: 'image', image: url, overlay: 55 } }) })
      } else if (hero && /karşılama|hero|sağ|üst/.test(text)) {
        steps.push(say(`Placing “${f.name}” in the hero section.\n`))
        steps.push({ kind: 'do', label: 'Hero image changed', target: { sectionId: hero.id }, run: (api) => {
          api.dispatch({ type: 'content', id: hero.id, key: 'visual', value: 'image', label: 'Image changed' })
          api.dispatch({ type: 'field', id: hero.id, el: 'image', value: url })
        } })
      } else {
        const media = doc.sections.find((s) => s.kind === 'media' || s.kind === 'image')
        if (media) {
          steps.push(say(`Putting “${f.name}” into the ${media.name} section.\n`))
          steps.push({ kind: 'do', label: `${media.name} image changed`, target: { sectionId: media.id, el: 'image' }, run: (api) => api.dispatch({ type: 'field', id: media.id, el: 'image', value: url }) })
        } else {
          const { steps: ins, section } = insertSteps(doc, 'media')
          section.content.image = url
          steps.push(say('Adding a new media section to show the image.\n'), ...ins)
        }
      }
    } else if ((f.kind === 'text' || f.kind === 'pdf') && f.text) {
      const lines = f.text
        .split(/\n+/)
        .map((l) => l.trim())
        .filter(Boolean)
      const words = f.text.split(/\s+/).filter(Boolean).length
      steps.push(say(`I read “${f.name}” (${words} words${f.pages ? `, ${f.pages} pages` : ''}).\n`))
      if (/sss|soru/.test(text)) {
        const qs = lines.filter((l) => l.endsWith('?')).slice(0, 6)
        const faq = doc.sections.find((s) => s.kind === 'faq')
        if (faq && qs.length) {
          qs.forEach((q, i) => {
            const answer = lines[lines.indexOf(q) + 1] && !lines[lines.indexOf(q) + 1].endsWith('?') ? lines[lines.indexOf(q) + 1] : 'We’ll add the answer soon.'
            const item = { id: uid('i'), title: '', text: '' }
            steps.push({ kind: 'do', label: `Question ${i + 1} added`, target: { sectionId: faq.id }, run: (api) => api.dispatch({ type: 'addItem', id: faq.id, item }) })
            steps.push({ kind: 'type', target: { sectionId: faq.id, el: `items.${item.id}.title` }, text: q, label: 'Question written' })
            steps.push({ kind: 'type', target: { sectionId: faq.id, el: `items.${item.id}.text` }, text: answer.slice(0, 220), label: 'Answer written' })
          })
          continue
        }
      }
      const title = (lines[0] ?? f.name).slice(0, 80)
      const body = lines.slice(1).join(' ').slice(0, 420) || 'Content transferred from the document.'
      const { steps: ins, section } = insertSteps(doc, 'text', title)
      section.content.body = ''
      steps.push(say('Transferring the content into a new text block.\n'), ...ins, { kind: 'type', target: { sectionId: section.id, el: 'body' }, text: body, label: 'Document text transferred' })
    } else if (f.kind === 'pdf') {
      steps.push(say(`I couldn’t extract readable text from “${f.name}” (it may be scanned or encrypted). Attach it as .txt and I’ll transfer it right away.\n`))
    } else if (f.kind === 'file') {
      steps.push(say(`I can’t process the “${f.name}” file type yet; send an image, .txt, .md, .csv or .pdf.\n`))
    }
  }
  return steps
}

/* ---------- Main planner ---------- */
export function plan(input: string, doc: DocState, ctx: { selection: Target | null; attachments: Attachment[]; clone?: CloneResult | { error: string } }): Plan {
  const t = input.toLocaleLowerCase('tr').trim()
  if (ctx.clone) {
    if ('error' in ctx.clone) return { steps: [say(`I couldn’t clone the site: ${ctx.clone.error}`)], suggestions: ['Check the address and try again'] }
    return { steps: cloneSteps(ctx.clone, doc, { replace: true, say: true }).steps, suggestions: ['How does it look on mobile?', 'Change the brand color', 'Undo'] }
  }
  if (/\bdemo\b/.test(t)) return demoPlan(doc)
  const topic = siteTopic(t)
  if (topic && !ctx.attachments.length) return sitePlan(topic, doc)

  const steps: Step[] = []
  const q = quoted(input)
  const hero = doc.sections.find((s) => s.kind === 'hero')
  const sel = ctx.selection ? doc.sections.find((s) => s.id === ctx.selection!.sectionId) : undefined

  if (ctx.attachments.length) steps.push(...attachmentPlan(t, doc, ctx.attachments))

  // Selected element as context: "bunu kısalt", "şöyle yaz: '…'"
  if (sel && ctx.selection?.el) {
    const el = ctx.selection.el
    const current = toPlain(getValue(sel, el))
    const isText = current && !/^https?:|^blob:/.test(current)
    if (isText && q && !/ekle|başlık/.test(t)) {
      steps.push(say('Updating the selected element with your text.\n'), type(sel, el, q, 'Selected element updated'))
    } else if (isText && /kısalt|kısa/.test(t)) {
      const short = current.split(/[,.:;!?—–]/)[0].split(/\s+/).slice(0, 7).join(' ')
      steps.push(say('Shortening the selected text.\n'), type(sel, el, short, 'Text shortened'))
    } else if (isText && /uzat|detay|genişlet/.test(t)) {
      steps.push(say('Adding a bit more detail to the selected text.\n'), type(sel, el, `${current.replace(/[.!]$/, '')}. Plus, setup only takes a few minutes.`, 'Text expanded'))
    } else if (isText && /büyük harf/.test(t)) {
      steps.push(type(sel, el, current.toLocaleUpperCase('tr'), 'Converted to uppercase'))
    }
  }

  if (/geri al/.test(t)) steps.push({ kind: 'do', label: 'Last change undone', run: (api) => api.dispatch({ type: 'undo' }) })

  const device: Device | null = /mobil|telefon/.test(t) ? 'mobile' : /tablet/.test(t) ? 'tablet' : /masaüstü|bilgisayar/.test(t) ? 'desktop' : null
  if (device && !/ekle/.test(t)) steps.push({ kind: 'device', device, label: `${device === 'mobile' ? 'Mobile' : device === 'tablet' ? 'Tablet' : 'Desktop'} view` })

  const color = COLORS.find(([re]) => re.test(t))
  if (color && !/arka ?plan fotoğraf/.test(t)) {
    steps.push(say(`Making the brand color ${color[2]}; buttons and brand-colored sections will change together.\n`))
    steps.push({ kind: 'do', label: `Brand color set to ${color[2]}`, target: hero ? { sectionId: hero.id } : undefined, run: (api) => api.dispatch({ type: 'site', patch: { brand: color[1] } }) })
  }

  const font: FontPairId | null = /zarif|serif|klasik/.test(t) ? 'elegant' : /modern/.test(t) ? 'modern' : /sade|minimal/.test(t) && /yazı|font/.test(t) ? 'plain' : null
  if (font) steps.push({ kind: 'do', label: `Font style set to ${FONT_PAIRS[font].name}`, target: hero ? { sectionId: hero.id, el: 'title' } : undefined, run: (api) => api.dispatch({ type: 'site', patch: presetPatch(FONT_PRESETS.find((p) => p.id === font)!) }) })

  const corner: CornerId | null = /yuvarlak/.test(t) ? 'round' : /keskin|köşeli/.test(t) ? 'sharp' : /yumuşak/.test(t) ? 'soft' : null
  if (corner) steps.push({ kind: 'do', label: `Corners set to ${corner === 'round' ? 'round' : corner === 'sharp' ? 'sharp' : 'soft'}`, run: (api) => api.dispatch({ type: 'site', patch: { corners: corner } }) })

  if (/koyu tema|karanlık|dark/.test(t)) {
    const light = doc.sections.filter((s) => (s.style.palette === 'light' || s.style.palette === 'soft' || s.style.palette === 'sand') && !s.hidden)
    steps.push(say('Converting light sections to the dark theme.\n'))
    light.forEach((s) => steps.push({ kind: 'do', label: `${s.name} darkened`, target: { sectionId: s.id }, run: (api) => api.dispatch({ type: 'style', id: s.id, patch: { palette: 'dark', bg: undefined }, label: 'Dark theme' }) }))
  } else if (/açık tema|aydınlık|light/.test(t)) {
    const dark = doc.sections.filter((s) => s.style.palette === 'dark' && s.kind !== 'nav' && s.kind !== 'footer')
    steps.push(say('Converting dark sections to the light theme.\n'))
    dark.forEach((s) => steps.push({ kind: 'do', label: `${s.name} lightened`, target: { sectionId: s.id }, run: (api) => api.dispatch({ type: 'style', id: s.id, patch: { palette: 'light', bg: undefined }, label: 'Light theme' }) }))
  }

  const kind = kindIn(t)
  if (kind && /ekle|oluştur|koy|yeni/.test(t) && kind !== 'nav' && kind !== 'footer') {
    steps.push(say(`Adding a ${KINDS[kind].name.toLocaleLowerCase('tr')} section at the end of the page.\n`), ...insertSteps(doc, kind, q).steps)
  } else if (kind && /sil|kaldır/.test(t)) {
    const target = doc.sections.find((s) => s.kind === kind && !KINDS[s.kind].pinned)
    if (target) steps.push({ kind: 'do', label: `${target.name} deleted`, target: { sectionId: target.id }, run: (api) => api.dispatch({ type: 'remove', id: target.id }) })
    else steps.push(say(`I couldn’t find a ${KINDS[kind].name.toLocaleLowerCase('tr')} section to delete.\n`))
  } else if (kind && /gizle/.test(t)) {
    const target = doc.sections.find((s) => s.kind === kind && !s.hidden)
    if (target) steps.push({ kind: 'do', label: `${target.name} hidden`, target: { sectionId: target.id }, run: (api) => api.dispatch({ type: 'toggleHidden', id: target.id }) })
  } else if (kind && /göster/.test(t)) {
    const target = doc.sections.find((s) => s.kind === kind && s.hidden)
    if (target) steps.push({ kind: 'do', label: `${target.name} shown`, target: { sectionId: target.id }, run: (api) => api.dispatch({ type: 'toggleHidden', id: target.id }) })
  }

  if (hero && /başlık/.test(t) && !(kind && /ekle/.test(t))) {
    if (q) steps.push(say('Updating the hero headline.\n'), type(hero, 'title', q, 'Hero headline written'))
    else if (/kısa|kısalt|net/.test(t)) steps.push(say('Making the headline shorter and clearer.\n'), type(hero, 'title', 'Faster.', 'Headline shortened'), type(hero, 'accent', 'Simpler.', 'Accent line shortened'))
  }
  if (hero && /buton/.test(t) && q && !sel) steps.push(type(hero, 'primary', q, 'Primary button text changed'))

  if (steps.filter(isAction).length === 0 && !steps.some((s) => s.kind === 'say')) {
    const guide = guideAnswer(input)
    if (guide) return { steps: [say(guide)], suggestions: ['What are the shortcuts?', 'How do I add a section?', 'What is Studio mode?'] }
    return {
      steps: [
        say(
          'I didn’t quite get that, but here’s what I can do:\n• Change colors: “make the color purple”\n• Add a section: “add an FAQ section”, “add a contact form”\n• Write a headline: headline “My new headline”\n• Theme: “dark theme”, “round the corners”\n• Select an element on the page, then: “shorten this”\n• Attach an image, .txt or .pdf to transfer content\n\nOr type “demo” to see everything I can do.',
        ),
      ],
      suggestions: ['demo', 'Make the color orange', 'Add an FAQ section', 'Dark theme'],
    }
  }
  if (steps.some(isAction)) steps.push(say('\nAll done! I made the changes; if you don’t like them, press “Undo”.'))
  return { steps, suggestions: ['Round the corners', 'Make the font style elegant', 'Show mobile view', 'demo'] }
}

/* ---------- Files ---------- */
async function inflate(bytes: Uint8Array) {
  const stream = new Blob([bytes as BlobPart]).stream().pipeThrough(new DecompressionStream('deflate'))
  return new TextDecoder('latin1').decode(await new Response(stream).arrayBuffer())
}

function pdfStrings(content: string) {
  const out: string[] = []
  const unescape = (s: string) => s.replace(/\\([nrt()\\])/g, (_, c) => ({ n: '\n', r: '', t: ' ', '(': '(', ')': ')', '\\': '\\' })[c as 'n'] ?? c)
  for (const m of content.matchAll(/\[(.*?)\]\s*TJ|\(((?:\\.|[^\\)])*)\)\s*(?:Tj|')/gs)) {
    if (m[1]) out.push([...m[1].matchAll(/\(((?:\\.|[^\\)])*)\)/g)].map((x) => unescape(x[1])).join(''))
    else if (m[2]) out.push(unescape(m[2]))
  }
  return out
}

/** Best-effort text extraction from simple (Flate-compressed) PDFs. */
export async function extractPdf(buf: ArrayBuffer): Promise<{ text: string; pages: number }> {
  const bytes = new Uint8Array(buf)
  const raw = new TextDecoder('latin1').decode(bytes)
  const pages = (raw.match(/\/Type\s*\/Page(?!s)/g) ?? []).length
  const parts: string[] = []
  const re = /stream\r?\n/g
  let m: RegExpExecArray | null
  while ((m = re.exec(raw))) {
    const start = m.index + m[0].length
    const end = raw.indexOf('endstream', start)
    if (end < 0) break
    let seg = bytes.slice(start, end)
    while (seg.length && (seg[seg.length - 1] === 10 || seg[seg.length - 1] === 13)) seg = seg.slice(0, -1)
    let content = ''
    try {
      content = await inflate(seg)
    } catch {
      content = new TextDecoder('latin1').decode(seg)
    }
    parts.push(...pdfStrings(content))
    re.lastIndex = end
  }
  return { text: parts.join('\n').replace(/[ \t]+/g, ' ').trim(), pages }
}

export async function readAttachment(file: File): Promise<Attachment> {
  const base = { id: uid('f'), name: file.name, size: file.size }
  if (file.type.startsWith('image/')) {
    const url = URL.createObjectURL(file)
    // Providers cap image payloads around 5 MB; larger files stay usable on the page only.
    if (file.size > 4_500_000 || !/^image\/(png|jpe?g|gif|webp)$/.test(file.type)) return { ...base, kind: 'image', url }
    const dataUrl = await new Promise<string>((res, rej) => {
      const r = new FileReader()
      r.onload = () => res(String(r.result))
      r.onerror = () => rej(r.error)
      r.readAsDataURL(file)
    }).catch(() => '')
    return { ...base, kind: 'image', url, data: dataUrl.split(',')[1], mediaType: file.type }
  }
  if (/\.(txt|md|csv|json)$/i.test(file.name) || file.type.startsWith('text/')) return { ...base, kind: 'text', text: (await file.text()).slice(0, 20000) }
  if (/\.pdf$/i.test(file.name) || file.type === 'application/pdf') {
    try {
      const { text, pages } = await extractPdf(await file.arrayBuffer())
      return { ...base, kind: 'pdf', text: text.slice(0, 20000), pages }
    } catch {
      return { ...base, kind: 'pdf', error: 'could not be read' }
    }
  }
  return { ...base, kind: 'file' }
}
