/**
 * A consumer create/rotate operation that succeeded reports where Supervisor
 * wrote the newly generated client secret: `result.credentialFile`, a 0600
 * file on the Supervisor host. The secret itself never reaches the browser;
 * the page shows the file location once and keeps nothing.
 */
export function credentialFileOf(result: unknown): string | null {
  if (!result || typeof result !== 'object') return null
  const file = (result as Record<string, unknown>).credentialFile
  return typeof file === 'string' && file.length > 0 ? file : null
}
