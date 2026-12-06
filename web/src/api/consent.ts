import { ref } from 'vue'
export const consentRequired = ref(false)
export function reportConsentRequired(): void {
  consentRequired.value = true
}
export function isConsentRefusal(status: number | undefined, body: unknown): boolean {
  return status === 403
    && typeof body === 'object' && body !== null
    && 'diagnosticCode' in body && body.diagnosticCode === 'consent_required'
}
