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
