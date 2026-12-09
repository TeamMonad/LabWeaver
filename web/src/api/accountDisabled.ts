import { readonly, ref } from 'vue'
import { makeDiagnostic, type DiagnosticViewModel } from '@/types/async'
const STORAGE_KEY = 'labweaver_account_disabled'
const disabled = ref<DiagnosticViewModel | null>(readStored())
export const accountDisabled = readonly(disabled)
function readStored(): DiagnosticViewModel | null {
  try {
    if (typeof sessionStorage === 'undefined') return null
    const stored: unknown = JSON.parse(sessionStorage.getItem(STORAGE_KEY) ?? 'null')
    if (!stored || typeof stored !== 'object') return null
    return refusal('requestId' in stored && typeof stored.requestId === 'string' ? stored.requestId : undefined)
  } catch {
    return null
  }
}
function refusal(requestId?: string): DiagnosticViewModel {
  return makeDiagnostic('account_disabled', 'Account is disabled', false, { status: 401, requestId })
}
export function isAccountDisabledRefusal(status: number | undefined, body: unknown): boolean {
  return status === 401
    && typeof body === 'object' && body !== null
    && 'diagnosticCode' in body && body.diagnosticCode === 'account_disabled'
}
export function reportAccountDisabled(requestId?: string): void {
  disabled.value = refusal(requestId)
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify({ requestId: requestId ?? null }))
  } catch {
    // Storage can be unavailable (private mode); the refusal still shows for this page load.
  }
}
export function clearAccountDisabled(): void {
  disabled.value = null
  try {
    sessionStorage.removeItem(STORAGE_KEY)
  } catch {
    // Storage can be unavailable (private mode); the refusal still shows for this page load.
  }
}
