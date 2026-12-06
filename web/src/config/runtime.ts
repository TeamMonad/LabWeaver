import { readonly, shallowRef } from 'vue'
export const RUNTIME_CONFIG_PATH = '/runtime-config.json'
export type DeployedFeatures = 'sandbox' | 'full'
export type RuntimeConfigState =
  | { kind: 'loading' }
  | { kind: 'ready'; features: DeployedFeatures }
  | { kind: 'unavailable'; reason: string }
const state = shallowRef<RuntimeConfigState>({ kind: 'loading' })
export const runtimeConfig = readonly(state)
export function parseRuntimeConfig(body: unknown): DeployedFeatures {
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw new Error('runtime config is not a JSON object')
  const features = (body as Record<string, unknown>).features
  if (features !== 'sandbox' && features !== 'full') throw new Error('runtime config features must be "sandbox" or "full"')
  return features
}
const CACHE_KEY = 'lw:runtime-config'
function readCachedFeatures(): DeployedFeatures | null {
  try {
    const raw = window.sessionStorage.getItem(CACHE_KEY)
    return raw ? parseRuntimeConfig(JSON.parse(raw)) : null
  } catch {
    return null
  }
}
export async function loadRuntimeConfig(fetchConfig: typeof fetch = fetch): Promise<RuntimeConfigState> {
  const defaultTransport = fetchConfig === fetch && typeof window !== 'undefined'
  const cached = defaultTransport ? readCachedFeatures() : null
  if (cached) state.value = { kind: 'ready', features: cached }
  const refresh = (async () => {
    try {
      const response = await fetchConfig(RUNTIME_CONFIG_PATH, { cache: 'no-store', headers: { Accept: 'application/json' } })
      if (!response.ok) throw new Error(`runtime config returned HTTP ${response.status}`)
      const features = parseRuntimeConfig(await response.json())
      state.value = { kind: 'ready', features }
      if (defaultTransport) {
        try { window.sessionStorage.setItem(CACHE_KEY, JSON.stringify({ features })) } catch { /* ignore */ }
      }
    } catch (error) {
      if (!cached) {
        state.value = { kind: 'unavailable', reason: error instanceof Error ? error.message : String(error) }
      }
    }
    return state.value
  })()
  return cached ? state.value : refresh
}
