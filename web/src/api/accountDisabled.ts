import { readonly, ref } from 'vue'
import { makeDiagnostic, type DiagnosticViewModel } from '@/types/async'

/**
 * The platform refused the signed-in account with 401 `account_disabled`.
 *
 * A disabled account is not a lost session: signing in again cannot help, so
 * the shell shows the refusal (reason, next step, manual link) instead of
 * sending the user to the login page. The gateway revokes the browser session
 * with that answer, so later reads only say `unauthenticated`; the refusal is
 * kept for this tab (also across a reload) until the user chooses to sign in
 * again, for example after an administrator re-enabled the account.
 */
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

/** A 401 body of the gateway refusing a disabled account. */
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
    // Storage unavailable: the refusal still holds for this page.
  }
}

/** The user chose to sign in again; a still-disabled account is refused again by the server. */
export function clearAccountDisabled(): void {
  disabled.value = null
  try {
    sessionStorage.removeItem(STORAGE_KEY)
  } catch {
    // Nothing stored.
  }
}
