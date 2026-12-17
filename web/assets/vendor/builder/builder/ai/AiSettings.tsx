import { useState } from 'react'
import { Check, ChevronDown, CircleAlert, Eye, EyeOff, Info, KeyRound, LoaderCircle, RefreshCw, Trash2, X } from 'lucide-react'
import { Modal } from '../Dialogs'
import { Segmented, Toggle, cn } from '../ui'
import { useAi } from './AiProvider'
import { hostAi } from '../host'
import { ping } from './llm'
import { ProviderLogo } from './logos'
import { PROVIDERS, fmtPrice, keyStatus, type ProviderDef } from './providers'

function ProviderCard({ p }: { p: ProviderDef }) {
  const ai = useAi()
  const s = ai.settings
  const key = s.keys[p.id] ?? ''
  const [show, setShow] = useState(false)
  const [test, setTest] = useState<'idle' | 'busy' | 'ok' | 'warn'>('idle')
  const [testError, setTestError] = useState('')
  const status = keyStatus(p, key)
  const serverSide = hostAi().serverKeys && p.id === 'slugpost'
  const active = s.active === p.id
  const models = ai.modelsFor(p.id)
  const model = ai.modelInfo(p.id, s.models[p.id])
  const d = ai.discovery[p.id] ?? {}
  const setKey = (v: string) => {
    setTest('idle')
    setTestError('')
    ai.setSettings({ ...s, keys: { ...s.keys, [p.id]: v.trim() } })
  }
  const runTest = async () => {
    setTest('busy')
    setTestError('')
    try {
      await ping(p, model.id, key)
      setTest('ok')
      void ai.refreshModels(p.id)
    } catch (e) {
      setTest('warn')
      setTestError((e as Error).message)
    }
  }
  return (
    <div className={cn('rounded-xl p-3.5 ring-1 transition', active ? 'bg-accent/[0.07] ring-accent/50' : 'bg-white/[0.02] ring-white/[0.07]')}>
      <div className="flex items-center gap-2.5">
        <ProviderLogo id={p.id} size={16} className="size-8 rounded-lg" />
        <div className="min-w-0 flex-1">
          <div className="text-[13.5px] font-semibold text-ink-100">{p.name}</div>
          <div className={cn('text-[11.5px]', status === 'ok' ? 'text-emerald-300' : status === 'warn' ? 'text-amber-300' : 'text-ink-500')}>{serverSide ? 'Connected via SlugPost server' : status === 'ok' ? 'Key saved' : status === 'warn' ? 'Check the format' : 'Not connected'}</div>
        </div>
        <button type="button" onClick={() => ai.setSettings({ ...s, active: p.id })} className={cn('h-7 rounded-md px-2.5 text-[11.5px] font-semibold transition', active ? 'bg-accent text-white' : 'bg-white/[0.06] text-ink-300 hover:bg-white/10')}>
          {active ? 'Default' : 'Make default'}
        </button>
      </div>
      <div className="mt-3 flex gap-2">
        {serverSide ? (
          <div className="flex min-w-0 flex-1 items-center gap-2 rounded-lg border border-white/[0.08] bg-ink-900 px-2.5 text-[12px] text-ink-300">
            <KeyRound size={13} className="shrink-0 text-ink-500" />
            <span className="truncate">Keys managed on the server</span>
            <a href="/setting/ai" target="_blank" rel="noreferrer" className="ml-auto shrink-0 font-medium text-accent-soft hover:underline">Providers</a>
          </div>
        ) : (
        <div className="flex min-w-0 flex-1 items-center rounded-lg border border-white/[0.08] bg-ink-900 pl-2.5 focus-within:border-accent">
          <KeyRound size={13} className="shrink-0 text-ink-500" />
          <input
            type={show || p.url ? 'text' : 'password'}
            value={key}
            onChange={(e) => setKey(e.target.value)}
            placeholder={p.keyHint}
            autoComplete="off"
            spellCheck={false}
            className="w-full bg-transparent px-2 py-2 font-mono text-[12px] text-ink-100 outline-none placeholder:font-sans placeholder:text-ink-600"
          />
          {key && !p.url && (
            <button type="button" aria-label={show ? 'Hide' : 'Show'} onClick={() => setShow(!show)} className="grid size-8 place-items-center text-ink-500 hover:text-ink-200">
              {show ? <EyeOff size={13} /> : <Eye size={13} />}
            </button>
          )}
          {key && (
            <button type="button" aria-label="Remove key" onClick={() => setKey('')} className="grid size-8 place-items-center text-ink-500 hover:text-red-300">
              <Trash2 size={13} />
            </button>
          )}
        </div>
        )}
        <div className="relative w-[170px] min-w-0 shrink-0">
          <select
            value={model.id}
            title={model.id}
            onChange={(e) =>
              ai.setSettings({
                ...s,
                models: { ...s.models, [p.id]: e.target.value },
              })
            }
            className="h-full w-full min-w-0 appearance-none truncate rounded-lg border border-white/[0.08] bg-ink-900 pl-2 pr-7 text-[12px] text-ink-100 outline-none focus:border-accent"
          >
            {!models.some((m) => m.id === model.id) && <option value={model.id}>{model.name}</option>}
            {models.map((m) => (
              <option key={m.id} value={m.id}>
                {m.name}
              </option>
            ))}
          </select>
          <ChevronDown size={13} className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 text-ink-500" />
        </div>
      </div>
      <div className="mt-2 flex items-center gap-1">
        <span className="min-w-0 flex-1 truncate text-[11px] text-ink-500">
          {!serverSide && (model.unknown || (model.in === 0 && model.out === 0) ? fmtPrice(model) : `${fmtPrice(model)} · 1M tokens (input / output)`)}
          {d.count ? `${serverSide ? '' : ' · '}${d.count} models found` : ''}
        </span>
        <button type="button" disabled={!key || d.busy} onClick={() => void ai.refreshModels(p.id)} className="flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-[11px] font-medium text-ink-300 hover:bg-white/[0.06] disabled:opacity-40">
          {d.busy ? <LoaderCircle size={11} className="animate-spin" /> : <RefreshCw size={11} />}
          {d.busy ? 'Fetching models…' : 'Refresh models'}
        </button>
        <button type="button" disabled={!key || test === 'busy'} onClick={() => void runTest()} className="flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-[11px] font-medium text-ink-300 hover:bg-white/[0.06] disabled:opacity-40">
          {test === 'busy' ? <LoaderCircle size={11} className="animate-spin" /> : test === 'ok' ? <Check size={11} className="text-emerald-400" /> : test === 'warn' ? <CircleAlert size={11} className="text-amber-300" /> : null}
          {test === 'busy' ? 'Connecting…' : test === 'ok' ? 'Connection works' : test === 'warn' ? 'Connection failed' : 'Test connection'}
        </button>
      </div>
      {testError && <p className="mt-1.5 break-words text-[11px] leading-relaxed text-amber-200/90">{testError}</p>}
      {d.error && <p className="mt-1.5 break-words text-[11px] leading-relaxed text-amber-200/90">Could not fetch the model list: {d.error}</p>}
    </div>
  )
}

function Behavior() {
  const ai = useAi()
  const s = ai.settings
  const row = (title: string, desc: string, on: boolean, set: (v: boolean) => void) => (
    <div className="flex items-center justify-between gap-4 rounded-xl bg-white/[0.03] px-3.5 py-3 ring-1 ring-white/[0.06]">
      <div>
        <div className="text-[13px] font-medium text-ink-100">{title}</div>
        <div className="text-[12px] text-ink-500">{desc}</div>
      </div>
      <Toggle label={title} on={on} onChange={set} />
    </div>
  )
  return (
    <div className="space-y-3">
      {row('Apply without asking', 'Off: the AI shows its plan first and applies when you say “Apply”.', s.autoApply, (v) => ai.setSettings({ ...s, autoApply: v }))}
      {row('Show where it edits', 'Follow where the AI works with the purple cursor and highlight.', s.showCursor, (v) => ai.setSettings({ ...s, showCursor: v }))}
      <div className="rounded-xl bg-white/[0.03] px-3.5 py-3 ring-1 ring-white/[0.06]">
        <div className="mb-2 text-[13px] font-medium text-ink-100">Typing speed</div>
        <Segmented
          id="ai-speed"
          value={s.speed}
          onChange={(v) => ai.setSettings({ ...s, speed: v })}
          options={[
            { value: 'slow', label: 'Slow' },
            { value: 'normal', label: 'Normal' },
            { value: 'fast', label: 'Fast' },
          ]}
        />
      </div>
      <label className="block rounded-xl bg-white/[0.03] px-3.5 py-3 ring-1 ring-white/[0.06]">
        <span className="block text-[13px] font-medium text-ink-100">Brand voice</span>
        <span className="mb-2 block text-[12px] text-ink-500">The AI uses this tone while writing (added to the system prompt).</span>
        <textarea
          rows={3}
          value={s.voice}
          onChange={(e) => ai.setSettings({ ...s, voice: e.target.value })}
          className="w-full resize-none rounded-lg border border-white/[0.08] bg-ink-900 px-3 py-2 text-[13px] text-ink-100 outline-none focus:border-accent"
        />
      </label>
    </div>
  )
}

export function AiSettings() {
  const ai = useAi()
  const tab = ai.settingsOpen
  return (
    <Modal open={!!tab} onClose={() => ai.setSettingsOpen(null)} width={640}>
      <div className="flex items-center gap-3 border-b border-white/[0.07] px-5 pt-4">
        <div className="pb-3">
          <h2 className="text-[15px] font-semibold">AI settings</h2>
          <p className="text-[12.5px] text-ink-400">Providers, API keys and usage</p>
        </div>
        <button type="button" aria-label="Close" onClick={() => ai.setSettingsOpen(null)} className="mb-3 ml-auto grid size-8 place-items-center rounded-lg text-ink-400 hover:bg-white/[0.06] hover:text-white">
          <X size={16} />
        </button>
      </div>
      <div className="flex gap-1 border-b border-white/[0.07] px-4">
        {(
          [
            ['providers', 'Providers'],
            ['behavior', 'Behavior'],
          ] as const
        ).map(([id, label]) => (
          <button key={id} type="button" onClick={() => ai.setSettingsOpen(id)} className={cn('relative h-10 px-3 text-[12.5px] font-medium transition-colors', tab === id ? 'text-white' : 'text-ink-400 hover:text-ink-200')}>
            {label}
            {tab === id && <span className="absolute inset-x-2 bottom-0 h-[2px] rounded-full bg-accent-soft" />}
          </button>
        ))}
      </div>
      <div className="scroll-thin max-h-[62vh] overflow-y-auto p-5">
        {tab === 'providers' && (
          <div className="space-y-3">
            <div className="flex gap-2.5 rounded-xl bg-amber-400/[0.07] p-3 text-[12px] leading-relaxed text-amber-100/90 ring-1 ring-amber-400/20">
              <Info size={15} className="mt-px shrink-0 text-amber-300" />
              <span>
                When a provider has a key, the AI runs on a real model: it reads your page, edits with tools, and narrates the editor. Without a key, the <b>local demo engine</b> takes over; the “demo” command is always local. Browser-entered keys are stored only in this browser (localStorage). SlugPost server providers keep their keys on the server instead — manage them in Settings → AI.
              </span>
            </div>
            {PROVIDERS.map((p) => (
              <ProviderCard key={p.id} p={p} />
            ))}
          </div>
        )}
        {tab === 'behavior' && <Behavior />}
      </div>
    </Modal>
  )
}
