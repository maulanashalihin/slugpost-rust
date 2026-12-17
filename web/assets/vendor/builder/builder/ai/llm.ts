import { describeModel, type ModelDef, type ProviderDef } from './providers'
import type { ToolCall, ToolDef } from './tools'
import { hostAi } from '../host'

export type Part = { type: 'text'; text: string } | { type: 'image'; mediaType: string; data: string }

export type ChatMsg =
  | { role: 'user'; parts: Part[] }
  | { role: 'assistant'; text: string; calls: ToolCall[] }
  | { role: 'tool'; results: { id: string; name: string; content: string }[] }

export interface Completion {
  text: string
  calls: ToolCall[]
  usage: { input: number; output: number }
}

export interface CompleteArgs {
  provider: ProviderDef
  model: string
  key: string
  system: string
  messages: ChatMsg[]
  tools?: ToolDef[]
  maxTokens?: number
  signal?: AbortSignal
}

export class LlmError extends Error {
  status?: number
  constructor(message: string, status?: number) {
    super(message)
    this.status = status
  }
}

function baseOf(p: ProviderDef, key: string) {
  // SlugPost server keys: always the host proxy, never a browser-held key.
  if (p.id === 'slugpost') return (hostAi().llmBase || '/api/ai/llm').replace(/\/+$/, '')
  if (p.url) return key.replace(/\/+$/, '') || p.base
  return import.meta.env.DEV ? `/llm/${p.id}` : p.base
}
const endpoint = (p: ProviderDef, key: string) => `${baseOf(p, key)}${p.path}`

const authHeaders = (p: ProviderDef, key: string): Record<string, string> =>
  p.id === 'slugpost'
    ? {}
    : p.api === 'anthropic'
      ? { 'x-api-key': key, 'anthropic-version': '2023-06-01', 'anthropic-dangerous-direct-browser-access': 'true' }
      : p.url
        ? {}
        : { authorization: `Bearer ${key}` }

const post = (url: string, headers: Record<string, string>, body: unknown, signal?: AbortSignal) => {
  const csrf = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content
  return request(url, { method: 'POST', headers: { 'content-type': 'application/json', ...(csrf ? { 'x-csrf-token': csrf } : {}), ...headers }, body: JSON.stringify(body), signal })
}

async function request(url: string, init: RequestInit) {
  let res: Response
  try {
    res = await fetch(url, init)
  } catch (e) {
    if ((e as Error).name === 'AbortError') throw e
    throw new LlmError(`Could not reach the provider (${(e as Error).message}). Check your connection, address, or CORS settings.`)
  }
  const raw = await res.text()
  let json: Record<string, unknown> = {}
  try {
    json = raw ? JSON.parse(raw) : {}
  } catch {
    /* non-JSON error page */
  }
  if (!res.ok) {
    const err = json.error as { message?: string } | string | undefined
    const msg =
      (typeof err === 'string' ? err : err?.message) ??
      (typeof json.detail === 'string' ? json.detail : undefined) ??
      (Array.isArray(json) ? (json[0] as { error?: { message?: string } })?.error?.message : undefined) ??
      raw.slice(0, 300)
    const hint = res.status === 401 || res.status === 403 || (res.status === 400 && /api key/i.test(msg)) ? ' Check your API key.' : res.status === 404 ? ' The model name or address may be wrong.' : res.status === 429 ? ' You hit a rate or quota limit.' : ''
    throw new LlmError(`${res.status}: ${(msg || res.statusText).replace(/\.\s*$/, '')}.${hint}`, res.status)
  }
  return json
}

const parseArgs = (s: unknown): Record<string, unknown> => {
  if (s && typeof s === 'object') return s as Record<string, unknown>
  try {
    return JSON.parse(String(s || '{}'))
  } catch {
    return {}
  }
}

/* ---------- Anthropic Messages API ---------- */
async function anthropic(a: CompleteArgs): Promise<Completion> {
  const messages = a.messages.map((m) => {
    if (m.role === 'user')
      return {
        role: 'user',
        content: m.parts.map((p) => (p.type === 'text' ? { type: 'text', text: p.text } : { type: 'image', source: { type: 'base64', media_type: p.mediaType, data: p.data } })),
      }
    if (m.role === 'assistant')
      return {
        role: 'assistant',
        content: [...(m.text ? [{ type: 'text', text: m.text }] : []), ...m.calls.map((c) => ({ type: 'tool_use', id: c.id, name: c.name, input: c.input }))],
      }
    return { role: 'user', content: m.results.map((r) => ({ type: 'tool_result', tool_use_id: r.id, content: r.content })) }
  })
  const json = await post(
    endpoint(a.provider, a.key),
    authHeaders(a.provider, a.key),
    {
      model: a.model,
      max_tokens: a.maxTokens ?? 64000,
      system: a.system,
      messages,
      ...(a.tools?.length ? { tools: a.tools.map((t) => ({ name: t.name, description: t.description, input_schema: t.parameters })) } : {}),
    },
    a.signal,
  )
  const content = (json.content as { type: string; text?: string; id?: string; name?: string; input?: unknown }[]) ?? []
  const usage = json.usage as { input_tokens?: number; output_tokens?: number } | undefined
  return {
    text: content
      .filter((c) => c.type === 'text')
      .map((c) => c.text)
      .join(''),
    calls: content.filter((c) => c.type === 'tool_use').map((c) => ({ id: c.id!, name: c.name!, input: parseArgs(c.input) })),
    usage: { input: usage?.input_tokens ?? 0, output: usage?.output_tokens ?? 0 },
  }
}

/* ---------- OpenAI-compatible chat completions (OpenAI, Gemini, Mistral, Ollama) ---------- */
async function openai(a: CompleteArgs): Promise<Completion> {
  const messages: unknown[] = [{ role: 'system', content: a.system }]
  for (const m of a.messages) {
    if (m.role === 'user') {
      const onlyText = m.parts.every((p) => p.type === 'text')
      messages.push({
        role: 'user',
        content: onlyText ? m.parts.map((p) => (p as { text: string }).text).join('\n\n') : m.parts.map((p) => (p.type === 'text' ? { type: 'text', text: p.text } : { type: 'image_url', image_url: { url: `data:${p.mediaType};base64,${p.data}` } })),
      })
    } else if (m.role === 'assistant') {
      messages.push({
        role: 'assistant',
        content: m.text || (m.calls.length ? null : ''),
        ...(m.calls.length ? { tool_calls: m.calls.map((c) => ({ id: c.id, type: 'function', function: { name: c.name, arguments: JSON.stringify(c.input) } })) } : {}),
      })
    } else {
      for (const r of m.results) messages.push({ role: 'tool', tool_call_id: r.id, ...(a.provider.id === 'openai' ? {} : { name: r.name }), content: r.content })
    }
  }
  const p = a.provider
  // Streaming: server keepalives ride through as SSE comments during
  // long upstream reasoning, and text lands progressively instead of
  // one buffered res.text() at the end.
  // Output budget: reasoning tokens count against the cap on reasoning
  // models, so the default must be generous. 65536 matches current
  // vendor defaults (GLM-5.x, DeepSeek thinking mode) and stays within
  // every current-generation model's cap (GPT-5/Claude 128K, GLM 128K).
  const csrf = (document.querySelector('meta[name="csrf-token"]') as HTMLMetaElement | null)?.content
  let res: Response
  try {
    res = await fetch(endpoint(p, a.key), {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...(csrf ? { 'x-csrf-token': csrf } : {}), ...authHeaders(p, a.key) },
      body: JSON.stringify({
        model: a.model,
        messages,
        ...(p.id === 'openai' ? { max_completion_tokens: a.maxTokens ?? 65536 } : { max_tokens: a.maxTokens ?? 65536 }),
        ...(a.tools?.length ? { tools: a.tools.map((t) => ({ type: 'function', function: { name: t.name, description: t.description, parameters: t.parameters } })) } : {}),
        stream: true,
      }),
      signal: a.signal,
    })
  } catch (e) {
    if ((e as Error).name === 'AbortError') throw e
    throw new LlmError(`Could not reach the provider (${(e as Error).message}). Check your connection, address, or CORS settings.`)
  }
  if (!res.ok) {
    const raw = await res.text().catch(() => '')
    let json: Record<string, unknown> = {}
    try {
      json = raw ? JSON.parse(raw) : {}
    } catch {
      /* non-JSON error page */
    }
    const err = json.error as { message?: string } | string | undefined
    const msg =
      (typeof err === 'string' ? err : err?.message) ??
      (typeof json.detail === 'string' ? json.detail : undefined) ??
      (Array.isArray(json) ? (json[0] as { error?: { message?: string } })?.error?.message : undefined) ??
      raw.slice(0, 300)
    const hint = res.status === 401 || res.status === 403 || (res.status === 400 && /api key/i.test(msg)) ? ' Check your API key.' : res.status === 404 ? ' The model name or address may be wrong.' : res.status === 429 ? ' You hit a rate or quota limit.' : ''
    throw new LlmError(`${res.status}: ${(msg || res.statusText).replace(/\.\s*$/, '')}.${hint}`, res.status)
  }
  const ct = res.headers.get('content-type') || ''
  if (!res.body || !ct.includes('text/event-stream')) {
    // Provider ignored stream:true and answered with one JSON body.
    const raw = await res.text()
    const json = raw ? JSON.parse(raw) : {}
    const choice = (json.choices as { message?: { content?: string | null; tool_calls?: { id?: string; function: { name: string; arguments: unknown } }[] } }[] | undefined)?.[0]
    const msg = choice?.message
    const usage = json.usage as { prompt_tokens?: number; completion_tokens?: number } | undefined
    return {
      text: typeof msg?.content === 'string' ? msg.content : '',
      calls: (msg?.tool_calls ?? []).map((c, i) => ({ id: c.id || `call_${Date.now().toString(36)}${i}`, name: c.function.name, input: parseArgs(c.function.arguments) })),
      usage: { input: usage?.prompt_tokens ?? 0, output: usage?.completion_tokens ?? 0 },
    }
  }
  let text = ''
  const toolAcc = new Map<number, { id: string; name: string; args: string }>()
  let usage = { input: 0, output: 0 }
  const handleLine = (line: string) => {
    const t = line.trim()
    if (!t.startsWith('data:')) return // keepalive comments and blank lines
    const payload = t.slice(5).trim()
    if (payload === '[DONE]') return
    let ev: Record<string, any>
    try {
      ev = JSON.parse(payload)
    } catch {
      return
    }
    if (ev.error) {
      const m = typeof ev.error === 'string' ? ev.error : ev.error?.message || 'provider stream error'
      throw new LlmError(`${res.status}: ${m}`)
    }
    const delta = ev.choices?.[0]?.delta
    if (delta) {
      if (typeof delta.content === 'string') text += delta.content
      if (Array.isArray(delta.tool_calls)) {
        for (const tc of delta.tool_calls) {
          const idx = typeof tc.index === 'number' ? tc.index : 0
          const cur = toolAcc.get(idx) ?? { id: '', name: '', args: '' }
          if (tc.id) cur.id = tc.id
          if (tc.function?.name) cur.name += tc.function.name
          if (tc.function?.arguments) cur.args += tc.function.arguments
          toolAcc.set(idx, cur)
        }
      }
    }
    if (ev.usage) usage = { input: ev.usage.prompt_tokens ?? usage.input, output: ev.usage.completion_tokens ?? usage.output }
  }
  const reader = res.body.getReader()
  const decoder = new TextDecoder()
  let buf = ''
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      buf += decoder.decode(value, { stream: true })
      const lines = buf.split('\n')
      buf = lines.pop() || ''
      for (const line of lines) handleLine(line)
    }
    if (buf.trim()) handleLine(buf)
  } catch (e) {
    if ((e as Error).name === 'AbortError') throw e
    if (e instanceof LlmError) throw e
    throw new LlmError(`Stream interrupted (${(e as Error).message}).`)
  }
  const calls = [...toolAcc.entries()]
    .sort((x, y) => x[0] - y[0])
    .map(([, tc], i) => ({ id: tc.id || `call_${Date.now().toString(36)}_${i}`, name: tc.name, input: parseArgs(tc.args) }))
  return { text, calls, usage }
}

export function complete(a: CompleteArgs): Promise<Completion> {
  return a.provider.api === 'anthropic' ? anthropic(a) : openai(a)
}

const OPENAI_SKIP = /embedding|tts|whisper|dall-e|image|audio|realtime|transcribe|moderation|search|instruct|codex|computer-use|deep-research|-pro\b/
const GEMINI_SKIP = /embedding|aqa|imagen|veo|tts|image|audio|live|learnlm|robotics|computer-use/

type Listed = { id: string; name?: string; created?: number }

/** Fetches the chat-capable models the key can use, newest first where the API tells. */
export async function listModels(p: ProviderDef, key: string, signal?: AbortSignal): Promise<ModelDef[]> {
  let json: Record<string, unknown>
  try {
    json = await request(`${baseOf(p, key)}${p.modelsPath}`, { headers: authHeaders(p, key), signal })
  } catch (e) {
    if (!(e instanceof LlmError)) throw e
    if (p.url) {
      // Other OpenAI-compatible local servers (LM Studio, llama.cpp, vLLM) only expose /v1/models.
      const alt = await request(`${baseOf(p, key)}/v1/models`, { signal }).catch(() => Promise.reject(e))
      return ((alt.data ?? []) as { id: string }[]).map((m) => describeModel(p, String(m.id)))
    }
    if (p.id !== 'google') throw e
    // Native Gemini listing as a fallback for the OpenAI-compatible one.
    const native = await request(`${baseOf(p, key)}/v1beta/models?pageSize=1000&key=${encodeURIComponent(key)}`, { signal }).catch(() => Promise.reject(e))
    json = {
      data: ((native.models ?? []) as { name: string; displayName?: string; supportedGenerationMethods?: string[] }[]).filter((m) => m.supportedGenerationMethods?.includes('generateContent')).map((m) => ({ id: m.name, display_name: m.displayName })),
    }
  }
  const data = (json.data ?? []) as Record<string, unknown>[]
  let rows: Listed[]
  if (p.url) rows = ((json.models ?? []) as { name?: string; model?: string }[]).map((m) => ({ id: String(m.name ?? m.model ?? '') }))
  else if (p.api === 'anthropic') rows = data.map((m) => ({ id: String(m.id), name: m.display_name as string | undefined }))
  else if (p.id === 'google') rows = data.map((m) => ({ id: String(m.id).replace(/^models\//, ''), name: m.display_name as string | undefined })).filter((m) => /^gemini-/.test(m.id) && !GEMINI_SKIP.test(m.id))
  else if (p.id === 'mistral')
    rows = data
      .filter((m) => {
        const c = m.capabilities as { completion_chat?: boolean; function_calling?: boolean } | undefined
        return !c || (c.completion_chat !== false && c.function_calling !== false)
      })
      .filter((m) => !m.deprecation)
      .map((m) => ({ id: String(m.id), created: m.created as number | undefined }))
  else if (p.id === 'slugpost')
    // Server-curated list ("<providerId>/<model>" ids, display names included).
    rows = data.map((m) => ({ id: String(m.id), name: (m.display_name as string | undefined) ?? (m.name as string | undefined) }))
  else
    rows = data
      .map((m) => ({ id: String(m.id), created: m.created as number | undefined }))
      .filter((m) => /^(gpt-|chatgpt-|o\d)/.test(m.id) && !OPENAI_SKIP.test(m.id))
      .sort((a, b) => (b.created ?? 0) - (a.created ?? 0))
  const seen = new Set<string>()
  return rows.filter((m) => m.id && !seen.has(m.id) && seen.add(m.id)).map((m) => describeModel(p, m.id, m.name))
}

/** Sends a tiny request to verify the key, model and network path. */
export async function ping(provider: ProviderDef, model: string, key: string) {
  await complete({ provider, model, key, system: 'Reply with: ok', messages: [{ role: 'user', parts: [{ type: 'text', text: 'ping' }] }], maxTokens: 16 })
}
