/**
 * The credential a succeeded consumer create/rotate operation reports. The
 * generated client secret is returned only to the administrator who started
 * the operation, and only on the first read of the succeeded operation; later
 * reads omit it. `credentialFile` (a protected file on the Supervisor host)
 * may be present as well.
 */
export interface ConsumerCredential {
  clientSecret: string | null
  credentialFile: string | null
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 ? value : null
}

export function consumerCredentialOf(result: unknown): ConsumerCredential {
  if (!result || typeof result !== 'object') return { clientSecret: null, credentialFile: null }
  const body = result as Record<string, unknown>
  return { clientSecret: text(body.clientSecret), credentialFile: text(body.credentialFile) }
}
