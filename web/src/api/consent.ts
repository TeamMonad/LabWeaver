import { ref } from 'vue'

/**
 * The signed-in user still has to accept the current terms and privacy notice.
 * Set when `/api/v1/me` reports it or any request is refused with 403
 * `consent_required`; the consent dialog clears it after acceptance.
 */
export const consentRequired = ref(false)

export function reportConsentRequired(): void {
  consentRequired.value = true
}

/** A 403 body of the gateway or a service refusing the request until consent is given. */
export function isConsentRefusal(status: number | undefined, body: unknown): boolean {
  return status === 403
    && typeof body === 'object' && body !== null
    && 'diagnosticCode' in body && body.diagnosticCode === 'consent_required'
}
