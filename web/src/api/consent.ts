import { onScopeDispose, ref, type Ref } from 'vue'
import type { GenericAbortSignal } from 'axios'
import { sessionEpoch } from './session'

interface Prompt {
  epoch: number
  required: Ref<boolean>
  reads: Set<(accepted: boolean) => void>
}

let prompt: Prompt | undefined
// A request issued before consent can still return its old 403 after the dialog closes.
export const consentRevision = ref(0)

/** The shell mounts exactly one prompt per authenticated session. */
export function useConsentPrompt() {
  const current: Prompt = { epoch: sessionEpoch.value, required: ref(false), reads: new Set() }
  prompt = current
  function active() { return current === prompt && current.epoch === sessionEpoch.value }
  function finish(accepted: boolean) {
    current.required.value = false
    for (const settle of current.reads) settle(accepted)
  }
  function accepted() {
    if (!active()) return
    consentRevision.value++
    finish(true)
  }
  onScopeDispose(() => {
    if (prompt === current) prompt = undefined
    finish(false)
  })
  return { required: current.required, active, accepted }
}

export function reportConsentRequired(revision: number = consentRevision.value) {
  if (prompt?.epoch === sessionEpoch.value && revision === consentRevision.value) prompt.required.value = true
}

/** Only called for a rejected read, never for a mutation or a consent endpoint. */
export async function waitForConsent(revision: number, signal?: GenericAbortSignal): Promise<boolean> {
  const current = prompt
  if (!current || current.epoch !== sessionEpoch.value || signal?.aborted) return false
  if (revision !== consentRevision.value && !current.required.value) return true
  current.required.value = true
  const { reads } = current
  return new Promise<boolean>(resolve => {
    function settle(accepted: boolean) {
      reads.delete(settle)
      signal?.removeEventListener?.('abort', cancel)
      resolve(accepted)
    }
    function cancel() { settle(false) }
    reads.add(settle)
    signal?.addEventListener?.('abort', cancel, { once: true })
  })
}

export function isConsentRefusal(status: number | undefined, body: unknown): boolean {
  return status === 403
    && typeof body === 'object' && body !== null
    && 'diagnosticCode' in body && body.diagnosticCode === 'consent_required'
}
