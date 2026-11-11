import { readonly, shallowRef } from 'vue'

/**
 * Deployment-owned runtime configuration.
 *
 * The same image digest is promoted from dev to test to prod with a different
 * `--features` value, so which scenarios are deployed cannot be baked in at
 * build time. The deployment serves this file next to `index.html`; the Web
 * reads it once before mounting.
 */
export const RUNTIME_CONFIG_PATH = '/runtime-config.json'

/** The `--features` value of `cargo xtask cluster apply`; the same term the Helm values use. */
export type DeployedFeatures = 'sandbox' | 'full'

export type RuntimeConfigState =
  | { kind: 'loading' }
  | { kind: 'ready'; features: DeployedFeatures }
  /** Unreadable or invalid: no scenario is treated as deployed. */
  | { kind: 'unavailable'; reason: string }

const state = shallowRef<RuntimeConfigState>({ kind: 'loading' })

export const runtimeConfig = readonly(state)

/** Accepts exactly `{ "features": "sandbox" | "full" }`; anything else is rejected rather than guessed. */
export function parseRuntimeConfig(body: unknown): DeployedFeatures {
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw new Error('runtime config is not a JSON object')
  const features = (body as Record<string, unknown>).features
  if (features !== 'sandbox' && features !== 'full') throw new Error('runtime config features must be "sandbox" or "full"')
  return features
}

export async function loadRuntimeConfig(fetchConfig: typeof fetch = fetch): Promise<RuntimeConfigState> {
  try {
    const response = await fetchConfig(RUNTIME_CONFIG_PATH, { cache: 'no-store', headers: { Accept: 'application/json' } })
    if (!response.ok) throw new Error(`runtime config returned HTTP ${response.status}`)
    state.value = { kind: 'ready', features: parseRuntimeConfig(await response.json()) }
  } catch (error) {
    state.value = { kind: 'unavailable', reason: error instanceof Error ? error.message : String(error) }
  }
  return state.value
}
