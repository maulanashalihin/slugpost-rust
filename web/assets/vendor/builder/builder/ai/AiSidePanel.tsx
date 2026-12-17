import { ArrowRight, ChevronDown, History, Play } from 'lucide-react'
import { useB } from '../store'
import { cn } from '../ui'
import { AiAvatar } from './AiChat'
import { useAi } from './AiProvider'
import { ProviderLogo } from './logos'
import { ModelPicker } from './ModelPicker'
import { keyStatus, providerOf } from './providers'
import { hostAi } from '../host'

const QUICK = ['Make the color purple', 'Dark theme', 'Add an FAQ section', 'Shorten the headline', 'Round the corners', 'Use a modern font style', 'Show mobile view', 'Add a contact form']
const GUIDE_QUICK = ['What can I do in the editor?', 'How do I add a section?', 'What is Studio mode?', 'What are the shortcuts?', 'How do I add a gradient background?', 'Review my page and suggest improvements']

function ago(t: number) {
  const s = Math.round((Date.now() - t) / 1000)
  return s < 60 ? 'now' : `${Math.round(s / 60)} min ago`
}

export function AiSidePanel() {
  const ai = useAi()
  const b = useB()
  const provider = providerOf(ai.settings.active)
  const status = keyStatus(provider, ai.settings.keys[provider.id])
  const serverSide = hostAi().serverKeys && provider.id === 'slugpost'
  return (
    <div className="flex h-full flex-col">
      <div className="shrink-0 px-5 pb-4 pt-5">
        <div className="flex items-center gap-2.5">
          <AiAvatar size={30} />
          <div>
            <h2 className="text-[16px] font-semibold tracking-[-0.01em] text-ink-100">AI Assistant</h2>
            <p className="text-[12.5px] text-ink-400">Edit by chatting</p>
          </div>
        </div>
        <div className="mt-4">
          <ModelPicker
            title="Change model"
            panelClassName="left-0 w-full min-w-[260px]"
            className="flex w-full items-center gap-2.5 overflow-hidden rounded-xl bg-white/[0.04] px-3 py-2.5 text-left ring-1 ring-white/[0.07] transition enabled:hover:bg-white/[0.07]"
          >
            <ProviderLogo id={provider.id} size={14} className="size-7 rounded-lg" />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] font-medium text-ink-100">{ai.engineLabel.replace(' · demo', '')}</span>
              <span className={cn('block truncate text-[11.5px]', status === 'ok' ? 'text-emerald-300' : 'text-amber-300')}>
                {ai.live ? (serverSide ? 'Connected via SlugPost server' : status === 'ok' ? 'Live model · key saved' : 'Live model · check the key format') : 'Demo engine · no key'}
              </span>
            </span>
            <ChevronDown size={14} className="shrink-0 text-ink-500" />
          </ModelPicker>
        </div>
      </div>

      <div className="scroll-thin min-h-0 flex-1 overflow-y-auto px-3 pb-4">
        <button
          type="button"
          disabled={ai.running}
          onClick={() => ai.send('demo', [])}
          className="mx-2 flex w-[calc(100%-1rem)] items-center gap-3 rounded-xl bg-gradient-to-r from-[#8b5cf6]/25 to-[#4f6af7]/20 px-3.5 py-3 text-left ring-1 ring-[#8b5cf6]/40 transition hover:from-[#8b5cf6]/35 disabled:opacity-50"
        >
          <span className="grid size-8 place-items-center rounded-full bg-white text-[#6d28d9]">
            <Play size={14} fill="currentColor" className="translate-x-px" />
          </span>
          <span>
            <span className="block text-[13.5px] font-semibold text-white">Run the demo</span>
            <span className="block text-[11.5px] text-[#c4b5fd]">Watch the AI edit your page live</span>
          </span>
        </button>

        <div className="px-2 pb-2 pt-5 text-[11px] font-semibold uppercase tracking-[.1em] text-ink-500">Quick commands</div>
        <div className="flex flex-wrap gap-1.5 px-2">
          {QUICK.map((q) => (
            <button
              key={q}
              type="button"
              disabled={ai.running}
              onClick={() => ai.send(q, [])}
              className="rounded-full bg-white/[0.04] px-2.5 py-1.5 text-[12px] text-ink-200 ring-1 ring-white/[0.07] transition hover:bg-accent/20 hover:text-white disabled:opacity-40"
            >
              {q}
            </button>
          ))}
        </div>

        <div className="px-2 pb-2 pt-5 text-[11px] font-semibold uppercase tracking-[.1em] text-ink-500">Guide</div>
        <div className="flex flex-wrap gap-1.5 px-2">
          {GUIDE_QUICK.filter((q) => ai.live || q !== 'Review my page and suggest improvements').map((q) => (
            <button
              key={q}
              type="button"
              disabled={ai.running}
              onClick={() => ai.send(q, [])}
              className="rounded-full bg-white/[0.04] px-2.5 py-1.5 text-[12px] text-ink-200 ring-1 ring-white/[0.07] transition hover:bg-accent/20 hover:text-white disabled:opacity-40"
            >
              {q}
            </button>
          ))}
        </div>

        <div className="flex items-center gap-1.5 px-2 pb-2 pt-6 text-[11px] font-semibold uppercase tracking-[.1em] text-ink-500">
          <History size={12} /> Changes made
        </div>
        {ai.log.length === 0 ? (
          <p className="px-2 text-[12.5px] leading-relaxed text-ink-500">Every change the AI makes on your page is listed here; click one to jump to it.</p>
        ) : (
          <div className="space-y-0.5">
            {ai.log.map((l) => (
              <button
                key={l.id}
                type="button"
                disabled={!l.target}
                onClick={() => l.target && b.select(l.target.el ? { sectionId: l.target.sectionId, el: l.target.el } : { sectionId: l.target.sectionId }, { scroll: true })}
                className="group flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition enabled:hover:bg-white/[0.05]"
              >
                <span className="size-1.5 shrink-0 rounded-full bg-[#a78bfa]" />
                <span className="min-w-0 flex-1 truncate text-[12.5px] text-ink-200">{l.label}</span>
                <span className="text-[10.5px] text-ink-500">{ago(l.at)}</span>
                {l.target && <ArrowRight size={12} className="text-ink-600 opacity-0 transition group-hover:opacity-100" />}
              </button>
            ))}
          </div>
        )}
      </div>

    </div>
  )
}
