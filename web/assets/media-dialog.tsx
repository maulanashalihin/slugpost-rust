/**
 * Media library dialog for the builder (host.media.pick).
 *
 * Rendered alongside <Builder/> by builder.tsx; opened through the
 * controller below (the builder calls host.pick, which awaits select()).
 * Lists the user's uploads via GET /api/assets (same shapes as the
 * /assets page); anonymous users get a sign-in prompt instead.
 */
import { useCallback, useEffect, useRef, useState } from 'react'

export interface PickedAsset {
  url: string
}

interface Asset {
  id: string
  url: string
  name: string
  size: number
  mime_type: string
}

type Outcome = { url: string } | null

class PickController {
  private opener: ((v: boolean) => void) | null = null
  private waiter: ((v: Outcome) => void) | null = null

  register(opener: (v: boolean) => void) {
    this.opener = opener
  }

  select(): Promise<Outcome> {
    return new Promise((resolve) => {
      this.waiter = resolve
      this.opener?.(true)
    })
  }

  close(result: Outcome) {
    this.opener?.(false)
    this.waiter?.(result)
    this.waiter = null
  }
}

export const pickController = new PickController()

const fmtSize = (n: number) => (n > 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`)

export function MediaDialog() {
  const [open, setOpen] = useState(false)
  const [assets, setAssets] = useState<Asset[] | null>(null)
  const [error, setError] = useState('')
  const [q, setQ] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const alive = useRef(true)

  useEffect(() => {
    alive.current = true
    pickController.register(setOpen)
    return () => {
      alive.current = false
    }
  }, [])

  const load = useCallback(async () => {
    setError('')
    setAssets(null)
    try {
      const res = await fetch('/api/assets')
      const data = (await res.json().catch(() => ({}))) as { assets?: Asset[]; error?: string }
      if (!res.ok) throw new Error(data.error || `load failed (${res.status})`)
      if (alive.current) setAssets(data.assets ?? [])
    } catch (e) {
      if (alive.current) setError(e instanceof Error ? e.message : 'failed to load')
    }
  }, [])

  useEffect(() => {
    if (open) {
      setQ('')
      void load()
    }
  }, [open, load])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') pickController.close(null)
    }
    if (open) window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open ])

  if (!open) return null

  const shown = (assets ?? []).filter((a) => !q.trim() || a.name.toLowerCase().includes(q.trim().toLowerCase()))

  const destroy = async (id: string) => {
    if (!window.confirm('Delete this upload? Pages using it will break.')) return
    setBusy(id)
    try {
      const res = await fetch(`/api/assets/${encodeURIComponent(id)}`, { method: 'DELETE' })
      if (!res.ok) throw new Error(`delete failed (${res.status})`)
      if (alive.current) setAssets((xs) => (xs ?? []).filter((a) => a.id !== id))
    } catch (e) {
      if (alive.current) setError(e instanceof Error ? e.message : 'delete failed')
    } finally {
      if (alive.current) setBusy(null)
    }
  }

  return (
    <div
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/70 p-4"
      onClick={() => pickController.close(null)}
      role="dialog"
      aria-modal="true"
      aria-label="Media library"
    >
      <div
        className="w-full max-w-2xl max-h-[80vh] flex flex-col rounded-2xl border border-white/10 bg-[#14161a] text-neutral-200 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center gap-3 px-5 py-4 border-b border-white/10">
          <div className="flex-1 min-w-0">
            <h2 className="text-sm font-semibold text-white">Media library</h2>
            <p className="text-xs text-neutral-400">Your uploads — click one to use it.</p>
          </div>
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Search…"
            className="w-40 rounded-lg border border-white/10 bg-white/5 px-3 py-1.5 text-xs outline-none placeholder:text-neutral-500 focus:border-white/25"
          />
          <button
            onClick={() => pickController.close(null)}
            className="rounded-lg px-2 py-1 text-neutral-400 hover:text-white hover:bg-white/10"
            aria-label="Close"
          >
            ✕
          </button>
        </div>
        <div className="flex-1 overflow-y-auto p-5">
          {error ? (
            <div className="rounded-xl border border-white/10 bg-white/5 p-5 text-sm text-center">
              <p className="text-neutral-300">{error}</p>
              <a href="/login?next=/elementor" className="mt-3 inline-block rounded-lg bg-white px-4 py-2 text-xs font-semibold text-black hover:bg-neutral-200">
                Sign in
              </a>
            </div>
          ) : assets === null ? (
            <p className="py-10 text-center text-sm text-neutral-500">Loading…</p>
          ) : shown.length === 0 ? (
            <p className="py-10 text-center text-sm text-neutral-500">
              No uploads yet. Use “Upload from computer” in the photo panel.
            </p>
          ) : (
            <div className="grid grid-cols-3 sm:grid-cols-4 gap-3">
              {shown.map((a) => (
                <div key={a.id} className="group relative rounded-xl overflow-hidden border border-white/10 bg-white/5 hover:border-white/30 transition-colors">
                  <button
                    onClick={() => pickController.close({ url: a.url })}
                    className="block w-full text-left"
                    title={a.name}
                  >
                    <img src={a.url} alt={a.name} className="aspect-square w-full object-cover" loading="lazy" />
                    <div className="px-2 py-1.5">
                      <p className="truncate text-[11px] text-neutral-300">{a.name}</p>
                      <p className="text-[10px] text-neutral-500">{fmtSize(a.size)}</p>
                    </div>
                  </button>
                  <button
                    onClick={() => void destroy(a.id)}
                    disabled={busy === a.id}
                    className="absolute top-1.5 right-1.5 rounded-md bg-black/70 px-1.5 py-0.5 text-[11px] text-neutral-300 opacity-0 group-hover:opacity-100 hover:text-white hover:bg-black disabled:opacity-50"
                    title="Delete upload"
                  >
                    {busy === a.id ? '…' : '✕'}
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
