const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB']

export function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B'
  const exp = Math.min(Math.floor(Math.log2(bytes) / 10), UNITS.length - 1)
  const value = bytes / 2 ** (exp * 10)
  return `${value.toFixed(exp === 0 ? 0 : 2)} ${UNITS[exp]}`
}

export function truncateSha256(sha256: string, head = 8, tail = 8): string {
  if (sha256.length <= head + tail + 1) return sha256
  return `${sha256.slice(0, head)}…${sha256.slice(-tail)}`
}

/** Renders a stable short form of a long identifier for dense UI surfaces. */
export function shortId(id: string, head = 12): string {
  return id.length <= head ? id : `${id.slice(0, head)}…`
}

export function idempotencyKey(): string {
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return crypto.randomUUID()
  }
  return `${Date.now()}-${Math.random().toString(36).slice(2)}`
}

/** Generate a UUIDv7 for a client-created aggregate identity. */
export function newUuidV7(): string {
  const timestamp = Date.now().toString(16).padStart(12, '0')
  // 18 hex digits leave room for the UUID version and variant nibbles.
  const random = new Uint8Array(9)
  const cryptoApi = typeof globalThis.crypto?.getRandomValues === 'function' ? globalThis.crypto : null
  if (cryptoApi) cryptoApi.getRandomValues(random)
  else {
    for (let index = 0; index < random.length; index += 1) random[index] = Math.floor(Math.random() * 256)
  }
  const randomHex = Array.from(random, (value) => value.toString(16).padStart(2, '0')).join('')
  return `${timestamp.slice(0, 8)}-${timestamp.slice(8)}-7${randomHex.slice(0, 3)}-8${randomHex.slice(3, 6)}-${randomHex.slice(6)}`
}

/**
 * Build the If-Match header value for a business revision.
 *
 * The v3 services read `If-Match` as the current positive revision, quoted or
 * not (supervisor-service `api::revision`); a stale value answers 409.
 */
export function ifMatch(revision: number): string {
  return `"${revision}"`
}

export function formatTimestamp(iso: string): string {
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  return d.toLocaleString('zh-CN', { dateStyle: 'short', timeStyle: 'medium' })
}
